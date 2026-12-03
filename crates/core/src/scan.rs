use crate::extract::extract;
use crate::index::{Index, RecordData};
use crate::watermark::Watermark;
use anything_ntfs_io::{UsnJournal, Volume};
use anything_ntfs_parse::{data_runs::decode, AttributeType, BootSector, FileRecord, UpCaseTable};

#[derive(Debug)]
pub enum ScanError {
    Io(anything_ntfs_io::Error),
    Malformed(&'static str),
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScanError::Io(e) => write!(f, "io: {}", e),
            ScanError::Malformed(m) => write!(f, "malformed volume structure: {}", m),
        }
    }
}
impl std::error::Error for ScanError {}
impl From<anything_ntfs_io::Error> for ScanError {
    fn from(e: anything_ntfs_io::Error) -> Self {
        ScanError::Io(e)
    }
}
pub type ScanResult<T> = Result<T, ScanError>;

pub struct ScanOutcome {
    pub watermark: Watermark,
    pub records_scanned: usize,
    pub in_use: usize,
    pub free: usize,
    pub torn: usize,
    pub parse_errors: usize,
    pub attribute_list_followed: usize,
    pub extension_records: usize,
}

pub struct ColdScan {
    pub index: Index,
    pub upcase: UpCaseTable,
    pub outcome: ScanOutcome,
}

fn read_record_at(
    vol: &Volume,
    extents: &[(u64, u64, u64)],
    cluster_size: u64,
    record_size: u64,
    record_number: u64,
    buf: &mut [u8],
) -> anything_ntfs_io::Result<()> {
    let byte_off_in_mft = record_number * record_size;
    let vcn = byte_off_in_mft / cluster_size;
    for &(evcn, elcn, elen) in extents {
        if vcn >= evcn && vcn < evcn + elen {
            let within = byte_off_in_mft - evcn * cluster_size;
            let phys = elcn * cluster_size + within;
            return vol.read_exact_at(phys, buf);
        }
    }
    Err(anything_ntfs_io::Error::TruncatedOutput {
        operation: "mft extent lookup",
        expected_at_least: buf.len(),
        returned: 0,
    })
}

fn extents_of(rec: &FileRecord) -> Option<Vec<(u64, u64, u64)>> {
    let attrs = anything_ntfs_parse::attributes(rec).ok()?;
    for attr in &attrs {
        if attr.attribute_type == AttributeType::Data && attr.name.is_none() {
            if let Some(nr) = attr.non_resident() {
                let runs = decode(nr.data_runs).ok()?;
                let mut out = vec![];
                for r in runs {
                    if let Some(lcn) = r.lcn {
                        out.push((r.vcn, lcn, r.length));
                    }
                }
                if !out.is_empty() {
                    return Some(out);
                }
            }
        }
    }
    None
}

pub fn scan_volume(vol: &Volume, volume_guid: [u8; 16]) -> ScanResult<ColdScan> {
    let journal = UsnJournal::query(vol)?;
    let scan_start_usn = journal.next_usn;

    let mut boot_buf = [0u8; 512];
    vol.read_exact_at(0, &mut boot_buf)?;
    let boot = BootSector::parse(&boot_buf).map_err(|_| ScanError::Malformed("boot sector"))?;
    let cluster = boot.cluster_size as u64;
    let recsize = boot.file_record_size as u64;

    let mut recbuf = vec![0u8; recsize as usize];
    vol.read_exact_at(boot.mft_lcn * cluster, &mut recbuf)?;
    let rec0 =
        FileRecord::parse(&recbuf, true).map_err(|_| ScanError::Malformed("mft record 0"))?;
    let extents = extents_of(&rec0).ok_or(ScanError::Malformed("mft data runs"))?;

    let mft_bytes = {
        let attrs = anything_ntfs_parse::attributes(&rec0)
            .map_err(|_| ScanError::Malformed("mft record 0 attrs"))?;
        let mut size = 0u64;
        for attr in &attrs {
            if attr.attribute_type == AttributeType::Data && attr.name.is_none() {
                if let Some(nr) = attr.non_resident() {
                    size = nr.real_size;
                }
            }
        }
        size
    };
    if mft_bytes == 0 {
        return Err(ScanError::Malformed("mft real size zero"));
    }
    let total_records = (mft_bytes / recsize) as usize;

    let identity_upcase = {
        let mut bytes = vec![0u8; anything_ntfs_parse::UPCASE_BYTE_LEN];
        for i in 0..anything_ntfs_parse::UPCASE_ENTRY_COUNT {
            bytes[i * 2] = (i & 0xff) as u8;
            bytes[i * 2 + 1] = (i >> 8) as u8;
        }
        UpCaseTable::parse(&bytes).expect("identity table is well-formed")
    };

    let mut index = Index::new(scan_start_usn);
    let mut upcase = identity_upcase;
    let mut outcome = ScanOutcome {
        watermark: Watermark {
            volume_guid,
            journal_id: journal.usn_journal_id,
            usn: scan_start_usn,
        },
        records_scanned: 0,
        in_use: 0,
        free: 0,
        torn: 0,
        parse_errors: 0,
        attribute_list_followed: 0,
        extension_records: 0,
    };

    let mut one = vec![0u8; recsize as usize];
    let chunk_records = (4 * 1024 * 1024 / recsize) as usize;
    let mut chunk = vec![0u8; chunk_records * recsize as usize];

    let mut recno = 0usize;
    'outer: for &(evcn, elcn, elen) in &extents {
        let _ = evcn;
        let extent_bytes = elen * cluster;
        let extent_records = extent_bytes / recsize;
        let mut pos_records = 0u64;
        while pos_records < extent_records {
            let want = (chunk_records as u64).min(extent_records - pos_records) as usize;
            let bytes = want * recsize as usize;
            let phys = elcn * cluster + pos_records * recsize;
            vol.read_exact_at(phys, &mut chunk[..bytes])?;
            for i in 0..want {
                let rec = &chunk[i * recsize as usize..(i + 1) * recsize as usize];
                process_record(
                    rec,
                    recno,
                    vol,
                    &extents,
                    cluster,
                    recsize,
                    &mut one,
                    &mut index,
                    &mut upcase,
                    &mut outcome,
                );
                recno += 1;
                if recno >= total_records {
                    break 'outer;
                }
            }
            pos_records += want as u64;
        }
    }

    outcome.records_scanned = recno;
    index.shrink_to_fit();
    Ok(ColdScan {
        index,
        upcase,
        outcome,
    })
}

#[allow(clippy::too_many_arguments)]
fn process_record(
    raw: &[u8],
    recno: usize,
    vol: &Volume,
    extents: &[(u64, u64, u64)],
    cluster: u64,
    recsize: u64,
    scratch: &mut [u8],
    index: &mut Index,
    upcase: &mut UpCaseTable,
    outcome: &mut ScanOutcome,
) {
    let parsed = match FileRecord::parse(raw, true) {
        Ok(p) => p,
        Err(_) => {
            if raw.iter().all(|b| *b == 0) {
                outcome.free += 1;
            } else {
                outcome.parse_errors += 1;
            }
            return;
        }
    };
    if !parsed.in_use() {
        outcome.free += 1;
        return;
    }
    if parsed.is_extension_record() {
        outcome.extension_records += 1;
        return;
    }
    if parsed.torn {
        outcome.torn += 1;
    }

    let mut data: RecordData = extract(&parsed);

    let has_list = anything_ntfs_parse::attributes(&parsed)
        .map(|attrs| {
            attrs
                .iter()
                .any(|a| a.attribute_type == AttributeType::AttributeList)
        })
        .unwrap_or(false);
    if has_list {
        outcome.attribute_list_followed += 1;
        follow_attribute_list(&parsed, vol, extents, cluster, recsize, scratch, &mut data);
    }

    let frn = (recno as u64) | ((parsed.sequence_number as u64) << 48);
    index.upsert_record(frn, &data);
    outcome.in_use += 1;

    if recno == 10 {
        if let Ok(attrs) = anything_ntfs_parse::attributes(&parsed) {
            for attr in &attrs {
                if attr.attribute_type != AttributeType::Data || attr.name.is_some() {
                    continue;
                }
                if let Some(v) = attr.resident_value() {
                    if let Ok(t) = UpCaseTable::parse(v) {
                        *upcase = t;
                    }
                } else if let Some(nr) = attr.non_resident() {
                    if let Ok(runs) = decode(nr.data_runs) {
                        let want = nr.real_size as usize;
                        let mut buf = vec![0u8; want];
                        let mut written = 0usize;
                        let mut io_ok = true;
                        for run in &runs {
                            if written >= want {
                                break;
                            }
                            let run_bytes = (run.length * cluster) as usize;
                            let Some(lcn) = run.lcn else {
                                written += run_bytes.min(want - written);
                                continue;
                            };
                            let take = run_bytes.min(want - written);
                            if vol
                                .read_exact_at(lcn * cluster, &mut buf[written..written + take])
                                .is_err()
                            {
                                io_ok = false;
                                break;
                            }
                            written += take;
                        }
                        if io_ok && written >= anything_ntfs_parse::UPCASE_BYTE_LEN {
                            if let Ok(t) = UpCaseTable::parse(&buf) {
                                *upcase = t;
                            }
                        }
                    }
                }
            }
        }
    }
}

fn follow_attribute_list(
    base: &FileRecord,
    vol: &Volume,
    extents: &[(u64, u64, u64)],
    cluster: u64,
    recsize: u64,
    scratch: &mut [u8],
    data: &mut RecordData,
) {
    let Ok(attrs) = anything_ntfs_parse::attributes(base) else {
        return;
    };
    for attr in &attrs {
        if attr.attribute_type != AttributeType::AttributeList {
            continue;
        }
        let mut owned;
        let value = if let Some(v) = attr.resident_value() {
            v
        } else if let Some(nr) = attr.non_resident() {
            let Ok(runs) = decode(nr.data_runs) else {
                continue;
            };
            let want = nr.real_size as usize;
            if want == 0 || want > 16 * 1024 * 1024 {
                continue;
            }
            let alloc = ((want as u64 + cluster - 1) / cluster * cluster) as usize;
            owned = vec![0u8; alloc];
            let mut written = 0usize;
            let mut io_ok = true;
            for run in &runs {
                if written >= want {
                    break;
                }
                let Some(lcn) = run.lcn else {
                    written += ((run.length * cluster) as usize).min(want - written);
                    continue;
                };
                let run_bytes = (run.length * cluster) as usize;
                let take = run_bytes.min(alloc - written);
                if vol
                    .read_exact_at(lcn * cluster, &mut owned[written..written + take])
                    .is_err()
                {
                    io_ok = false;
                    break;
                }
                written += take;
            }
            owned.truncate(want);
            if !io_ok || written == 0 {
                continue;
            }
            &owned
        } else {
            continue;
        };
        let dbg = std::env::var_os("NFA_DEBUG_ALIST").is_some();
        let Ok(entries) = anything_ntfs_parse::parse_attribute_list_entries(value) else {
            if dbg {
                eprintln!("[alist] rec#{:?}: entry parse FAILED", base.record_number);
            }
            continue;
        };
        if dbg {
            eprintln!(
                "[alist] rec#{:?}: {} entries",
                base.record_number,
                entries.len()
            );
        }
        for entry in entries {
            let idx = entry.base_file_reference.index();
            if idx == base.record_number.unwrap_or(u32::MAX) as u64 {
                continue;
            }
            if dbg {
                eprintln!(
                    "[alist]   entry type={:?} -> seg rec#{}",
                    entry.attribute_type, idx
                );
            }
            if read_record_at(vol, extents, cluster, recsize, idx, scratch).is_err() {
                if dbg {
                    eprintln!("[alist]   read rec#{} FAILED", idx);
                }
                continue;
            }
            let Ok(ext_rec) = FileRecord::parse(scratch, true) else {
                if dbg {
                    eprintln!("[alist]   parse rec#{} FAILED", idx);
                }
                continue;
            };
            let ext = extract(&ext_rec);
            if dbg {
                eprintln!(
                    "[alist]   rec#{} parsed: {} names, ext_in_use={} ext_is_ext={}",
                    idx,
                    ext.names.len(),
                    ext_rec.in_use(),
                    ext_rec.is_extension_record()
                );
            }
            for n in ext.names {
                if !data.names.contains(&n) {
                    data.names.push(n);
                }
            }
            if data.size == 0 && ext.size != 0 {
                data.size = ext.size;
            }
            if data.reparse_tag == 0 {
                data.reparse_tag = ext.reparse_tag;
            }
        }
    }
}

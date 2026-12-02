use crate::error::{ParseError, Result};
use crate::read::{lossy_utf16, slice, u16_at, u32_at, u64_at, utf16_units};

/// NTFS file reference number with the sequence number preserved.
///
/// The low 48 bits are the MFT entry index and the high 16 bits are the
/// sequence number. Keeping the raw value is important: a stale sequence must
/// never silently identify a reused MFT slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileReference {
    pub raw: u64,
}

impl FileReference {
    pub fn new(raw: u64) -> FileReference {
        FileReference { raw }
    }

    pub fn index(self) -> u64 {
        self.raw & 0x0000_ffff_ffff_ffff
    }

    pub fn sequence(self) -> u16 {
        (self.raw >> 48) as u16
    }

    pub fn is_zero(self) -> bool {
        self.raw == 0
    }
}

impl From<u64> for FileReference {
    fn from(raw: u64) -> Self {
        FileReference::new(raw)
    }
}

/// FILE record magic. `BAAD` is a recognized multi-sector-transfer/torn-write
/// indicator, not an unknown-magic hard error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRecordMagic {
    File,
    Baad,
}

/// Per-sector update-sequence-array fixup result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectorFixupStatus {
    Valid,
    NotApplied,
    SequenceMismatch { expected: u16, actual: u16 },
}

/// NTFS update-sequence stride. This is fixed at 512 bytes by the on-disk
/// format, independently of the volume's logical bytes-per-sector value.
pub const UPDATE_SEQUENCE_STRIDE: usize = 512;

/// A bounds-checked, fixup-decoded FILE record.
///
/// `data` is owned because fixup application is substitutive. If a sector
/// trailer mismatches, that sector is left in its raw on-disk form, the sector
/// is reported in `fixup_statuses`, and `torn` is set.
#[derive(Debug, Clone)]
pub struct FileRecord {
    data: Vec<u8>,
    pub magic: FileRecordMagic,
    pub torn: bool,
    pub usa_offset: u16,
    pub usa_count: u16,
    pub usa_sequence_number: u16,
    /// Fixed 512-byte update-sequence stride. Kept as a field so callers can
    /// correlate `fixup_statuses` with byte ranges without external constants.
    pub fixup_stride: usize,
    pub fixup_statuses: Vec<SectorFixupStatus>,
    pub logfile_sequence_number: u64,
    pub sequence_number: u16,
    pub hard_link_count: u16,
    pub first_attribute_offset: u16,
    pub flags: u16,
    pub used_size: u32,
    pub allocated_size: u32,
    pub base_frn: Option<FileReference>,
    pub next_attribute_instance: u16,
    pub record_number: Option<u32>,
    usa_end: usize,
}

impl FileRecord {
    /// Parse one FILE record.
    ///
    /// When `seq_fixup_allowed` is true, every sector trailer covered by the
    /// update sequence array is compared with the USA sequence number and, on
    /// match only, replaced by its saved bytes. When false, no fixup validation
    /// or substitution is performed and all sector statuses are `NotApplied`.
    ///
    /// The update sequence number stride is fixed at 512 bytes by NTFS, so no
    /// volume sector-size parameter is needed. `usa_count - 1` determines the
    /// protected record length; extra trailing input bytes are ignored, which
    /// also makes this function usable on a batch containing concatenated records.
    pub fn parse(input: &[u8], seq_fixup_allowed: bool) -> Result<FileRecord> {
        const FILE_HEADER_MIN: usize = 0x30;
        if input.len() < FILE_HEADER_MIN {
            return Err(ParseError::Truncated {
                context: "FILE record header",
                offset: 0,
                needed: FILE_HEADER_MIN,
                available: input.len(),
            });
        }

        let magic_bytes = slice(input, 0, 4, "FILE record magic")?;
        let magic_array = [
            magic_bytes[0],
            magic_bytes[1],
            magic_bytes[2],
            magic_bytes[3],
        ];
        let magic = match &magic_array {
            b"FILE" => FileRecordMagic::File,
            b"BAAD" => FileRecordMagic::Baad,
            _ => return Err(ParseError::InvalidFileRecordMagic(magic_array)),
        };

        let usa_offset = u16_at(input, 0x04, "USA offset")?;
        let usa_count = u16_at(input, 0x06, "USA count")?;
        if usa_count < 2 {
            return Err(ParseError::InvalidUsa(
                "USA count must include sequence plus one sector",
            ));
        }
        let protected_sectors = usize::from(usa_count - 1);

        let logfile_sequence_number = u64_at(input, 0x08, "logfile sequence number")?;
        let sequence_number = u16_at(input, 0x10, "file record sequence number")?;
        let hard_link_count = u16_at(input, 0x12, "hard link count")?;
        let first_attribute_offset = u16_at(input, 0x14, "first attribute offset")?;
        let flags = u16_at(input, 0x16, "file record flags")?;
        let used_size = u32_at(input, 0x18, "file record used size")?;
        let allocated_size = u32_at(input, 0x1c, "file record allocated size")?;
        let base_raw = u64_at(input, 0x20, "base file record reference")?;
        let next_attribute_instance = u16_at(input, 0x28, "next attribute instance")?;
        let record_number = u32_at(input, 0x2c, "file record number").ok();

        let record_len = protected_sectors
            .checked_mul(UPDATE_SEQUENCE_STRIDE)
            .ok_or(ParseError::IntegerOverflow("protected FILE record length"))?;
        if record_len < FILE_HEADER_MIN {
            return Err(ParseError::InvalidUsa(
                "protected record length is smaller than the FILE header",
            ));
        }
        if input.len() < record_len {
            return Err(ParseError::Truncated {
                context: "fixup-protected FILE record",
                offset: 0,
                needed: record_len,
                available: input.len(),
            });
        }
        if usize::try_from(allocated_size).ok() != Some(record_len) {
            return Err(ParseError::InvalidFileRecord(
                "allocated size does not equal the USA-protected record length",
            ));
        }
        if used_size > allocated_size {
            return Err(ParseError::InvalidFileRecord(
                "used size exceeds allocated record size",
            ));
        }

        if usa_offset % 2 != 0 {
            return Err(ParseError::InvalidUsa("USA offset is not USHORT-aligned"));
        }
        let usa_len = usize::from(usa_count)
            .checked_mul(2)
            .ok_or(ParseError::IntegerOverflow("USA byte length"))?;
        let usa_end = usize::from(usa_offset)
            .checked_add(usa_len)
            .ok_or(ParseError::IntegerOverflow("USA end offset"))?;
        // MULTI_SECTOR_HEADER requires the array to end before the final
        // USHORT of the first 512-byte stride (bytes 510..512).
        if usa_end > UPDATE_SEQUENCE_STRIDE - 2 {
            return Err(ParseError::InvalidUsa(
                "USA overlaps the first protected sector trailer",
            ));
        }
        if usa_end > record_len {
            return Err(ParseError::Truncated {
                context: "update sequence array",
                offset: usize::from(usa_offset),
                needed: usa_len,
                available: record_len,
            });
        }

        let usa_sequence_number = u16_at(input, usize::from(usa_offset), "USA sequence number")?;
        let mut data = input
            .get(..record_len)
            .ok_or(ParseError::Truncated {
                context: "FILE record",
                offset: 0,
                needed: record_len,
                available: input.len(),
            })?
            .to_vec();

        let mut fixup_statuses = Vec::with_capacity(protected_sectors);
        let mut fixup_torn = false;
        for sector_index in 0..protected_sectors {
            if !seq_fixup_allowed {
                fixup_statuses.push(SectorFixupStatus::NotApplied);
                continue;
            }

            let trailer_offset = sector_index
                .checked_add(1)
                .and_then(|n| n.checked_mul(UPDATE_SEQUENCE_STRIDE))
                .and_then(|n| n.checked_sub(2))
                .ok_or(ParseError::IntegerOverflow("sector trailer offset"))?;
            let actual = u16_at(&data, trailer_offset, "sector fixup trailer")?;
            if actual == usa_sequence_number {
                let replacement_offset = usize::from(usa_offset)
                    .checked_add(2)
                    .and_then(|n| n.checked_add(sector_index.checked_mul(2)?))
                    .ok_or(ParseError::IntegerOverflow("USA replacement offset"))?;
                let lo = *slice(&data, replacement_offset, 1, "USA replacement low byte")?
                    .first()
                    .ok_or(ParseError::InvalidUsa("missing replacement low byte"))?;
                let hi = *slice(
                    &data,
                    replacement_offset + 1,
                    1,
                    "USA replacement high byte",
                )?
                .first()
                .ok_or(ParseError::InvalidUsa("missing replacement high byte"))?;
                let first = data
                    .get_mut(trailer_offset)
                    .ok_or(ParseError::InvalidUsa("trailer low byte out of bounds"))?;
                *first = lo;
                let second = data
                    .get_mut(trailer_offset + 1)
                    .ok_or(ParseError::InvalidUsa("trailer high byte out of bounds"))?;
                *second = hi;
                fixup_statuses.push(SectorFixupStatus::Valid);
            } else {
                fixup_torn = true;
                fixup_statuses.push(SectorFixupStatus::SequenceMismatch {
                    expected: usa_sequence_number,
                    actual,
                });
            }
        }

        let torn = fixup_torn || magic == FileRecordMagic::Baad;
        let base_frn = if base_raw == 0 {
            None
        } else {
            Some(FileReference::new(base_raw))
        };

        Ok(FileRecord {
            data,
            magic,
            torn,
            usa_offset,
            usa_count,
            usa_sequence_number,
            fixup_stride: UPDATE_SEQUENCE_STRIDE,
            fixup_statuses,
            logfile_sequence_number,
            sequence_number,
            hard_link_count,
            first_attribute_offset,
            flags,
            used_size,
            allocated_size,
            base_frn,
            next_attribute_instance,
            record_number,
            usa_end,
        })
    }

    /// Fixed-up record bytes. The length is the selected record length, not
    /// necessarily the full caller-provided input length.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn in_use(&self) -> bool {
        self.flags & 0x0001 != 0
    }

    pub fn is_dir(&self) -> bool {
        self.flags & 0x0002 != 0
    }

    /// Alias using the contract vocabulary for `sequence_number`.
    pub fn sequence(&self) -> u16 {
        self.sequence_number
    }

    /// Alias using the contract spelling for `hard_link_count`.
    pub fn hardlink_count(&self) -> u16 {
        self.hard_link_count
    }

    /// True when the base file record reference is nonzero.
    pub fn is_extension_record(&self) -> bool {
        self.base_frn.is_some()
    }
}

/// NTFS attribute type codes. `Other` preserves unknown or future type codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeType {
    StandardInformation,
    AttributeList,
    FileName,
    ObjectId,
    SecurityDescriptor,
    VolumeName,
    VolumeInformation,
    Data,
    IndexRoot,
    IndexAllocation,
    Bitmap,
    ReparsePoint,
    ExtendedAttributeInformation,
    ExtendedAttribute,
    PropertySet,
    LoggedUtilityStream,
    Other(u32),
}

impl AttributeType {
    pub fn from_u32(raw: u32) -> AttributeType {
        match raw {
            0x10 => AttributeType::StandardInformation,
            0x20 => AttributeType::AttributeList,
            0x30 => AttributeType::FileName,
            0x40 => AttributeType::ObjectId,
            0x50 => AttributeType::SecurityDescriptor,
            0x60 => AttributeType::VolumeName,
            0x70 => AttributeType::VolumeInformation,
            0x80 => AttributeType::Data,
            0x90 => AttributeType::IndexRoot,
            0xa0 => AttributeType::IndexAllocation,
            0xb0 => AttributeType::Bitmap,
            0xc0 => AttributeType::ReparsePoint,
            0xd0 => AttributeType::ExtendedAttributeInformation,
            0xe0 => AttributeType::ExtendedAttribute,
            0xf0 => AttributeType::PropertySet,
            0x100 => AttributeType::LoggedUtilityStream,
            other => AttributeType::Other(other),
        }
    }

    pub fn raw(self) -> u32 {
        match self {
            AttributeType::StandardInformation => 0x10,
            AttributeType::AttributeList => 0x20,
            AttributeType::FileName => 0x30,
            AttributeType::ObjectId => 0x40,
            AttributeType::SecurityDescriptor => 0x50,
            AttributeType::VolumeName => 0x60,
            AttributeType::VolumeInformation => 0x70,
            AttributeType::Data => 0x80,
            AttributeType::IndexRoot => 0x90,
            AttributeType::IndexAllocation => 0xa0,
            AttributeType::Bitmap => 0xb0,
            AttributeType::ReparsePoint => 0xc0,
            AttributeType::ExtendedAttributeInformation => 0xd0,
            AttributeType::ExtendedAttribute => 0xe0,
            AttributeType::PropertySet => 0xf0,
            AttributeType::LoggedUtilityStream => 0x100,
            AttributeType::Other(raw) => raw,
        }
    }
}

/// Resident attribute payload view.
#[derive(Debug, Clone)]
pub struct ResidentAttribute<'a> {
    pub value_length: u32,
    pub value_offset: u16,
    pub indexed_flag: u8,
    pub value: &'a [u8],
}

/// Non-resident attribute header fields and raw runlist bytes.
#[derive(Debug, Clone)]
pub struct NonResidentAttribute<'a> {
    pub lowest_vcn: u64,
    pub highest_vcn: u64,
    pub data_runs_offset: u16,
    /// Raw compression unit field at attribute offset 0x22. NTFS documentation
    /// treats this as an encoded compression-unit exponent/count depending on
    /// context, so no semantic interpretation is applied here.
    pub compression_unit: u16,
    pub allocated_size: u64,
    pub real_size: u64,
    pub initialized_size: u64,
    /// Optional total allocated/compressed size field at offset 0x40. Public
    /// documentation disagrees on the exact sparse-file semantics; this parser
    /// exposes it for the first segment of compression-layout attributes and
    /// otherwise leaves the bytes only in the backing record.
    pub compressed_size: Option<u64>,
    pub data_runs: &'a [u8],
}

/// Attribute body form.
#[derive(Debug, Clone)]
pub enum AttributeForm<'a> {
    Resident(ResidentAttribute<'a>),
    NonResident(NonResidentAttribute<'a>),
}

/// One decoded attribute header. Payload bytes remain borrowed from the owning
/// `FileRecord`, so no unbounded copying occurs while iterating.
#[derive(Debug, Clone)]
pub struct Attribute<'a> {
    pub offset: usize,
    pub type_code: u32,
    pub attribute_type: AttributeType,
    pub length: u32,
    pub non_resident: bool,
    pub name_length_chars: u8,
    pub name_offset: u16,
    pub name_units: Vec<u16>,
    pub name: Option<String>,
    pub flags: u16,
    pub instance: u16,
    pub form: AttributeForm<'a>,
}

impl<'a> Attribute<'a> {
    pub fn resident_value(&self) -> Option<&'a [u8]> {
        match &self.form {
            AttributeForm::Resident(resident) => Some(resident.value),
            AttributeForm::NonResident(_) => None,
        }
    }

    pub fn non_resident(&self) -> Option<&NonResidentAttribute<'a>> {
        match &self.form {
            AttributeForm::NonResident(nonresident) => Some(nonresident),
            AttributeForm::Resident(_) => None,
        }
    }
}

/// Iterate all attributes in a file record until the 0xffffffff end marker or
/// the end of the record's used attribute region. Every length and offset is
/// checked before use. Any malformed attribute terminates iteration with an
/// error; iteration itself is bounded by the record length.
pub fn for_each_attribute<'a, F>(record: &'a FileRecord, mut f: F) -> Result<()>
where
    F: FnMut(Attribute<'a>),
{
    let data = record.data();
    let first = usize::from(record.first_attribute_offset);
    if first < record.usa_end || first >= data.len() || !first.is_multiple_of(8) {
        return Err(ParseError::InvalidAttribute {
            offset: first,
            reason: "first attribute offset overlaps the header/USA, is unaligned, or is outside the record",
        });
    }

    let used = usize::try_from(record.used_size).unwrap_or(usize::MAX);
    let end = if used >= first && used <= data.len() {
        used
    } else {
        data.len()
    };

    let mut pos = first;
    let mut saw_end_marker = false;
    while pos < end {
        let remaining = end - pos;
        if remaining < 4 {
            return Err(ParseError::InvalidAttribute {
                offset: pos,
                reason: "trailing attribute bytes too short for end marker",
            });
        }
        let type_code = u32_at(data, pos, "attribute type")?;
        if type_code == 0xffff_ffff {
            saw_end_marker = true;
            break;
        }

        let attr_len_u32 = u32_at(data, pos + 4, "attribute length")?;
        let attr_len = usize::try_from(attr_len_u32).map_err(|_| ParseError::InvalidAttribute {
            offset: pos,
            reason: "attribute length does not fit usize",
        })?;
        if attr_len < 0x10 || attr_len % 8 != 0 {
            return Err(ParseError::InvalidAttribute {
                offset: pos,
                reason:
                    "attribute length is smaller than the common header or is not 8-byte aligned",
            });
        }
        let attr_end = pos
            .checked_add(attr_len)
            .ok_or(ParseError::IntegerOverflow("attribute end offset"))?;
        if attr_end > end {
            return Err(ParseError::Truncated {
                context: "attribute",
                offset: pos,
                needed: attr_len,
                available: end.saturating_sub(pos),
            });
        }

        let attr = slice(data, pos, attr_len, "attribute bytes")?;
        let non_resident = *slice(attr, 8, 1, "attribute non-resident flag")?
            .first()
            .ok_or(ParseError::InvalidAttribute {
                offset: pos,
                reason: "missing non-resident flag",
            })?
            != 0;
        let name_length_chars = *slice(attr, 9, 1, "attribute name length")?.first().ok_or(
            ParseError::InvalidAttribute {
                offset: pos,
                reason: "missing name length",
            },
        )?;
        let name_offset = u16_at(attr, 0x0a, "attribute name offset")?;
        let flags = u16_at(attr, 0x0c, "attribute flags")?;
        let instance = u16_at(attr, 0x0e, "attribute instance")?;

        // The base non-resident fixed header is always 0x40 bytes. The
        // optional compressed/total-size field at 0x40 is validated after the
        // VCN and compression fields have been read; it is not part of the
        // minimum header for every compressed segment.
        let fixed_header_len = if non_resident { 0x40 } else { 0x18 };
        let mut name_range = None;
        let name_units = if name_length_chars == 0 {
            Vec::new()
        } else {
            let name_bytes_len = usize::from(name_length_chars)
                .checked_mul(2)
                .ok_or(ParseError::IntegerOverflow("attribute name byte length"))?;
            let name_start = usize::from(name_offset);
            if name_start < fixed_header_len {
                return Err(ParseError::InvalidAttribute {
                    offset: pos,
                    reason: "attribute name overlaps the fixed attribute header",
                });
            }
            let name_end = name_start
                .checked_add(name_bytes_len)
                .ok_or(ParseError::IntegerOverflow("attribute name end"))?;
            let name_bytes = slice(attr, name_start, name_bytes_len, "attribute UTF-16 name")
                .map_err(|_| ParseError::InvalidAttribute {
                    offset: pos,
                    reason: "attribute name is outside the attribute",
                })?;
            name_range = Some((name_start, name_end));
            utf16_units(name_bytes)?
        };
        let name = if name_units.is_empty() && name_length_chars == 0 {
            None
        } else {
            Some(lossy_utf16(&name_units))
        };

        let form = if non_resident {
            if attr_len < 0x40 {
                return Err(ParseError::InvalidAttribute {
                    offset: pos,
                    reason: "non-resident attribute shorter than its fixed header",
                });
            }
            let lowest_vcn = u64_at(attr, 0x10, "lowest VCN")?;
            let highest_vcn = u64_at(attr, 0x18, "highest VCN")?;
            // VCN fields are signed on disk even though they are exposed as
            // bit-exact u64 values. In particular, an empty extent can use -1.
            if (highest_vcn as i64) < (lowest_vcn as i64) {
                return Err(ParseError::InvalidAttribute {
                    offset: pos,
                    reason: "highest VCN is lower than lowest VCN",
                });
            }
            let data_runs_offset = u16_at(attr, 0x20, "data runs offset")?;
            if usize::from(data_runs_offset) < fixed_header_len
                || usize::from(data_runs_offset) > attr_len
            {
                return Err(ParseError::InvalidAttribute {
                    offset: pos,
                    reason: "data runs offset overlaps the header or is outside the attribute",
                });
            }
            if let Some((name_start, name_end)) = name_range {
                let runs_start = usize::from(data_runs_offset);
                if name_start < attr_len && runs_start < name_end {
                    return Err(ParseError::InvalidAttribute {
                        offset: pos,
                        reason: "attribute name overlaps non-resident data runs",
                    });
                }
            }
            let compression_unit = u16_at(attr, 0x22, "compression unit")?;
            let allocated_size = u64_at(attr, 0x28, "non-resident allocated size")?;
            let real_size = u64_at(attr, 0x30, "non-resident real size")?;
            let initialized_size = u64_at(attr, 0x38, "non-resident initialized size")?;
            // The field at 0x40 is the total allocated/compressed size only on
            // the first segment (lowest VCN zero) of a compressed attribute.
            // Compression methods occupy the low byte of the flags, so test the
            // documented mask rather than only bit zero. Sparse-only handling is
            // ambiguous in public documentation, so sparse by itself does not
            // trigger this layout choice; the raw bytes remain available through
            // the attribute slice in the caller's record.
            let has_compression_layout = flags & 0x00ff != 0 || compression_unit != 0;
            let compressed_size = if has_compression_layout && lowest_vcn == 0 {
                if attr_len < 0x48 || usize::from(data_runs_offset) < 0x48 {
                    return Err(ParseError::InvalidAttribute {
                        offset: pos,
                        reason: "compressed first segment lacks room for compressed-size field",
                    });
                }
                if let Some((name_start, _)) = name_range {
                    if name_start < 0x48 {
                        return Err(ParseError::InvalidAttribute {
                            offset: pos,
                            reason: "attribute name overlaps compressed-size field",
                        });
                    }
                }
                Some(u64_at(attr, 0x40, "non-resident compressed size")?)
            } else {
                None
            };
            let data_runs = slice(
                attr,
                usize::from(data_runs_offset),
                attr_len - usize::from(data_runs_offset),
                "non-resident data runs",
            )?;
            AttributeForm::NonResident(NonResidentAttribute {
                lowest_vcn,
                highest_vcn,
                data_runs_offset,
                compression_unit,
                allocated_size,
                real_size,
                initialized_size,
                compressed_size,
                data_runs,
            })
        } else {
            if attr_len < 0x18 {
                return Err(ParseError::InvalidAttribute {
                    offset: pos,
                    reason: "resident attribute shorter than its fixed header",
                });
            }
            let value_length = u32_at(attr, 0x10, "resident value length")?;
            let value_offset = u16_at(attr, 0x14, "resident value offset")?;
            if usize::from(value_offset) < 0x18 {
                return Err(ParseError::InvalidAttribute {
                    offset: pos,
                    reason: "resident value overlaps the fixed header",
                });
            }
            let value_len =
                usize::try_from(value_length).map_err(|_| ParseError::InvalidAttribute {
                    offset: pos,
                    reason: "resident value length does not fit usize",
                })?;
            let value_start = usize::from(value_offset);
            let value_end = value_start
                .checked_add(value_len)
                .ok_or(ParseError::IntegerOverflow("resident value end"))?;
            if value_end > attr_len {
                return Err(ParseError::InvalidAttribute {
                    offset: pos,
                    reason: "resident value extends beyond the attribute",
                });
            }
            if let Some((name_start, name_end)) = name_range {
                if value_len != 0 && name_start < value_end && value_start < name_end {
                    return Err(ParseError::InvalidAttribute {
                        offset: pos,
                        reason: "resident value overlaps attribute name",
                    });
                }
            }
            let indexed_flag = *slice(attr, 0x16, 1, "resident indexed flag")?
                .first()
                .ok_or(ParseError::InvalidAttribute {
                    offset: pos,
                    reason: "missing resident indexed flag",
                })?;
            let value = slice(attr, value_start, value_len, "resident attribute value")?;
            AttributeForm::Resident(ResidentAttribute {
                value_length,
                value_offset,
                indexed_flag,
                value,
            })
        };

        f(Attribute {
            offset: pos,
            type_code,
            attribute_type: AttributeType::from_u32(type_code),
            length: attr_len_u32,
            non_resident,
            name_length_chars,
            name_offset,
            name_units,
            name,
            flags,
            instance,
            form,
        });

        pos = attr_end;
    }

    if !saw_end_marker {
        return Err(ParseError::InvalidAttribute {
            offset: end,
            reason: "attribute sequence has no 0xffffffff end marker",
        });
    }
    Ok(())
}

/// Collect all attributes. This is a convenience wrapper around
/// [`for_each_attribute`]; multi-instance attributes are not deduplicated.
pub fn attributes(record: &FileRecord) -> Result<Vec<Attribute<'_>>> {
    let mut out = Vec::new();
    for_each_attribute(record, |attr| out.push(attr))?;
    Ok(out)
}

//! Live read-only probes against the system C: volume.
//!
//! These tests intentionally require an elevated administrator token. They are
//! marked ignored so a normal unprivileged `cargo test` does not fail. Run:
//! `cargo test -p ntfs-io -- --ignored --nocapture`.

use ntfs_io::{
    raw_record_version, volume_guid, volume_guid_path, EnumUsnOptions, ReadUsnOptions, UsnJournal,
    Volume,
};

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn open_c() -> Volume {
    Volume::open("C").expect("open \\\\.\\C: (requires elevated administrator)")
}

#[test]
#[ignore = "requires elevated administrator access to the live C: volume"]
fn boot_signature_probe() {
    let volume = open_c();
    let mut boot = [0u8; 512];
    let read = volume.read_at(0, &mut boot).unwrap();
    println!("read_at(0) bytes={read}");
    println!("boot[0..16]={}", hex(&boot[..16]));
    assert_eq!(read, 512);
    assert_eq!(&boot[..3], &[0xEB, 0x52, 0x90]);
    assert_eq!(&boot[3..8], b"NTFS ");
}

#[test]
#[ignore = "requires elevated administrator access to the live C: volume"]
fn ntfs_volume_data_probe() {
    let volume = open_c();
    let data = volume.query_ntfs_volume_data().unwrap();
    println!("volume serial=0x{:016X}", data.volume_serial_number);
    println!("number sectors={}", data.number_sectors);
    println!(
        "total clusters={} free clusters={}",
        data.total_clusters, data.free_clusters
    );
    println!("total reserved={}", data.total_reserved);
    println!(
        "bytes/sector={} bytes/cluster={} bytes/file-record={} clusters/file-record={}",
        data.bytes_per_sector,
        data.bytes_per_cluster,
        data.bytes_per_file_record_segment,
        data.clusters_per_file_record_segment
    );
    println!(
        "mft valid length={} start lcn={} mirr start lcn={} zone={}..{}",
        data.mft_valid_data_length,
        data.mft_start_lcn,
        data.mft2_start_lcn,
        data.mft_zone_start,
        data.mft_zone_end
    );
    println!("ntfs volume data bytes returned={}", data.bytes_returned);
    assert_eq!(data.bytes_per_sector, 512);
    assert!(data.bytes_per_cluster >= data.bytes_per_sector);
    assert!(data.bytes_per_file_record_segment >= 256);
    assert!(data.number_sectors > 0);
}

#[test]
#[ignore = "requires elevated administrator access to the live C: volume"]
fn usn_journal_query_probe() {
    let volume = open_c();
    let journal = UsnJournal::query(&volume).unwrap();
    println!("journal id=0x{:016X}", journal.usn_journal_id);
    println!(
        "first usn=0x{:X} next usn=0x{:X} lowest valid=0x{:X} max usn=0x{:X}",
        journal.first_usn, journal.next_usn, journal.lowest_valid_usn, journal.max_usn
    );
    println!(
        "maximum size={} allocation delta={} bytes returned={}",
        journal.maximum_size, journal.allocation_delta, journal.bytes_returned
    );
    println!(
        "record versions supported={:?}..={:?} flags={:?} range chunk={:?} threshold={:?}",
        journal.min_supported_major_version,
        journal.max_supported_major_version,
        journal.flags,
        journal.range_track_chunk_size,
        journal.range_track_file_size_threshold
    );
    assert_ne!(journal.usn_journal_id, 0);
    assert!(journal.next_usn >= journal.first_usn);
    assert!(journal.allocation_delta > 0);
}

#[test]
#[ignore = "requires elevated administrator access to the live C: volume"]
fn file_record_frn5_probe() {
    let volume = open_c();
    let record = volume.fsctl_get_ntfs_file_record_detailed(5).unwrap();
    println!(
        "requested frn=5 returned frn=0x{:X} record len={} ioctl bytes returned={}",
        record.file_reference_number,
        record.bytes.len(),
        record.bytes_returned
    );
    println!("record[0..16]={}", hex(&record.bytes[..16]));
    assert_eq!(&record.bytes[..4], b"FILE");
}

#[test]
#[ignore = "requires elevated administrator access to the live C: volume"]
fn volume_guid_probe() {
    let path = volume_guid_path("C").unwrap();
    let guid = volume_guid("C").unwrap();
    println!("volume guid path={path}");
    println!("volume guid={guid} braced={}", guid.to_braced_string());
    assert!(path.starts_with("\\\\?\\Volume{"));
    assert!(path.ends_with("}\\") || path.ends_with("}"));

    let by_guid = Volume::open(&path).unwrap();
    let data = by_guid.query_ntfs_volume_data().unwrap();
    println!(
        "opened volume by GUID path as {} bytes/sector={}",
        by_guid.path(),
        data.bytes_per_sector
    );
    assert!(by_guid.path().starts_with("\\\\?\\Volume{"));
}

#[test]
#[ignore = "requires elevated administrator access to the live C: volume"]
fn usn_read_probe() {
    let volume = open_c();
    let journal = UsnJournal::query(&volume).unwrap();
    let options = ReadUsnOptions::immediate(journal.first_usn, 0xFFFF_FFFF, journal.usn_journal_id)
        .buffer_size(64 * 1024)
        // Exercise the 48-byte V1 input layout while restricting output to the
        // classic NTFS V2 record format.
        .major_version_range(2, 2);
    let mut iterator = UsnJournal::read_batches_with_options(&volume, options.clone()).unwrap();
    let batch = iterator.next().expect("one immediate read batch").unwrap();
    let count = batch.record_count();
    println!(
        "read start=0x{:X} continuation=0x{:X} bytes={} records={} trailing={} status={:?}",
        journal.first_usn,
        batch.continuation_usn(),
        batch.raw_output().len(),
        count,
        batch.trailing_bytes().len(),
        batch.os_error().map(|error| error.code)
    );
    for (index, record) in batch.records().take(5).enumerate() {
        println!(
            "read record[{index}] len={} version={:?} first8={}",
            record.len(),
            raw_record_version(record),
            hex(&record[..8])
        );
        assert_eq!(record.len() % 8, 0);
    }
    assert!(batch.raw_output().len() >= 8);
    assert!(batch.continuation_usn() >= journal.first_usn);
    assert!(
        count > 0,
        "the live C: journal should have records at FirstUsn"
    );

    // Exercise the record-flattening iterator API as well as the batch API.
    let mut record_iterator = UsnJournal::read_with_options(&volume, options).unwrap();
    let first = record_iterator
        .next()
        .expect("one flattened USN record")
        .unwrap();
    println!(
        "flattened read record len={} version={:?} continuation=0x{:X}",
        first.len(),
        first.version(),
        first.continuation_usn()
    );
    assert_eq!(first.len() % 8, 0);

    // Exercise the contract-shaped compatibility constructor too.
    let mut compat =
        UsnJournal::read(&volume, journal.first_usn, 0xFFFF_FFFF, 0, false, 0).unwrap();
    let compat_first = compat
        .next()
        .expect("one compatibility-mode USN record")
        .unwrap();
    println!(
        "compat read record len={} continuation=0x{:X}",
        compat_first.len(),
        compat_first.continuation_usn()
    );

    // A nonzero BytesToWaitFor selects the blocking form of the input. Because
    // records already exist at FirstUsn, this probe returns immediately rather
    // than sleeping, but it still exercises the blocking-mode ioctl marshaling.
    let blocking =
        ReadUsnOptions::blocking(journal.first_usn, 0xFFFF_FFFF, journal.usn_journal_id, 1, 1)
            .buffer_size(64 * 1024)
            .major_version_range(2, 2);
    let blocking_batch = UsnJournal::read_batch_once(&volume, &blocking).unwrap();
    println!(
        "blocking-mode probe continuation=0x{:X} records={}",
        blocking_batch.continuation_usn(),
        blocking_batch.record_count()
    );
    assert!(blocking_batch.record_count() > 0);
}

#[test]
#[ignore = "requires elevated administrator access to the live C: volume"]
fn usn_enum_probe() {
    let volume = open_c();
    let journal = UsnJournal::query(&volume).unwrap();
    let options = EnumUsnOptions::new(0, journal.next_usn)
        .buffer_size(64 * 1024)
        // Exercise the 32-byte MFT_ENUM_DATA_V1 input layout.
        .major_version_range(2, 2);
    let iterator = UsnJournal::enum_batches(&volume, options.clone()).unwrap();

    let mut batches = 0usize;
    let mut records = 0usize;
    let mut more_data_batches = 0usize;
    let mut trailing_bytes = 0usize;
    let mut first_continuation = None;
    let mut last_continuation = None;
    let mut versions = std::collections::BTreeMap::<(u16, u16), usize>::new();

    for batch in iterator {
        let batch = batch.unwrap();
        if first_continuation.is_none() {
            first_continuation = Some(batch.continuation_file_reference_number());
        }
        last_continuation = Some(batch.continuation_file_reference_number());
        batches += 1;
        records += batch.record_count();
        trailing_bytes += batch.trailing_bytes().len();
        if batch.os_error().is_some() {
            more_data_batches += 1;
        }
        for record in batch.records() {
            if let Some(version) = raw_record_version(record) {
                *versions.entry(version).or_insert(0) += 1;
            }
        }
        if records >= 256 || batches >= 10 {
            break;
        }
    }

    println!(
        "enum batches={batches} records={records} first continuation=0x{:X} last continuation=0x{:X}",
        first_continuation.unwrap_or(0),
        last_continuation.unwrap_or(0)
    );
    println!(
        "enum data-bearing error batches={more_data_batches} trailing bytes total={trailing_bytes} versions={versions:?}"
    );
    assert!(batches > 0);
    assert!(records > 0);

    let mut record_iterator = UsnJournal::enum_data(&volume, options).unwrap();
    let first = record_iterator
        .next()
        .expect("one flattened enum record")
        .unwrap();
    println!(
        "flattened enum record len={} version={:?} continuation frn=0x{:X}",
        first.len(),
        first.version(),
        first.continuation_file_reference_number()
    );
    assert_eq!(first.len() % 8, 0);

    let mut enum_all = UsnJournal::enum_all(&volume, 0, journal.next_usn).unwrap();
    let enum_all_first = enum_all.next().expect("one enum_all USN record").unwrap();
    println!(
        "enum_all first record len={} continuation frn=0x{:X}",
        enum_all_first.len(),
        enum_all_first.continuation_file_reference_number()
    );
}

#[test]
#[ignore = "requires elevated administrator access to the live C: volume"]
fn usn_enum_tiny_buffer_probe() {
    let volume = open_c();
    let journal = UsnJournal::query(&volume).unwrap();
    for buffer_size in [8usize, 64] {
        let options = EnumUsnOptions::new(0, journal.next_usn)
            .buffer_size(buffer_size)
            .major_version_range(2, 2);
        let mut iterator = UsnJournal::enum_batches(&volume, options).unwrap();
        match iterator.next() {
            Some(Ok(batch)) => {
                println!(
                    "tiny enum buffer size={buffer_size} produced batch bytes={} records={} continuation=0x{:X} status={:?} trailing={}",
                    batch.raw_output().len(),
                    batch.record_count(),
                    batch.continuation_file_reference_number(),
                    batch.os_error().map(|error| error.code),
                    batch.trailing_bytes().len()
                );
            }
            Some(Err(error)) => {
                println!("tiny enum buffer size={buffer_size} surfaced error: {error}");
            }
            None => panic!("tiny enum buffer unexpectedly produced no outcome"),
        }
    }
}

#[test]
#[ignore = "requires elevated administrator access and scans the live C: MFT once"]
fn usn_enum_eof_probe() {
    let volume = open_c();
    let journal = UsnJournal::query(&volume).unwrap();
    let options = EnumUsnOptions::new(0, journal.next_usn)
        .buffer_size(1024 * 1024)
        .major_version_range(2, 2);
    let mut iterator = UsnJournal::enum_batches(&volume, options).unwrap();
    let mut batches = 0usize;
    let mut records = 0usize;
    let mut trailing_bytes = 0usize;
    let mut data_bearing_errors = std::collections::BTreeMap::<u32, usize>::new();

    for item in iterator.by_ref() {
        let batch = item.unwrap();
        batches += 1;
        records += batch.record_count();
        trailing_bytes += batch.trailing_bytes().len();
        if let Some(error) = batch.os_error() {
            *data_bearing_errors.entry(error.code).or_insert(0) += 1;
        }
    }

    let termination = iterator
        .termination_os_error()
        .expect("FSCTL_ENUM_USN_DATA must terminate with ERROR_HANDLE_EOF");
    println!(
        "enum eof batches={batches} records={records} trailing={trailing_bytes} final frn=0x{:X} termination={} data-bearing-errors={data_bearing_errors:?}",
        iterator.next_file_reference_number(),
        termination.code
    );
    assert_eq!(termination.code, 38); // ERROR_HANDLE_EOF
    assert!(batches > 0);
    assert!(records > 0);
    assert_eq!(trailing_bytes, 0);
}

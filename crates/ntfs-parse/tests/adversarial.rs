use arbitrary::Arbitrary;
use ntfs_parse::attribute_types::{
    parse_attribute_list_entries, parse_reparse_point, AttributeListPayload,
    IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
};
use ntfs_parse::file_record::{attributes, AttributeType, FileRecord, SectorFixupStatus};
use ntfs_parse::upcase::{upcase, UpCaseTable, UPCASE_BYTE_LEN};
use ntfs_parse::usn::{self, Record};
use ntfs_parse::{boot::BootSector, data_runs, fuzz, ParseError};
use proptest::prelude::*;

fn align8(n: usize) -> usize {
    (n + 7) & !7
}

fn put_u16(buf: &mut [u8], off: usize, value: u16) {
    buf[off..off + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(buf: &mut [u8], off: usize, value: u64) {
    buf[off..off + 8].copy_from_slice(&value.to_le_bytes());
}

fn put_u128(buf: &mut [u8], off: usize, value: u128) {
    buf[off..off + 16].copy_from_slice(&value.to_le_bytes());
}

fn utf16_bytes(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in s.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

fn file_name_payload(name: &str, namespace: u8, real_size: u64) -> Vec<u8> {
    let name_bytes = utf16_bytes(name);
    let mut value = vec![0u8; 0x42 + name_bytes.len()];
    // Parent: MFT index 5, sequence 7 in high 16 bits.
    put_u64(&mut value, 0x00, (7u64 << 48) | 5);
    put_u64(&mut value, 0x08, 11);
    put_u64(&mut value, 0x10, 22);
    put_u64(&mut value, 0x18, 33);
    put_u64(&mut value, 0x20, 44);
    put_u64(&mut value, 0x28, real_size + 4096);
    put_u64(&mut value, 0x30, real_size);
    put_u32(&mut value, 0x38, 0x20);
    put_u32(&mut value, 0x3c, 0);
    value[0x40] = (name_bytes.len() / 2) as u8;
    value[0x41] = namespace;
    value[0x42..0x42 + name_bytes.len()].copy_from_slice(&name_bytes);
    value
}

fn push_resident_attribute(
    buf: &mut [u8],
    pos: usize,
    ty: u32,
    instance: u16,
    value: &[u8],
) -> usize {
    let value_offset = 0x18usize;
    let len = align8(value_offset + value.len());
    assert!(pos + len <= buf.len());
    put_u32(buf, pos, ty);
    put_u32(buf, pos + 4, len as u32);
    buf[pos + 8] = 0;
    buf[pos + 9] = 0;
    put_u16(buf, pos + 0x0a, 0);
    put_u16(buf, pos + 0x0c, 0);
    put_u16(buf, pos + 0x0e, instance);
    put_u32(buf, pos + 0x10, value.len() as u32);
    put_u16(buf, pos + 0x14, value_offset as u16);
    buf[pos + 0x16] = 0;
    buf[pos + value_offset..pos + value_offset + value.len()].copy_from_slice(value);
    pos + len
}

fn push_nonresident_attribute(
    buf: &mut [u8],
    pos: usize,
    ty: u32,
    instance: u16,
    name: Option<&str>,
    runlist: &[u8],
    real_size: u64,
) -> usize {
    let name_bytes = name.map(utf16_bytes).unwrap_or_default();
    let name_offset = 0x40usize;
    let runs_offset = align8(name_offset + name_bytes.len());
    let len = align8(runs_offset + runlist.len());
    assert!(pos + len <= buf.len());
    put_u32(buf, pos, ty);
    put_u32(buf, pos + 4, len as u32);
    buf[pos + 8] = 1;
    buf[pos + 9] = (name_bytes.len() / 2) as u8;
    put_u16(buf, pos + 0x0a, name_offset as u16);
    put_u16(buf, pos + 0x0c, 0);
    put_u16(buf, pos + 0x0e, instance);
    put_u64(buf, pos + 0x10, 0);
    put_u64(buf, pos + 0x18, 0);
    put_u16(buf, pos + 0x20, runs_offset as u16);
    put_u16(buf, pos + 0x22, 0);
    put_u64(buf, pos + 0x28, 4096);
    put_u64(buf, pos + 0x30, real_size);
    put_u64(buf, pos + 0x38, real_size);
    if !name_bytes.is_empty() {
        buf[pos + name_offset..pos + name_offset + name_bytes.len()].copy_from_slice(&name_bytes);
    }
    buf[pos + runs_offset..pos + runs_offset + runlist.len()].copy_from_slice(runlist);
    pos + len
}

/// Construct a 1024-byte FILE record byte by byte, including valid USA fixup
/// metadata. The record contains resident standard-information, two file-name
/// forms, resident data, named non-resident data, and non-resident attribute
/// list reference.
fn valid_file_record() -> Vec<u8> {
    let mut buf = vec![0u8; 1024];
    let usa_offset = 0x30usize;
    let first_attr = 0x38usize;
    let sequence = 0x5aa5u16;

    buf[0..4].copy_from_slice(b"FILE");
    put_u16(&mut buf, 0x04, usa_offset as u16);
    put_u16(&mut buf, 0x06, 3);
    put_u64(&mut buf, 0x08, 0x1122);
    put_u16(&mut buf, 0x10, 7);
    put_u16(&mut buf, 0x12, 2);
    put_u16(&mut buf, 0x14, first_attr as u16);
    put_u16(&mut buf, 0x16, 1);
    put_u64(&mut buf, 0x20, 0);
    put_u16(&mut buf, 0x28, 9);
    put_u32(&mut buf, 0x2c, 42);

    let mut standard = vec![0u8; 0x48];
    put_u64(&mut standard, 0x00, 101);
    put_u64(&mut standard, 0x08, 202);
    put_u64(&mut standard, 0x10, 303);
    put_u64(&mut standard, 0x18, 404);
    put_u32(&mut standard, 0x20, 0x20);
    put_u64(&mut standard, 0x40, 0x777);

    let mut pos = first_attr;
    pos = push_resident_attribute(&mut buf, pos, 0x10, 1, &standard);
    pos = push_resident_attribute(&mut buf, pos, 0x30, 2, &file_name_payload("test.txt", 1, 5));
    pos = push_resident_attribute(&mut buf, pos, 0x30, 3, &file_name_payload("TEST.TXT", 2, 5));
    pos = push_resident_attribute(&mut buf, pos, 0x80, 4, &[1, 2, 3, 4, 5]);
    pos = push_nonresident_attribute(&mut buf, pos, 0x80, 5, Some("strm"), &[0x11, 1, 7, 0], 5);
    pos = push_nonresident_attribute(&mut buf, pos, 0x20, 6, None, &[0x11, 1, 9, 0], 4096);
    put_u32(&mut buf, pos, 0xffff_ffff);
    let used = pos + 4;

    put_u32(&mut buf, 0x18, used as u32);
    put_u32(&mut buf, 0x1c, 1024);

    // Save true sector-trailer bytes in the USA, then replace each trailer
    // with the sequence number as NTFS stores it on disk.
    let saved1 = [buf[510], buf[511]];
    let saved2 = [buf[1022], buf[1023]];
    put_u16(&mut buf, usa_offset, sequence);
    buf[usa_offset + 2] = saved1[0];
    buf[usa_offset + 3] = saved1[1];
    buf[usa_offset + 4] = saved2[0];
    buf[usa_offset + 5] = saved2[1];
    put_u16(&mut buf, 510, sequence);
    put_u16(&mut buf, 1022, sequence);
    buf
}

fn fixed_valid_record() -> Vec<u8> {
    FileRecord::parse(&valid_file_record(), true)
        .expect("valid fixture")
        .data()
        .to_vec()
}

fn exercise_file_record_bytes(bytes: &[u8]) {
    for apply in [true, false] {
        if let Ok(record) = FileRecord::parse(bytes, apply) {
            if let Ok(attrs) = attributes(&record) {
                for attr in attrs {
                    let _ = attr.standard_information();
                    let _ = attr.file_name();
                    let _ = attr.attribute_list();
                    let _ = attr.data_attribute();
                    let _ = attr.reparse_point();
                }
            }
            let _ = ntfs_parse::file_names(&record);
            let _ = ntfs_parse::data_attributes(&record);
            let _ = ntfs_parse::unnamed_data_size(&record);
        }
    }
}

#[test]
fn file_record_valid_fixture_decodes_exactly() {
    let raw = valid_file_record();
    let rec = FileRecord::parse(&raw, true).expect("valid fixture");
    assert!(!rec.torn);
    assert_eq!(rec.sequence_number, 7);
    assert_eq!(rec.hard_link_count, 2);
    assert!(rec.in_use());
    assert!(!rec.is_dir());
    assert!(rec.base_frn.is_none());
    assert_eq!(rec.record_number, Some(42));
    assert_eq!(
        rec.fixup_statuses,
        vec![SectorFixupStatus::Valid, SectorFixupStatus::Valid]
    );
    assert_eq!(rec.fixup_stride, 512);

    let mut batched = raw.clone();
    batched.extend_from_slice(&[0xaa; 1024]);
    assert_eq!(
        FileRecord::parse(&batched, true)
            .expect("batched first record")
            .data()
            .len(),
        1024
    );

    let attrs = attributes(&rec).expect("attributes");
    assert_eq!(attrs.len(), 6);

    let standard = attrs[0]
        .standard_information()
        .expect("standard decode")
        .expect("standard type");
    assert_eq!(standard.creation_time, 101);
    assert_eq!(standard.modification_time, 202);
    assert_eq!(standard.file_attributes, 0x20);
    assert_eq!(standard.usn, Some(0x777));

    let names = ntfs_parse::file_names(&rec).expect("file names");
    assert_eq!(names.len(), 2);
    assert_eq!(names[0].name, "test.txt");
    assert_eq!(names[0].namespace_raw, 1);
    assert!(!names[0].is_dos_8_3());
    assert_eq!(names[1].name, "TEST.TXT");
    assert!(names[1].is_dos_8_3());
    assert_eq!(names[0].parent.index(), 5);
    assert_eq!(names[0].parent.sequence(), 7);

    let data = ntfs_parse::data_attributes(&rec).expect("data attrs");
    assert_eq!(data.len(), 2);
    assert_eq!(ntfs_parse::unnamed_data_size(&rec).expect("size"), Some(5));
    let named = data
        .iter()
        .find(|d| d.name.as_deref() == Some("strm"))
        .expect("named stream");
    match &named.form {
        ntfs_parse::attribute_types::DataAttributeForm::NonResident {
            allocated_size,
            real_size,
            initialized_size,
            data_runs,
            ..
        } => {
            assert_eq!(*allocated_size, 4096);
            assert_eq!(*real_size, 5);
            assert_eq!(*initialized_size, 5);
            assert_eq!(data_runs::decode(data_runs).expect("runs")[0].lcn, Some(7));
        }
        other => panic!("expected non-resident stream, got {other:?}"),
    }

    let attr_list = attrs
        .iter()
        .find(|a| a.attribute_type == AttributeType::AttributeList)
        .expect("attribute list")
        .attribute_list()
        .expect("attribute list decode")
        .expect("attribute list type");
    match attr_list {
        AttributeListPayload::NonResident { data_runs } => {
            assert_eq!(data_runs::decode(data_runs).expect("runs")[0].lcn, Some(9));
        }
        AttributeListPayload::Resident(_) => panic!("expected non-resident attribute list"),
    }
}

#[test]
fn file_record_4096_uses_fixed_512_byte_fixup_stride() {
    let mut buf = vec![0u8; 4096];
    let usa_offset = 0x30usize;
    let sequence = 0x3333u16;
    buf[0..4].copy_from_slice(b"FILE");
    put_u16(&mut buf, 0x04, usa_offset as u16);
    put_u16(&mut buf, 0x06, 9); // eight protected 512-byte strides + sequence
    put_u16(&mut buf, 0x14, 0x48);
    put_u16(&mut buf, 0x16, 1);
    put_u32(&mut buf, 0x18, 0x4c);
    put_u32(&mut buf, 0x1c, 4096);
    put_u32(&mut buf, 0x48, 0xffff_ffff);
    put_u16(&mut buf, usa_offset, sequence);
    for sector in 0..8usize {
        put_u16(&mut buf, (sector + 1) * 512 - 2, sequence);
    }
    let rec = FileRecord::parse(&buf, true).expect("4096 record");
    assert_eq!(rec.data().len(), 4096);
    assert_eq!(rec.fixup_statuses.len(), 8);
    assert!(rec
        .fixup_statuses
        .iter()
        .all(|s| *s == SectorFixupStatus::Valid));
}

#[test]
fn file_record_base_reference_and_directory_flags_decode() {
    let mut fixed = fixed_valid_record();
    put_u64(&mut fixed, 0x20, (3u64 << 48) | 100);
    put_u16(&mut fixed, 0x16, 3);
    let rec = FileRecord::parse(&fixed, false).expect("header parse");
    assert!(rec.is_dir());
    assert!(rec.is_extension_record());
    let base = rec.base_frn.expect("base frn");
    assert_eq!(base.index(), 100);
    assert_eq!(base.sequence(), 3);
}

#[test]
fn file_record_baad_and_fixup_mismatch_are_explicit_torn_states() {
    let mut raw = valid_file_record();
    raw[0..4].copy_from_slice(b"BAAD");
    let rec = FileRecord::parse(&raw, true).expect("BAAD is recognized");
    assert!(rec.torn);
    assert_eq!(rec.magic, ntfs_parse::FileRecordMagic::Baad);

    let mut corrupted = valid_file_record();
    corrupted[511] ^= 0xff;
    let rec = FileRecord::parse(&corrupted, true).expect("mismatch is best-effort");
    assert!(rec.torn);
    assert!(matches!(
        rec.fixup_statuses[0],
        SectorFixupStatus::SequenceMismatch { .. }
    ));
    assert_eq!(rec.fixup_statuses[1], SectorFixupStatus::Valid);

    let unapplied = FileRecord::parse(&valid_file_record(), false).expect("no fixup mode");
    assert!(!unapplied.torn);
    assert_eq!(
        unapplied.fixup_statuses,
        vec![SectorFixupStatus::NotApplied, SectorFixupStatus::NotApplied]
    );
}

#[test]
fn file_record_truncated_at_every_boundary_never_panics() {
    let raw = valid_file_record();
    for len in 0..raw.len() {
        exercise_file_record_bytes(&raw[..len]);
    }
}

#[test]
fn malformed_attribute_lengths_are_terminal_errors_not_loops() {
    for attr_len in [0u32, 1, 7, 8, 0x10, 0x18, u32::MAX] {
        let mut fixed = fixed_valid_record();
        // Attribute type is at 0x38; total attribute length is at 0x3c.
        put_u32(&mut fixed, 0x3c, attr_len);
        let rec = FileRecord::parse(&fixed, false).expect("parse without fixups");
        assert!(
            attributes(&rec).is_err(),
            "length {attr_len} unexpectedly accepted"
        );
    }

    // Self-referential/overlapping resident value: offset points back into the
    // fixed header. This must be rejected deterministically.
    let mut fixed = fixed_valid_record();
    put_u16(&mut fixed, 0x38 + 0x14, 0x04);
    let rec = FileRecord::parse(&fixed, false).expect("parse without fixups");
    assert!(attributes(&rec).is_err());
}

#[test]
fn deterministic_file_record_mutation_harness_never_panics() {
    let raw = valid_file_record();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for _case in 0..3000 {
        let mut mutated = raw.clone();
        let mutation_count = 1 + usize::try_from(next() % 4).unwrap();
        for _ in 0..mutation_count {
            let index = usize::try_from(next() % mutated.len() as u64).unwrap();
            let bit = 1u8 << (next() % 8);
            mutated[index] ^= bit;
        }
        if next() % 5 == 0 {
            let new_len = usize::try_from(next() % (mutated.len() as u64 + 1)).unwrap();
            mutated.truncate(new_len);
        }
        exercise_file_record_bytes(&mutated);
    }
}

fn valid_boot_sector() -> Vec<u8> {
    let mut boot = vec![0u8; 512];
    boot[0..3].copy_from_slice(&[0xeb, 0x52, 0x90]);
    boot[3..11].copy_from_slice(b"NTFS    ");
    put_u16(&mut boot, 0x0b, 512);
    boot[0x0d] = 8;
    put_u64(&mut boot, 0x28, 1_000_000);
    put_u64(&mut boot, 0x30, 4);
    put_u64(&mut boot, 0x38, 8);
    boot[0x40] = (-10i8) as u8;
    boot[0x44] = 1;
    put_u64(&mut boot, 0x48, 0x1122_3344_5566_7788);
    put_u16(&mut boot, 0x1fe, 0xaa55);
    boot
}

#[test]
fn boot_sector_parses_signed_record_size_encodings() {
    let parsed = BootSector::parse(&valid_boot_sector()).expect("boot");
    assert_eq!(parsed.bytes_per_sector, 512);
    assert_eq!(parsed.sectors_per_cluster, 8);
    assert_eq!(parsed.cluster_size, 4096);
    assert_eq!(parsed.mft_lcn, 4);
    assert_eq!(parsed.mft_mirror_lcn, 8);
    assert_eq!(parsed.file_record_size, 1024);
    assert_eq!(parsed.index_record_size, 4096);
    assert_eq!(parsed.boot_signature, 0xaa55);

    let mut invalid = valid_boot_sector();
    invalid[3..11].copy_from_slice(b"MSDOS5.0");
    assert!(matches!(
        BootSector::parse(&invalid),
        Err(ParseError::InvalidOemId)
    ));

    let mut invalid = valid_boot_sector();
    put_u16(&mut invalid, 0x0b, 513);
    assert!(matches!(
        BootSector::parse(&invalid),
        Err(ParseError::InvalidBytesPerSector(513))
    ));

    let mut invalid = valid_boot_sector();
    invalid[0x0d] = 3;
    assert!(matches!(
        BootSector::parse(&invalid),
        Err(ParseError::InvalidSectorsPerCluster(3))
    ));
}

#[test]
fn deterministic_boot_mutation_and_truncation_harness_never_panics() {
    let seed = valid_boot_sector();
    let mut state = 0x243f_6a88_85a3_08d3u64;
    for _ in 0..2000 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let mut input = seed.clone();
        for _ in 0..=(state % 3) {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let index = (state as usize) % input.len();
            input[index] ^= (state >> 24) as u8;
        }
        if state.is_multiple_of(4) {
            input.truncate((state as usize) % (input.len() + 1));
        }
        let _ = BootSector::parse(&input);
    }
    for len in 0..seed.len() {
        let _ = BootSector::parse(&seed[..len]);
    }
}

#[test]
fn data_runs_decode_sparse_negative_and_boundaries() {
    let encoded = [
        0x11, 0x03, 0x05, // 3 clusters at LCN 5
        0x01, 0x02, // sparse, 2 clusters
        0x11, 0x01, 0xfd, // one cluster, delta -3 to LCN 2
        0x00,
    ];
    let runs = data_runs::decode(&encoded).expect("runs");
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].vcn, 0);
    assert_eq!(runs[0].length, 3);
    assert_eq!(runs[0].lcn, Some(5));
    assert!(runs[1].is_sparse());
    assert_eq!(runs[1].vcn, 3);
    assert_eq!(runs[2].delta, Some(-3));
    assert_eq!(runs[2].lcn, Some(2));

    assert!(data_runs::decode(&[0x1f, 0xaa]).is_err());
    assert!(data_runs::decode(&[]).is_err());
    assert!(
        data_runs::decode(&[0x01, 0x01]).is_err(),
        "missing terminator"
    );
    assert!(
        data_runs::decode(&[0x01, 0x00, 0x00]).is_err(),
        "zero length"
    );
    assert!(
        data_runs::decode(&[0x11, 0x01, 0xff, 0x00]).is_err(),
        "negative first LCN"
    );

    // Two non-sparse extents overlap physically: [10,14) and [9,13).
    assert!(data_runs::decode(&[0x11, 4, 10, 0x11, 4, 0xff, 0]).is_err());

    // VCN accumulation overflows when the second sparse run is added.
    let mut overflow = vec![0x08];
    overflow.extend_from_slice(&u64::MAX.to_le_bytes());
    overflow.extend_from_slice(&[0x01, 0x01, 0x00]);
    assert!(data_runs::decode(&overflow).is_err());
}

#[test]
fn deterministic_data_run_mutation_harness_never_panics() {
    let seed = [0x11, 3, 5, 1, 2, 0x11, 1, 0xfd, 0];
    let mut state = 0x1234_5678_9abc_def0u64;
    for _ in 0..3000 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let mut input = seed.to_vec();
        for _ in 0..=(state % 3) {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let index = (state as usize) % input.len();
            input[index] ^= (state >> 8) as u8;
        }
        if state.is_multiple_of(4) {
            input.truncate((state as usize) % (input.len() + 1));
        }
        let _ = data_runs::decode(&input);
    }
}

fn usn_v2_fixture() -> Vec<u8> {
    let name = utf16_bytes("abcd");
    // Kernel-produced USN record lengths include zero padding and are aligned.
    let record_len = align8(0x3c + name.len());
    let total = record_len;
    let mut buf = vec![0u8; total];
    put_u32(&mut buf, 0, record_len as u32);
    put_u16(&mut buf, 4, 2);
    put_u16(&mut buf, 6, 0);
    put_u64(&mut buf, 0x08, (2u64 << 48) | 99);
    put_u64(&mut buf, 0x10, (1u64 << 48) | 5);
    put_u64(&mut buf, 0x18, 0x1234_5678);
    put_u64(&mut buf, 0x20, 0x1122_3344_5566);
    put_u32(&mut buf, 0x28, 0x8000_0100);
    put_u32(&mut buf, 0x2c, 2);
    put_u32(&mut buf, 0x30, 77);
    put_u32(&mut buf, 0x34, 0x20);
    put_u16(&mut buf, 0x38, name.len() as u16);
    put_u16(&mut buf, 0x3a, 0x3c);
    buf[0x3c..0x3c + name.len()].copy_from_slice(&name);
    buf
}

fn usn_v3_fixture() -> Vec<u8> {
    let name = utf16_bytes("v3");
    let record_len = align8(0x4c + name.len());
    let total = record_len;
    let mut buf = vec![0u8; total];
    put_u32(&mut buf, 0, record_len as u32);
    put_u16(&mut buf, 4, 3);
    put_u16(&mut buf, 6, 0);
    put_u128(&mut buf, 0x08, 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00);
    put_u128(&mut buf, 0x18, 42);
    put_u64(&mut buf, 0x28, 0xbeef);
    put_u64(&mut buf, 0x30, 123456);
    put_u32(&mut buf, 0x38, 7);
    put_u32(&mut buf, 0x3c, 8);
    put_u32(&mut buf, 0x40, 9);
    put_u32(&mut buf, 0x44, 0x10);
    put_u16(&mut buf, 0x48, name.len() as u16);
    put_u16(&mut buf, 0x4a, 0x4c);
    buf[0x4c..0x4c + name.len()].copy_from_slice(&name);
    buf
}

fn usn_v4_fixture() -> Vec<u8> {
    let record_len = 0x40 + 16;
    let mut buf = vec![0u8; record_len];
    put_u32(&mut buf, 0, record_len as u32);
    put_u16(&mut buf, 4, 4);
    put_u16(&mut buf, 6, 0);
    put_u128(&mut buf, 0x08, 1000);
    put_u128(&mut buf, 0x18, 5);
    put_u64(&mut buf, 0x28, 44);
    put_u32(&mut buf, 0x30, 0x2000);
    put_u32(&mut buf, 0x34, 1);
    put_u32(&mut buf, 0x38, 0);
    put_u16(&mut buf, 0x3c, 1);
    put_u16(&mut buf, 0x3e, 16);
    put_u64(&mut buf, 0x40, 4096);
    put_u64(&mut buf, 0x48, 8192);
    buf
}

#[test]
fn usn_v2_v3_v4_and_unknown_versions_decode() {
    let v2 = usn_v2_fixture();
    let mut iter = usn::iterate_records(&v2);
    let record = iter.next().expect("one").expect("valid");
    match record {
        Record::V2(r) => {
            assert_eq!(r.file_reference_number, (2u64 << 48) | 99);
            assert_eq!(r.parent_file_reference_number, (1u64 << 48) | 5);
            assert_eq!(r.usn, 0x1234_5678);
            assert_eq!(r.file_name, "abcd");
            assert_eq!(r.file_attributes, 0x20);
        }
        other => panic!("expected V2, got {other:?}"),
    }
    assert!(iter.next().is_none());

    let v3 = usn_v3_fixture();
    let record = usn::iterate_records(&v3)
        .next()
        .expect("one")
        .expect("valid");
    match record {
        Record::V3(r) => {
            assert_eq!(r.file_reference_number.high_u64(), 0x1122_3344_5566_7788);
            assert_eq!(r.parent_file_reference_number.low_u64(), 42);
            assert_eq!(r.file_name, "v3");
            assert_eq!(r.timestamp, 123456);
        }
        other => panic!("expected V3, got {other:?}"),
    }

    let v4 = usn_v4_fixture();
    let record = usn::iterate_records(&v4)
        .next()
        .expect("one")
        .expect("valid");
    match record {
        Record::V4(r) => {
            assert_eq!(r.usn, 44);
            assert_eq!(r.extents.len(), 1);
            assert_eq!(r.extents[0].offset, 4096);
            assert_eq!(r.extents[0].length, 8192);
        }
        other => panic!("expected V4, got {other:?}"),
    }

    let mut unknown = vec![0u8; 8];
    put_u32(&mut unknown, 0, 8);
    put_u16(&mut unknown, 4, 9);
    let record = usn::iterate_records(&unknown)
        .next()
        .expect("one")
        .expect("valid");
    assert!(matches!(record, Record::Unsupported(_)));
}

#[test]
fn usn_padding_fsctl_prefix_and_truncation_behavior() {
    let record = usn_v2_fixture();

    let mut nonzero_padding = record.clone();
    let last = nonzero_padding.len() - 1;
    nonzero_padding[last] = 1;
    let mut iter = usn::iterate_records(&nonzero_padding);
    assert!(iter.next().expect("padding error").is_err());
    assert!(iter.next().is_none());

    let mut two_records = record.clone();
    two_records.extend_from_slice(&record);
    assert_eq!(usn::iterate_records(&two_records).count(), 2);

    let mut fsctl = Vec::new();
    fsctl.extend_from_slice(&0x7788i64.to_le_bytes());
    fsctl.extend_from_slice(&record);
    let mut parsed = usn::parse_read_output(&fsctl).expect("read output");
    assert_eq!(parsed.next_usn, 0x7788);
    assert!(parsed.records.next().expect("record").is_ok());
    assert!(usn::iterate(&fsctl)
        .next()
        .expect("heuristic record")
        .is_ok());

    for end in 0..record.len() {
        for item in usn::iterate_records(&record[..end]) {
            let _ = item;
        }
    }
}

#[test]
fn deterministic_usn_mutation_harness_never_panics() {
    let seed = usn_v2_fixture();
    let mut state = 0xfeed_face_cafe_beefu64;
    for _ in 0..3000 {
        state = state
            .wrapping_mul(2862933555777941757)
            .wrapping_add(3037000493);
        let mut input = seed.clone();
        for _ in 0..=(state % 4) {
            state = state
                .wrapping_mul(2862933555777941757)
                .wrapping_add(3037000493);
            let index = (state as usize) % input.len();
            input[index] ^= (state >> 16) as u8;
        }
        if state.is_multiple_of(3) {
            input.truncate((state as usize) % (input.len() + 1));
        }
        for item in usn::iterate_records(&input) {
            let _ = item;
        }
    }
}

#[test]
fn attribute_list_entries_decode_sequence_aware_references() {
    let mut entry = vec![0u8; 0x1a];
    put_u32(&mut entry, 0, 0x80);
    put_u16(&mut entry, 4, 0x1a);
    entry[6] = 0;
    entry[7] = 0;
    put_u64(&mut entry, 8, 3);
    put_u64(&mut entry, 0x10, (9u64 << 48) | 1234);
    put_u16(&mut entry, 0x18, 7);
    let entries = parse_attribute_list_entries(&entry).expect("entries");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].attribute_type, AttributeType::Data);
    assert_eq!(entries[0].base_file_reference.index(), 1234);
    assert_eq!(entries[0].base_file_reference.sequence(), 9);
    assert_eq!(entries[0].instance, 7);
}

fn reparse_value(tag: u32, substitute: &str, print: &str, symlink: bool) -> Vec<u8> {
    let subst = utf16_bytes(substitute);
    let prt = utf16_bytes(print);
    let header_len = if symlink { 12usize } else { 8usize };
    let mut data = vec![0u8; header_len + subst.len() + prt.len()];
    put_u16(&mut data, 0, 0);
    put_u16(&mut data, 2, subst.len() as u16);
    put_u16(&mut data, 4, subst.len() as u16);
    put_u16(&mut data, 6, prt.len() as u16);
    if symlink {
        put_u32(&mut data, 8, 1);
    }
    data[header_len..header_len + subst.len()].copy_from_slice(&subst);
    data[header_len + subst.len()..header_len + subst.len() + prt.len()].copy_from_slice(&prt);

    let mut value = Vec::new();
    value.extend_from_slice(&tag.to_le_bytes());
    value.extend_from_slice(&(data.len() as u16).to_le_bytes());
    value.extend_from_slice(&0u16.to_le_bytes());
    value.extend_from_slice(&data);
    value
}

#[test]
fn reparse_mountpoint_and_symlink_targets_decode() {
    let junction = reparse_value(
        IO_REPARSE_TAG_MOUNT_POINT,
        "\\??\\C:\\target",
        "C:\\target",
        false,
    );
    let parsed = parse_reparse_point(&junction).expect("junction");
    let target = parsed.target.expect("target");
    assert_eq!(target.substitute_name, "\\??\\C:\\target");
    assert_eq!(target.print_name, "C:\\target");
    assert_eq!(target.target(), "C:\\target");

    let symlink = reparse_value(
        IO_REPARSE_TAG_SYMLINK,
        "\\??\\D:\\linktarget",
        "D:\\linktarget",
        true,
    );
    let parsed = parse_reparse_point(&symlink).expect("symlink");
    let target = parsed.target.expect("target");
    assert_eq!(target.flags, Some(1));
    assert_eq!(target.target(), "D:\\linktarget");
}

#[test]
fn upcase_table_is_exact_utf16_code_unit_mapping() {
    let mut bytes = vec![0u8; UPCASE_BYTE_LEN];
    for index in 0..65_536usize {
        put_u16(&mut bytes, index * 2, index as u16);
    }
    put_u16(
        &mut bytes,
        usize::from(u16::from(b'a')) * 2,
        u16::from(b'A'),
    );
    let table = UpCaseTable::parse(&bytes).expect("upcase");
    assert_eq!(
        upcase(&table, "aAz"),
        vec![u16::from(b'A'), u16::from(b'A'), u16::from(b'z')]
    );
    assert!(UpCaseTable::parse(&bytes[..UPCASE_BYTE_LEN - 1]).is_err());
}

#[test]
fn time_helpers_round_trip() {
    assert_eq!(ntfs_parse::filetime_to_ntfs_time(123), 123);
    assert_eq!(ntfs_parse::ntfs_time_to_filetime(123), 123);
    let ntfs = (ntfs_parse::NTFS_UNIX_EPOCH_DIFFERENCE + 10_000_000) as i64;
    assert_eq!(ntfs_parse::ntfs_time_to_unix_parts(ntfs), Some((1, 0)));
    assert_eq!(
        ntfs_parse::unix_nanos_to_ntfs_time(1_000_000_000),
        Some(ntfs)
    );
}

#[test]
fn arbitrary_structured_input_entrypoint_is_callable() {
    let seed: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
    let mut unstructured = arbitrary::Unstructured::new(&seed);
    if let Ok(input) = fuzz::FuzzInput::arbitrary(&mut unstructured) {
        let _ = fuzz::parse_structured(&input);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    #[test]
    fn arbitrary_byte_slices_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let _ = fuzz::parse_all(&bytes);
    }
}

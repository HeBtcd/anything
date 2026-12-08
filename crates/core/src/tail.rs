use crate::index::{EventKind, Index, IndexEvent};
use anything_ntfs_parse::usn::Record;

pub const USN_REASON_FILE_CREATE: u32 = 0x0000_0100;
pub const USN_REASON_FILE_DELETE: u32 = 0x0000_0200;
pub const USN_REASON_RENAME_OLD_NAME: u32 = 0x0000_1000;
pub const USN_REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
pub const USN_REASON_HARD_LINK_CHANGE: u32 = 0x0001_0000;

pub fn classify(reason: u32) -> EventKind {
    if reason & USN_REASON_RENAME_OLD_NAME != 0 {
        EventKind::RenameOld
    } else if reason & USN_REASON_RENAME_NEW_NAME != 0 {
        EventKind::RenameNew
    } else if reason & USN_REASON_FILE_DELETE != 0 {
        EventKind::Delete
    } else if reason & USN_REASON_FILE_CREATE != 0 {
        EventKind::Create
    } else if reason & USN_REASON_HARD_LINK_CHANGE != 0 {
        EventKind::HardlinkChange
    } else {
        EventKind::Modify
    }
}

pub fn apply_record(index: &mut Index, rec: &Record) -> bool {
    let (frn, parent, usn, reason, name_units, attrs) = match rec {
        Record::V2(v) => (
            v.file_reference_number,
            v.parent_file_reference_number,
            v.usn,
            v.reason,
            v.file_name_units.clone(),
            v.file_attributes,
        ),
        Record::V3(v) => (
            v.file_reference_number.as_legacy_file_reference().raw,
            v.parent_file_reference_number
                .as_legacy_file_reference()
                .raw,
            v.usn,
            v.reason,
            v.file_name_units.clone(),
            v.file_attributes,
        ),
        Record::V4(v) => (
            v.file_reference_number.as_legacy_file_reference().raw,
            v.parent_file_reference_number
                .as_legacy_file_reference()
                .raw,
            v.usn,
            v.reason
                & !USN_REASON_RENAME_OLD_NAME
                & !USN_REASON_RENAME_NEW_NAME
                & !USN_REASON_FILE_CREATE,
            Vec::new(),
            0,
        ),
        Record::Unsupported(_) => return false,
    };
    if matches!(
        classify(reason),
        EventKind::Create | EventKind::RenameNew | EventKind::HardlinkChange
    ) && name_units.is_empty()
    {
        let ev = IndexEvent {
            usn,
            frn,
            parent_frn: parent,
            name: name_units,
            kind: EventKind::Modify,
            attrs,
        };
        return index.apply_event(&ev);
    }
    let ev = IndexEvent {
        usn,
        frn,
        parent_frn: parent,
        name: name_units.clone(),
        kind: classify(reason),
        attrs,
    };
    index.apply_event(&ev)
}

pub fn apply_batch(index: &mut Index, batch: &[u8]) -> (usize, usize, i64, Vec<u64>) {
    let mut applied = 0;
    let mut skipped = 0;
    let mut max_usn = 0i64;
    let mut hydrate = Vec::new();
    for rec in anything_ntfs_parse::usn::iterate_records(batch) {
        let Ok(rec) = rec else {
            skipped += 1;
            continue;
        };
        if let Some(usn) = rec.usn() {
            if usn > max_usn {
                max_usn = usn;
            }
        }
        if apply_record(index, &rec) {
            applied += 1;
            if let Some(id) = rec.file_id128() {
                hydrate.push(id.low_u64());
            }
        } else {
            skipped += 1;
        }
    }
    (applied, skipped, max_usn, hydrate)
}

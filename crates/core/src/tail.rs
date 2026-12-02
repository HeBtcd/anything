//! USN journal hot path: decode raw records into index events and apply.
//!
//! Reason-bit mapping is policy, and policy is where NTFS folklore goes to
//! die, so every mapping decision here names the bit explicitly and the
//! chaos soak test is the falsifier for the whole table. Key bits from
//! winioctl.h:
//!   0x00000100 FILE_CREATE
//!   0x00000200 FILE_DELETE
//!   0x00001000 RENAME_OLD_NAME
//!   0x00002000 RENAME_NEW_NAME
//!   0x00010000 HARD_LINK_CHANGE
//!   data/security/attr/index bits -> Modify

use crate::index::{EventKind, Index, IndexEvent};
use ntfs_parse::usn::Record;

pub const USN_REASON_FILE_CREATE: u32 = 0x0000_0100;
pub const USN_REASON_FILE_DELETE: u32 = 0x0000_0200;
pub const USN_REASON_RENAME_OLD_NAME: u32 = 0x0000_1000;
pub const USN_REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
pub const USN_REASON_HARD_LINK_CHANGE: u32 = 0x0001_0000;

/// One decoded journal fact with its reason bits still attached: the kind
/// mapping is fallible and lossy cases must be visible, not guessed away.
pub fn classify(reason: u32) -> EventKind {
    // precedence matters: a record can carry multiple bits. rename pairing
    // uses old/new in adjacent records; create/delete dominate modify noise.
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

/// Apply one parsed USN record to the index. Returns whether it mutated
/// anything (stale replay drops return false through apply_event).
/// `frn` in a V2 record already carries the sequence in its high bits.
pub fn apply_record(index: &mut Index, rec: &Record) -> bool {
    let (frn, parent, usn, reason, name_units) = match rec {
        Record::V2(v) => (
            v.file_reference_number,
            v.parent_file_reference_number,
            v.usn,
            v.reason,
            v.file_name_units.clone(),
        ),
        Record::V3(v) => (
            // legacy file reference = low 64 bits on ordinary NTFS volumes;
            // ReFS-style 128-bit spaces are a documented limitation here
            v.file_reference_number.as_legacy_file_reference().raw,
            v.parent_file_reference_number.as_legacy_file_reference().raw,
            v.usn,
            v.reason,
            v.file_name_units.clone(),
        ),
        // V4 records carry no filename (range tracking only): they can mark
        // a record dirty but never rename or create paths. Feeding an empty
        // name would corrupt state, so they map to Modify-only handling below.
        Record::V4(v) => (
            v.file_reference_number.as_legacy_file_reference().raw,
            v.parent_file_reference_number.as_legacy_file_reference().raw,
            v.usn,
            v.reason & !USN_REASON_RENAME_OLD_NAME & !USN_REASON_RENAME_NEW_NAME
                & !USN_REASON_FILE_CREATE,
            Vec::new(),
        ),
        Record::Unsupported(_) => return false,
    };
    if matches!(classify(reason), EventKind::Create | EventKind::RenameNew | EventKind::HardlinkChange)
        && name_units.is_empty()
    {
        // a nameless create/rename would fabricate an empty-named link;
        // degrade to a modify instead of corrupting the DAG
        let ev = IndexEvent {
            usn,
            frn,
            parent_frn: parent,
            name: name_units,
            kind: EventKind::Modify,
        };
        return index.apply_event(&ev);
    }
    let ev = IndexEvent {
        usn,
        frn,
        parent_frn: parent,
        name: name_units.clone(),
        kind: classify(reason),
    };
    index.apply_event(&ev)
}

/// Drain a batch of concatenated USN record bytes (as produced by
/// ntfs-io read/enum iterators). Returns (applied, skipped, max_usn_seen).
pub fn apply_batch(index: &mut Index, batch: &[u8]) -> (usize, usize, i64) {
    let mut applied = 0;
    let mut skipped = 0;
    let mut max_usn = 0i64;
    for rec in ntfs_parse::usn::iterate_records(batch) {
        // unparseable records are skipped and counted: a torn journal buffer
        // must never panic the hot path, and the skip count feeds health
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
        } else {
            skipped += 1;
        }
    }
    (applied, skipped, max_usn)
}

use anything_core::index::{EventKind, Index, IndexEvent, RecordData, FILE_ATTRIBUTE_DIRECTORY};

fn mkfrn(slot: u64, sequence: u16) -> u64 {
    slot | ((sequence as u64) << 48)
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn record(is_dir: bool, parent: u64, name: &str) -> RecordData {
    RecordData {
        is_dir,
        names: vec![(mkfrn(parent, 1), utf16(name), 1)],
        ..Default::default()
    }
}

fn event(usn: i64, slot: u64, parent: u64, name: &str, kind: EventKind, attrs: u32) -> IndexEvent {
    IndexEvent {
        usn,
        frn: mkfrn(slot, 1),
        parent_frn: mkfrn(parent, 1),
        name: utf16(name),
        kind,
        attrs,
    }
}

fn fixture() -> Index {
    let mut ix = Index::new(0);
    ix.upsert_record(mkfrn(5, 5), &record(true, 5, "."));
    ix.upsert_record(mkfrn(6, 1), &record(true, 5, "a"));
    ix.upsert_record(mkfrn(7, 1), &record(true, 6, "b"));
    ix.upsert_record(mkfrn(8, 1), &record(false, 7, "x.txt"));
    ix.upsert_record(mkfrn(9, 1), &record(true, 5, "c"));
    ix
}

#[test]
fn subtree_enumerates_descendants_only() {
    let ix = fixture();
    let mut got = ix.subtree_slots(6);
    got.sort_unstable();
    assert_eq!(got, vec![6, 7, 8]);
    let whole = ix.subtree_slots(5);
    assert_eq!(whole.len(), 5);
    assert_eq!(ix.subtree_slots(9), vec![9]);
}

#[test]
fn rename_new_moves_child_in_adjacency() {
    let mut ix = fixture();
    // move b from a (6) to c (9): rename-old then rename-new like the journal emits
    ix.apply_event(&event(10, 7, 6, "b", EventKind::RenameOld, FILE_ATTRIBUTE_DIRECTORY));
    ix.apply_event(&event(11, 7, 9, "b", EventKind::RenameNew, FILE_ATTRIBUTE_DIRECTORY));
    let mut under_a = ix.subtree_slots(6);
    under_a.sort_unstable();
    assert_eq!(under_a, vec![6]);
    let mut under_c = ix.subtree_slots(9);
    under_c.sort_unstable();
    assert_eq!(under_c, vec![7, 8, 9]);
}

#[test]
fn delete_removes_subtree_root_from_parent() {
    let mut ix = fixture();
    ix.apply_event(&event(10, 7, 6, "b", EventKind::Delete, FILE_ATTRIBUTE_DIRECTORY));
    let under_a = ix.subtree_slots(6);
    assert_eq!(under_a, vec![6]);
}

#[test]
fn hardlink_second_parent_also_enumerates() {
    let mut ix = fixture();
    // hardlink x.txt (slot 8) also into c (9) under the same name
    ix.apply_event(&event(10, 8, 9, "x.txt", EventKind::HardlinkChange, 0x20));
    let mut under_c = ix.subtree_slots(9);
    under_c.sort_unstable();
    assert_eq!(under_c, vec![8, 9]);
    // removing one link keeps the other visible
    ix.apply_event(&event(11, 8, 9, "x.txt", EventKind::RenameOld, 0x20));
    let mut under_a = ix.subtree_slots(6);
    under_a.sort_unstable();
    assert_eq!(under_a, vec![6, 7, 8]);
    assert_eq!(ix.subtree_slots(9), vec![9]);
}

#[test]
fn subtree_size_counts_match_enumeration() {
    let ix = fixture();
    for slot in [5usize, 6, 7, 8, 9] {
        assert_eq!(
            ix.subtree_size(slot),
            ix.subtree_slots(slot).len(),
            "slot {slot}"
        );
    }
}

#[test]
fn subtree_size_tracks_rename_and_delete() {
    let mut ix = fixture();
    // move b(7) with x.txt(8) from a(6) to c(9)
    ix.apply_event(&event(10, 7, 6, "b", EventKind::RenameOld, FILE_ATTRIBUTE_DIRECTORY));
    ix.apply_event(&event(11, 7, 9, "b", EventKind::RenameNew, FILE_ATTRIBUTE_DIRECTORY));
    assert_eq!(ix.subtree_size(6), ix.subtree_slots(6).len());
    assert_eq!(ix.subtree_size(9), ix.subtree_slots(9).len());
    assert_eq!(ix.subtree_size(5), ix.subtree_slots(5).len());
    // delete x.txt(8)
    ix.apply_event(&event(12, 8, 7, "x.txt", EventKind::Delete, 0));
    for slot in [5usize, 6, 7, 9] {
        assert_eq!(
            ix.subtree_size(slot),
            ix.subtree_slots(slot).len(),
            "slot {slot} after delete"
        );
    }
}

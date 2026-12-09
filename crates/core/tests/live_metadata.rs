use anything_core::index::{EventKind, Index, IndexEvent, NodeFlags, FILE_ATTRIBUTE_DIRECTORY};

fn mkfrn(slot: u64, sequence: u16) -> u64 {
    slot | ((sequence as u64) << 48)
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn node_of(ix: &Index, slot: u64) -> &anything_core::index::Node {
    let dense = ix.lookup_frn(mkfrn(slot, 1)).expect("slot indexed");
    &ix.nodes_slice()[dense]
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

#[test]
fn create_event_sets_is_dir_from_usn_attrs_and_marks_meta_stale() {
    let mut ix = Index::new(0);
    ix.apply_event(&event(1, 5, 5, ".", EventKind::Create, FILE_ATTRIBUTE_DIRECTORY));
    ix.apply_event(&event(2, 6, 5, "sub", EventKind::Create, FILE_ATTRIBUTE_DIRECTORY));
    ix.apply_event(&event(3, 7, 5, "f.txt", EventKind::Create, 0x20));
    assert!(node_of(&ix, 6).flags.contains(NodeFlags::IS_DIR));
    assert!(!node_of(&ix, 7).flags.contains(NodeFlags::IS_DIR));
    assert!(node_of(&ix, 7).flags.contains(NodeFlags::META_STALE));
}

#[test]
fn hydrate_metadata_fills_size_times_clears_stale_and_verifies_sequence() {
    let mut ix = Index::new(0);
    ix.apply_event(&event(1, 5, 5, ".", EventKind::Create, FILE_ATTRIBUTE_DIRECTORY));
    ix.apply_event(&event(2, 7, 5, "f.txt", EventKind::Create, 0x20));
    assert!(ix.hydrate_metadata(mkfrn(7, 1), 2048, 100, 200, 0x20));
    let node = node_of(&ix, 7);
    assert_eq!(node.size, 2048);
    assert_eq!(node.created, 100);
    assert_eq!(node.modified, 200);
    assert!(!node.flags.contains(NodeFlags::META_STALE));
    assert!(!node.flags.contains(NodeFlags::IS_DIR));
    // wrong sequence must not clobber a reused slot
    assert!(!ix.hydrate_metadata(mkfrn(7, 2), 1, 1, 1, 0));
    assert_eq!(node_of(&ix, 7).size, 2048);
}

#[test]
fn hydrate_directory_marks_is_dir() {
    let mut ix = Index::new(0);
    ix.apply_event(&event(1, 5, 5, ".", EventKind::Create, FILE_ATTRIBUTE_DIRECTORY));
    ix.apply_event(&event(2, 8, 5, "d", EventKind::Create, 0));
    // hydration is authoritative for the directory bit
    assert!(ix.hydrate_metadata(mkfrn(8, 1), 0, 0, 0, FILE_ATTRIBUTE_DIRECTORY));
    assert!(node_of(&ix, 8).flags.contains(NodeFlags::IS_DIR));
}

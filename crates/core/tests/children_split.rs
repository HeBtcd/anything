use anything_core::index::{EventKind, Index, IndexEvent, FILE_ATTRIBUTE_DIRECTORY};

fn mkfrn(slot: u64, sequence: u16) -> u64 {
    slot | ((sequence as u64) << 48)
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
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

fn children_of(ix: &Index, parent: u32) -> Vec<u32> {
    let mut v: Vec<u32> = ix.children_iter(parent).collect();
    v.sort_unstable();
    v
}

fn build(ix: &mut Index, n: usize) {
    ix.apply_event(&event(1, 5, 5, ".", EventKind::Create, FILE_ATTRIBUTE_DIRECTORY));
    ix.apply_event(&event(2, 6, 5, "d", EventKind::Create, FILE_ATTRIBUTE_DIRECTORY));
    for i in 0..n {
        let slot = 10 + i as u64;
        ix.apply_event(&event(
            3 + i as i64,
            slot,
            6,
            &format!("f{i}"),
            EventKind::Create,
            0x20,
        ));
    }
}

fn dense_of(ix: &Index, recno: u64) -> u32 {
    ix.lookup_frn(mkfrn(recno, 1)).expect("indexed") as u32
}

#[test]
fn add_up_to_four_iterates_exact_set() {
    let mut ix = Index::new(0);
    build(&mut ix, 4);
    let parent = dense_of(&ix, 6);
    let got = children_of(&ix, parent);
    let want: Vec<u32> = (0..4).map(|i| dense_of(&ix, 10 + i)).collect::<Vec<_>>().into_iter().collect();
    let mut want = want;
    want.sort_unstable();
    assert_eq!(got, want);
    assert_eq!(ix.children_len(parent), 4);
}

#[test]
fn duplicate_add_is_idempotent() {
    let mut ix = Index::new(0);
    build(&mut ix, 3);
    let parent = dense_of(&ix, 6);
    let before = children_of(&ix, parent);
    // duplicate create event for an existing child must not duplicate the edge
    ix.apply_event(&event(50, 10, 6, "f0", EventKind::Create, 0x20));
    let after = children_of(&ix, parent);
    assert_eq!(before.len(), after.len());
}

#[test]
fn remove_first_child_promotes_from_extra() {
    let mut ix = Index::new(0);
    build(&mut ix, 4);
    let parent = dense_of(&ix, 6);
    let first_dense = dense_of(&ix, 10);
    // remove first-added child; iteration must still yield the other three
    ix.apply_event(&event(60, 10, 6, "f0", EventKind::Delete, 0x20));
    let got = children_of(&ix, parent);
    assert_eq!(got.len(), 3);
    assert!(!got.contains(&first_dense));
    let rest: Vec<u32> = (1..4).map(|i| dense_of(&ix, 10 + i)).collect();
    for r in rest {
        assert!(got.contains(&r));
    }
}

#[test]
fn remove_from_extra_and_drain_to_empty() {
    let mut ix = Index::new(0);
    build(&mut ix, 4);
    let parent = dense_of(&ix, 6);
    // drain all four children
    for i in 0..4u64 {
        ix.apply_event(&event(
            60 + i as i64,
            10 + i,
            6,
            &format!("f{i}"),
            EventKind::Delete,
            0x20,
        ));
    }
    assert_eq!(ix.children_len(parent), 0);
    assert_eq!(ix.children_iter(parent).count(), 0);
}

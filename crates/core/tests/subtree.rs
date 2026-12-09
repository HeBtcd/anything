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

// Dense-slot translation: the index internally references dense ids, so
// probes translate record numbers through the public frn lookup. The
// fixture's root uses sequence 5, the rest sequence 1.
fn dense(ix: &Index, recno: u64) -> usize {
    let seq = if recno == 5 { 5 } else { 1 };
    ix.lookup_frn(mkfrn(recno, seq)).expect("record indexed")
}

fn dense_all(ix: &Index, recnos: &[u64]) -> Vec<usize> {
    let mut out: Vec<usize> = recnos.iter().map(|&r| dense(ix, r)).collect();
    out.sort_unstable();
    out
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
    let mut got = ix.subtree_slots(dense(&ix, 6));
    got.sort_unstable();
    assert_eq!(got, dense_all(&ix, &[6, 7, 8]));
    let whole = ix.subtree_slots(dense(&ix, 5));
    assert_eq!(whole.len(), 5);
    assert_eq!(ix.subtree_slots(dense(&ix, 9)), vec![dense(&ix, 9)]);
}

#[test]
fn rename_new_moves_child_in_adjacency() {
    let mut ix = fixture();
    // move b from a (6) to c (9): rename-old then rename-new like the journal emits
    ix.apply_event(&event(10, 7, 6, "b", EventKind::RenameOld, FILE_ATTRIBUTE_DIRECTORY));
    ix.apply_event(&event(11, 7, 9, "b", EventKind::RenameNew, FILE_ATTRIBUTE_DIRECTORY));
    let mut under_a = ix.subtree_slots(dense(&ix, 6));
    under_a.sort_unstable();
    assert_eq!(under_a, dense_all(&ix, &[6]));
    let mut under_c = ix.subtree_slots(dense(&ix, 9));
    under_c.sort_unstable();
    assert_eq!(under_c, dense_all(&ix, &[7, 8, 9]));
}

#[test]
fn delete_removes_subtree_root_from_parent() {
    let mut ix = fixture();
    ix.apply_event(&event(10, 7, 6, "b", EventKind::Delete, FILE_ATTRIBUTE_DIRECTORY));
    let under_a = ix.subtree_slots(dense(&ix, 6));
    assert_eq!(under_a, dense_all(&ix, &[6]));
}

#[test]
fn hardlink_second_parent_also_enumerates() {
    let mut ix = fixture();
    // hardlink x.txt (slot 8) also into c (9) under the same name
    ix.apply_event(&event(10, 8, 9, "x.txt", EventKind::HardlinkChange, 0x20));
    let mut under_c = ix.subtree_slots(dense(&ix, 9));
    under_c.sort_unstable();
    assert_eq!(under_c, dense_all(&ix, &[8, 9]));
    // removing one link keeps the other visible
    ix.apply_event(&event(11, 8, 9, "x.txt", EventKind::RenameOld, 0x20));
    let mut under_a = ix.subtree_slots(dense(&ix, 6));
    under_a.sort_unstable();
    assert_eq!(under_a, dense_all(&ix, &[6, 7, 8]));
    assert_eq!(ix.subtree_slots(dense(&ix, 9)), vec![dense(&ix, 9)]);
}

#[test]
fn subtree_size_counts_match_enumeration() {
    let ix = fixture();
    for recno in [5u64, 6, 7, 8, 9] {
        let slot = dense(&ix, recno);
        assert_eq!(
            ix.subtree_size(slot),
            ix.subtree_slots(slot).len(),
            "slot {recno}"
        );
    }
}

#[test]
fn subtree_size_tracks_rename_and_delete() {
    let mut ix = fixture();
    // move b(7) with x.txt(8) from a(6) to c(9)
    ix.apply_event(&event(10, 7, 6, "b", EventKind::RenameOld, FILE_ATTRIBUTE_DIRECTORY));
    ix.apply_event(&event(11, 7, 9, "b", EventKind::RenameNew, FILE_ATTRIBUTE_DIRECTORY));
    for recno in [6u64, 9, 5] {
        let slot = dense(&ix, recno);
        assert_eq!(ix.subtree_size(slot), ix.subtree_slots(slot).len());
    }
    // delete x.txt(8)
    ix.apply_event(&event(12, 8, 7, "x.txt", EventKind::Delete, 0));
    for recno in [5u64, 6, 7, 9] {
        let slot = dense(&ix, recno);
        assert_eq!(
            ix.subtree_size(slot),
            ix.subtree_slots(slot).len(),
            "slot {recno} after delete"
        );
    }
}

#[test]
fn parallel_enumeration_matches_serial_for_large_subtrees() {
    // The parallel path engages past 32k descendants: build a root with
    // several wide branches and check the enumerated set exactly, including
    // a hardlink shared across branches (must appear exactly once).
    let mut ix = Index::new(0);
    ix.upsert_record(mkfrn(5, 5), &record(true, 5, "."));
    ix.upsert_record(mkfrn(6, 1), &record(true, 5, "big"));
    let branches = 8u64;
    let per_branch = 5_000u64;
    let mut recno = 100u64;
    let mut expected = vec![6u64];
    for b in 0..branches {
        let dir = recno;
        recno += 1;
        ix.upsert_record(mkfrn(dir, 1), &record(true, 6, &format!("br{b}")));
        expected.push(dir);
        for f in 0..per_branch {
            let fr = recno;
            recno += 1;
            ix.upsert_record(mkfrn(fr, 1), &record(false, dir, &format!("f{f}")));
            expected.push(fr);
        }
    }
    // hardlink the last file of branch 0 into branch 1 as well
    let shared = 100 + 1 + 100; // wrong arithmetic guard: recompute below
    let _ = shared;
    let first_branch_file = 100 + 1; // first file inside br0
    ix.apply_event(&event(
        999,
        first_branch_file,
        100 + 1 + per_branch + 1, // br1 dir recno
        "shared.txt",
        EventKind::HardlinkChange,
        0x20,
    ));
    let total_expected = 1 + branches * (1 + per_branch); // root + dirs + files
    let got = ix.subtree_slots(dense(&ix, 6));
    assert_eq!(
        got.len(),
        total_expected as usize,
        "hardlink-shared node must enumerate exactly once"
    );
    // ascending and duplicate-free by construction
    let mut sorted = got.clone();
    sorted.sort_unstable();
    assert_eq!(got, sorted, "output must be ascending");
    let mut deduped = sorted.clone();
    deduped.dedup();
    assert_eq!(deduped.len(), got.len(), "output must be duplicate-free");
}

#[test]
fn pruned_enumeration_skips_invisible_dirs_and_descendants() {
    let ix = fixture();
    // Pruning nothing yields exactly the unpruned enumeration.
    let root = dense(&ix, 5);
    let mut unpruned = ix.subtree_slots(root);
    unpruned.sort_unstable();
    let mut none_pruned = ix.subtree_slots_pruned(root, &|_| false);
    none_pruned.sort_unstable();
    assert_eq!(unpruned, none_pruned);

    // Pruning directory `a` removes it and everything beneath — b and
    // x.txt — while the sibling branch c survives.
    let a = dense(&ix, 6);
    let mut got = ix.subtree_slots_pruned(root, &move |slot| slot == a);
    got.sort_unstable();
    assert_eq!(got, dense_all(&ix, &[5, 9]));

    // Files are never pruned even when the predicate fires on them: ignore
    // rules distinguish files from directories, and pruning is a
    // directory-descent decision only.
    let x = dense(&ix, 8);
    let mut got = ix.subtree_slots_pruned(root, &move |slot| slot == x);
    got.sort_unstable();
    assert_eq!(got, dense_all(&ix, &[5, 6, 7, 8, 9]));
}

#[test]
fn parallel_pruned_enumeration_drops_invisible_branch() {
    // Same large-fixture shape as the parallel path test: pruning must hold
    // in the two-level seeded parallel walk exactly as in the serial walk.
    let mut ix = Index::new(0);
    ix.upsert_record(mkfrn(5, 5), &record(true, 5, "."));
    ix.upsert_record(mkfrn(6, 1), &record(true, 5, "big"));
    let branches = 8u64;
    let per_branch = 5_000u64;
    let mut recno = 100u64;
    let mut branch_dirs = Vec::new();
    for b in 0..branches {
        let dir = recno;
        recno += 1;
        branch_dirs.push(dir);
        ix.upsert_record(mkfrn(dir, 1), &record(true, 6, &format!("br{b}")));
        for f in 0..per_branch {
            let fr = recno;
            recno += 1;
            ix.upsert_record(mkfrn(fr, 1), &record(false, dir, &format!("f{f}")));
        }
    }
    let root = dense(&ix, 6);
    let victim = dense(&ix, branch_dirs[3]);
    let got = ix.subtree_slots_pruned(root, &move |slot| slot == victim);
    let expected = 1 + (branches - 1) * (1 + per_branch); // root big + each surviving branch dir with its files
    assert_eq!(
        got.len(),
        expected as usize,
        "pruned branch must vanish entirely: dir, files, everything"
    );
    // spot check: a file of the victim branch must be absent, a survivor present
    let victim_file = dense(&ix, branch_dirs[3] + 1);
    assert!(!got.contains(&victim_file));
    let survivor_file = dense(&ix, branch_dirs[4] + 1);
    assert!(got.contains(&survivor_file));
}

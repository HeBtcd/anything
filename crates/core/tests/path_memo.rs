use anything_core::index::{Index, FILE_ATTRIBUTE_DIRECTORY};

fn mkfrn(slot: u64, sequence: u16) -> u64 {
    slot | ((sequence as u64) << 48)
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn record(is_dir: bool, parent: u64, name: &str) -> anything_core::index::RecordData {
    anything_core::index::RecordData {
        is_dir,
        names: vec![(mkfrn(parent, 1), utf16(name), 1)],
        ..Default::default()
    }
}

/// Memoized path construction must be byte-identical to `path_of` for every
/// slot and every link, otherwise hit output silently diverges.
#[test]
fn memoized_paths_match_path_of_exactly() {
    let mut ix = Index::new(0);
    ix.upsert_record(mkfrn(5, 5), &record(true, 5, "."));
    ix.upsert_record(mkfrn(6, 1), &record(true, 5, "a"));
    ix.upsert_record(mkfrn(7, 1), &record(true, 6, "b"));
    ix.upsert_record(mkfrn(8, 1), &record(false, 7, "x.txt"));
    ix.upsert_record(mkfrn(9, 1), &record(true, 5, "c"));
    ix.upsert_record(mkfrn(10, 1), &record(false, 9, "y.txt"));
    ix.upsert_record(mkfrn(11, 1), &record(false, 5, "root.txt"));

    let mut cache = std::collections::HashMap::new();
    for slot in [5usize, 6, 7, 8, 9, 10, 11] {
        for link_idx in 0..2 {
            let direct = ix.path_of(slot, link_idx);
            let memo = ix.path_of_memo(slot, link_idx, &mut cache);
            assert_eq!(direct, memo, "slot {slot} link {link_idx}");
        }
    }
    // Shared directory prefixes must actually be shared: re-querying after
    // the cache is warm yields the same strings.
    let warm = ix.path_of_memo(8, 0, &mut cache);
    assert_eq!(warm, ix.path_of(8, 0));

    let _ = FILE_ATTRIBUTE_DIRECTORY;
}

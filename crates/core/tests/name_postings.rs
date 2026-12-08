use anything_core::index::{EventKind, Index, IndexEvent, RecordData};
use anything_core::query::Query;

fn mkfrn(slot: u64, sequence: u16) -> u64 {
    slot | ((sequence as u64) << 48)
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn ascii_upcase(units: &[u16]) -> Vec<u16> {
    units
        .iter()
        .map(|u| {
            if *u >= 'a' as u16 && *u <= 'z' as u16 {
                *u - 32
            } else {
                *u
            }
        })
        .collect()
}

fn record(is_dir: bool, names: Vec<(u64, Vec<u16>, u8)>) -> RecordData {
    RecordData {
        is_dir,
        names,
        ..Default::default()
    }
}

fn count_both(ix: &Index, needle: &str) -> (usize, usize) {
    let q = Query {
        name_substring: Some(ascii_upcase(&utf16(needle))),
        files: true,
        dirs: true,
        ..Default::default()
    };
    let (_, slow) = ix.find(&q, &ascii_upcase, 16);
    let (_, fast) = ix.find_fast(&q, &ascii_upcase, true, 16);
    (slow, fast)
}

fn event(usn: i64, slot: u64, parent: u64, name: &str, kind: EventKind) -> IndexEvent {
    IndexEvent {
        usn,
        frn: mkfrn(slot, 1),
        parent_frn: mkfrn(parent, 1),
        name: utf16(name),
        kind,
        attrs: 0,
    }
}

#[test]
fn name_postings_track_shared_names_renames_and_deletes() {
    let mut ix = Index::new(0);
    ix.upsert_record(
        mkfrn(5, 5),
        &record(true, vec![(mkfrn(5, 5), utf16("."), 1)]),
    );
    ix.upsert_record(
        mkfrn(6, 1),
        &record(true, vec![(mkfrn(5, 5), utf16("dir_a"), 1)]),
    );
    ix.upsert_record(
        mkfrn(7, 1),
        &record(true, vec![(mkfrn(5, 5), utf16("dir_b"), 1)]),
    );
    ix.upsert_record(
        mkfrn(8, 1),
        &record(
            false,
            vec![
                (mkfrn(6, 1), utf16("shared.txt"), 1),
                (mkfrn(7, 1), utf16("shared.txt"), 1),
            ],
        ),
    );

    assert_eq!(count_both(&ix, "shared"), (2, 2));
    assert!(ix.apply_event(&event(1, 8, 6, "shared.txt", EventKind::RenameOld)));
    assert_eq!(count_both(&ix, "shared"), (1, 1));
    assert!(ix.apply_event(&event(2, 8, 7, "shared.txt", EventKind::RenameOld)));
    assert_eq!(count_both(&ix, "shared"), (0, 0));
    assert!(ix.apply_event(&event(3, 8, 6, "moved.txt", EventKind::RenameNew)));
    assert_eq!(count_both(&ix, "moved"), (1, 1));
    assert!(ix.apply_event(&event(4, 8, 6, "moved.txt", EventKind::Delete)));
    assert_eq!(count_both(&ix, "moved"), (0, 0));
}

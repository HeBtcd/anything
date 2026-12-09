use anything_core::find::{FindPredicates, Fnmatch};
use anything_core::index::{Index, RecordData};
use anything_core::query::{match_search_root, Query, SearchRoot};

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

fn record(is_dir: bool, parent: u64, name: &str) -> RecordData {
    RecordData {
        is_dir,
        names: vec![(mkfrn(parent, 1), utf16(name), 1)],
        ..Default::default()
    }
}

fn fixture() -> Index {
    let mut ix = Index::new(0);
    ix.upsert_record(mkfrn(5, 5), &record(true, 5, "."));
    ix.upsert_record(mkfrn(6, 1), &record(true, 5, "repo"));
    ix.upsert_record(mkfrn(7, 1), &record(true, 6, "src"));
    ix.upsert_record(mkfrn(8, 1), &record(false, 7, "main.rs"));
    ix.upsert_record(mkfrn(9, 1), &record(true, 7, "nested"));
    ix.upsert_record(mkfrn(10, 1), &record(false, 9, "x.rs"));
    ix.upsert_record(mkfrn(11, 1), &record(true, 6, "other"));
    ix.upsert_record(mkfrn(12, 1), &record(false, 11, "main.rs"));
    ix.upsert_record(mkfrn(13, 1), &record(true, 5, "repo2"));
    ix.upsert_record(mkfrn(14, 1), &record(false, 13, "wrong.rs"));
    ix
}

fn root(canonical: &str, display: &str) -> SearchRoot {
    SearchRoot {
        canonical: canonical.to_string(),
        display: display.to_string(),
        is_dir: true,
    }
}

fn query(roots: Vec<SearchRoot>) -> Query {
    Query {
        roots,
        files: true,
        dirs: true,
        ..Default::default()
    }
}

fn run(ix: &Index, q: &Query, predicates: &FindPredicates) -> (Vec<String>, usize) {
    let empty: Vec<String> = Vec::new();
    let (hits, total) = ix
        .find_with_predicates(&empty, &empty, predicates, q, &ascii_upcase, true, 100)
        .expect("valid rooted query");
    (hits.into_iter().map(|h| h.path).collect(), total)
}

#[test]
fn root_alone_is_a_valid_universal_find_query() {
    let ix = fixture();
    let (paths, total) = run(
        &ix,
        &query(vec![root(r"\repo", ".")]),
        &FindPredicates::default(),
    );
    assert_eq!(total, 7);
    assert!(paths.contains(&r"\repo".to_string()));
    assert!(paths.contains(&r"\repo\src\nested\x.rs".to_string()));
    assert!(!paths.contains(&r"\repo2\wrong.rs".to_string()));
}

#[test]
fn maxdepth_is_relative_to_the_starting_root() {
    let ix = fixture();
    let predicates = FindPredicates {
        maxdepth: Some(1),
        ..Default::default()
    };
    let (paths, total) = run(&ix, &query(vec![root(r"\repo", ".")]), &predicates);
    assert_eq!(total, 3);
    assert!(paths.contains(&r"\repo".to_string()));
    assert!(paths.contains(&r"\repo\src".to_string()));
    assert!(paths.contains(&r"\repo\other".to_string()));
    assert!(!paths.contains(&r"\repo\src\main.rs".to_string()));
}

#[test]
fn path_predicates_use_the_gnu_find_presented_path() {
    let ix = fixture();
    let predicates = FindPredicates {
        paths: vec![Fnmatch::new("./src/main.rs", false)],
        ..Default::default()
    };
    let (_, total) = run(&ix, &query(vec![root(r"\repo", ".")]), &predicates);
    assert_eq!(total, 1);

    let predicates = FindPredicates {
        paths: vec![Fnmatch::new("src/main.rs", false)],
        ..Default::default()
    };
    let (_, total) = run(&ix, &query(vec![root(r"\repo\src", "src")]), &predicates);
    assert_eq!(total, 1);
}

#[test]
fn root_boundary_is_a_path_component_boundary() {
    let ix = fixture();
    let predicates = FindPredicates {
        names: vec![Fnmatch::new("*.rs", false)],
        ..Default::default()
    };
    let (paths, total) = run(&ix, &query(vec![root(r"\repo", ".")]), &predicates);
    assert_eq!(total, 3);
    assert!(!paths.contains(&r"\repo2\wrong.rs".to_string()));
}

#[test]
fn presented_path_matches_gnu_find_spelling() {
    let root = root(r"\repo", ".");
    let hit = match_search_root(r"\repo\src\main.rs", &root).expect("hit under root");
    assert_eq!(hit.depth, 2);
    assert_eq!(hit.presented, "./src/main.rs");
    let hit = match_search_root(r"\repo", &root).expect("root itself");
    assert_eq!(hit.depth, 0);
    assert_eq!(hit.presented, ".");
}

#[test]
fn hardlink_straddling_scope_emits_only_in_scope_link() {
    // A hardlinked file with one parent inside the query scope and one
    // outside must yield exactly the in-scope path. The scan input
    // enumeration reaches the node through either parent, so the per-link
    // root check is the only thing keeping the out-of-scope link from
    // being emitted — regression coverage for the single-link skip.
    let mut ix = Index::new(0);
    ix.upsert_record(mkfrn(5, 5), &record(true, 5, "."));
    ix.upsert_record(mkfrn(6, 1), &record(true, 5, "inside"));
    ix.upsert_record(mkfrn(7, 1), &record(true, 5, "outside"));
    let rec = RecordData {
        is_dir: false,
        names: vec![
            (mkfrn(6, 1), utf16("x.txt"), 1),
            (mkfrn(7, 1), utf16("x.txt"), 1),
        ],
        ..Default::default()
    };
    ix.upsert_record(mkfrn(8, 1), &rec);

    let (paths, total) = run(
        &ix,
        &query(vec![root(r"\inside", ".")]),
        &FindPredicates::default(),
    );
    assert!(paths.iter().any(|p| p.ends_with("x.txt")), "{paths:?}");
    assert!(
        !paths.iter().any(|p| p.contains("outside")),
        "out-of-scope link leaked: {paths:?}"
    );
    let in_scope_hits = paths.iter().filter(|p| p.ends_with("x.txt")).count();
    assert_eq!(in_scope_hits, 1, "{paths:?} total={total}");

    // mirror image: scoping to the other parent must yield its own link
    let (paths, _) = run(
        &ix,
        &query(vec![root(r"\outside", ".")]),
        &FindPredicates::default(),
    );
    assert!(paths.iter().any(|p| p.contains("outside")), "{paths:?}");
    assert!(
        !paths.iter().any(|p| p.contains("inside")),
        "out-of-scope link leaked: {paths:?}"
    );
}

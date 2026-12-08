use anything_core::find::{
    parse_find_type, parse_mtime_spec, parse_size_spec, FindPredicates, Fnmatch,
};
use anything_core::index::{Index, RecordData};
use anything_core::query::Query;
use anything_ntfs_parse::unix_nanos_to_ntfs_time;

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
    ix.upsert_record(mkfrn(6, 1), &record(true, 5, "Dev"));
    ix.upsert_record(mkfrn(7, 1), &record(true, 6, "src"));
    ix.upsert_record(mkfrn(8, 1), &record(false, 7, "main.rs"));
    ix.upsert_record(mkfrn(9, 1), &record(false, 7, "a{b,c}"));
    ix.upsert_record(mkfrn(10, 1), &record(false, 7, ".hidden"));
    ix.upsert_record(mkfrn(11, 1), &record(false, 5, "Root.RS"));
    ix
}

fn query() -> Query {
    Query {
        files: true,
        dirs: true,
        ..Default::default()
    }
}

fn run(ix: &Index, predicates: &FindPredicates) -> (Vec<String>, usize) {
    run_globs(ix, &[], &[], predicates)
}

fn run_globs(
    ix: &Index,
    globs: &[&str],
    iglobs: &[&str],
    predicates: &FindPredicates,
) -> (Vec<String>, usize) {
    let globs: Vec<String> = globs.iter().map(|s| s.to_string()).collect();
    let iglobs: Vec<String> = iglobs.iter().map(|s| s.to_string()).collect();
    let (hits, total) = ix
        .find_with_predicates(
            &globs,
            &iglobs,
            predicates,
            &query(),
            &ascii_upcase,
            true,
            100,
        )
        .expect("valid find query");
    (hits.into_iter().map(|h| h.path).collect(), total)
}

fn name(pattern: &str, insensitive: bool) -> FindPredicates {
    FindPredicates {
        names: vec![Fnmatch::new(pattern, insensitive)],
        ..Default::default()
    }
}

fn path(pattern: &str, insensitive: bool) -> FindPredicates {
    FindPredicates {
        paths: vec![Fnmatch::new(pattern, insensitive)],
        ..Default::default()
    }
}

#[test]
fn name_uses_gnu_fnmatch_not_gitignore_globs() {
    let ix = fixture();
    let (paths, total) = run(&ix, &name("a{b,c}", false));
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src\a{b,c}"]);

    let (_, total) = run(&ix, &name("*", false));
    assert_eq!(total, ix.node_count());
}

#[test]
fn path_fnmatch_star_question_and_classes_cross_slash() {
    let ix = fixture();
    let (paths, total) = run(&ix, &path("Dev*src?main.rs", false));
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src\main.rs"]);

    let (_, total) = run(&ix, &path("Dev[/]src[/]main.rs", false));
    assert_eq!(total, 1);

    let (_, total) = run(&ix, &path("Dev/src/**", false));
    assert_eq!(total, 3);
}

#[test]
fn iname_and_ipath_are_case_insensitive() {
    let ix = fixture();
    let (_, total) = run(&ix, &name("root.rs", true));
    assert_eq!(total, 1);
    let (_, total) = run(&ix, &path("DEV/SRC/MAIN.RS", true));
    assert_eq!(total, 1);
    let (_, total) = run(&ix, &path("DEV/SRC/MAIN.RS", false));
    assert_eq!(total, 0);
}

#[test]
fn type_size_mtime_and_maxdepth_are_conjoined() {
    let mut ix = fixture();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i64;
    let now = unix_nanos_to_ntfs_time(nanos).unwrap();
    let day = 24 * 60 * 60 * 10_000_000i64;
    let mut fresh = record(false, 7, "fresh.bin");
    fresh.size = 513;
    fresh.modified = now - day / 2;
    ix.upsert_record(mkfrn(12, 1), &fresh);
    let mut old = record(false, 7, "old.bin");
    old.size = 1024;
    old.modified = now - day * 2 - day / 2;
    ix.upsert_record(mkfrn(13, 1), &old);

    let predicates = FindPredicates {
        names: vec![Fnmatch::new("*.bin", false)],
        file_type: Some(parse_find_type("f").unwrap()),
        size: Some(parse_size_spec("2").unwrap()),
        mtime: Some(parse_mtime_spec("0").unwrap()),
        ..Default::default()
    };
    let (paths, total) = run(&ix, &predicates);
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src\fresh.bin"]);

    let predicates = FindPredicates {
        names: vec![Fnmatch::new("*.bin", false)],
        mtime: Some(parse_mtime_spec("+1").unwrap()),
        ..Default::default()
    };
    let (paths, total) = run(&ix, &predicates);
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src\old.bin"]);

    let predicates = FindPredicates {
        maxdepth: Some(0),
        ..Default::default()
    };
    let (paths, total) = run(&ix, &predicates);
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\."]);

    let predicates = FindPredicates {
        maxdepth: Some(1),
        ..Default::default()
    };
    let (paths, total) = run(&ix, &predicates);
    assert!(paths.contains(&r"\Dev".to_string()));
    assert!(paths.contains(&r"\Root.RS".to_string()));
    assert!(!paths.contains(&r"\Dev\src".to_string()));
    assert_eq!(total, 3);
}

#[test]
fn find_predicates_compose_with_ripgrep_globs() {
    let ix = fixture();
    let (paths, total) = run_globs(&ix, &[], &["*.rs"], &name("main.rs", false));
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src\main.rs"]);

    let predicates = FindPredicates {
        file_type: Some(parse_find_type("d").unwrap()),
        ..Default::default()
    };
    let (paths, total) = run_globs(&ix, &[], &["**"], &predicates);
    assert!(paths.contains(&r"\Dev\src".to_string()));
    assert!(!paths.contains(&r"\Dev\src\main.rs".to_string()));
    assert_eq!(total, 3);
}

#[test]
fn repeated_name_and_path_patterns_are_anded() {
    let ix = fixture();
    let predicates = FindPredicates {
        names: vec![Fnmatch::new("*.rs", false), Fnmatch::new("main*", false)],
        paths: vec![Fnmatch::new("Dev/src/*", false)],
        ..Default::default()
    };
    let (paths, total) = run(&ix, &predicates);
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src\main.rs"]);
}

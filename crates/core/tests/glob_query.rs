use anything_core::index::{Index, RecordData};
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
    ix.upsert_record(mkfrn(9, 1), &record(false, 7, "Cargo.toml"));
    ix.upsert_record(mkfrn(10, 1), &record(false, 5, "Root.rs"));
    ix.upsert_record(mkfrn(11, 1), &record(true, 5, "other"));
    ix.upsert_record(mkfrn(12, 1), &record(false, 11, "main.rs"));
    ix.upsert_record(mkfrn(13, 1), &record(false, 7, "fooabar.txt"));
    ix.upsert_record(mkfrn(14, 1), &record(false, 7, "!note.txt"));
    ix.upsert_record(mkfrn(15, 1), &record(false, 7, "note.txt"));
    ix.upsert_record(mkfrn(16, 1), &record(false, 7, "#hash.txt"));
    ix
}

fn query() -> Query {
    Query {
        files: true,
        dirs: true,
        ..Default::default()
    }
}

fn find(ix: &Index, pattern: &str) -> (Vec<String>, usize) {
    find_multi(ix, &[pattern], true)
}

fn find_multi(ix: &Index, patterns: &[&str], case_insensitive: bool) -> (Vec<String>, usize) {
    let patterns: Vec<String> = patterns.iter().map(|p| p.to_string()).collect();
    let (hits, total) = ix
        .find_globs(
            &patterns,
            &query(),
            &ascii_upcase,
            true,
            case_insensitive,
            100,
        )
        .expect("valid globs");
    (hits.into_iter().map(|h| h.path).collect(), total)
}

#[test]
fn basename_globs_match_at_any_depth_case_insensitively() {
    let ix = fixture();
    let (paths, total) = find(&ix, "cargo.toml");
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src\Cargo.toml"]);

    let (_, total) = find(&ix, "*.RS");
    assert_eq!(total, 3);

    let (_, total) = find(&ix, "**/*.rs");
    assert_eq!(total, 3);

    let (_, total) = find(&ix, "*main*");
    assert_eq!(total, 2);
}

#[test]
fn case_sensitive_patterns_use_rg_glob_behavior() {
    let ix = fixture();
    let (_, total) = find_multi(&ix, &["*.RS"], false);
    assert_eq!(total, 0);
    let (_, total) = find_multi(&ix, &["Root.rs"], false);
    assert_eq!(total, 1);
    let (_, total) = find_multi(&ix, &["root.rs"], false);
    assert_eq!(total, 0);
}

#[test]
fn path_globs_use_volume_relative_slash_paths() {
    let ix = fixture();
    let (paths, total) = find(&ix, "**/src/*.rs");
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src\main.rs"]);

    let (_, total) = find(&ix, r"dev\src\cargo.toml");
    assert_eq!(total, 0);

    let (paths, total) = find(&ix, "Dev/src/**");
    assert_eq!(total, 6);
    assert!(!paths.contains(&r"\Dev\src".to_string()));

    let (_, total) = find(&ix, "/main.rs");
    assert_eq!(total, 0);

    let (_, total) = find(&ix, "/Root.rs");
    assert_eq!(total, 1);
}

#[test]
fn trailing_slash_matches_directories_only() {
    let ix = fixture();
    let (paths, total) = find(&ix, "src/");
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src"]);

    let (_, total) = find(&ix, "Dev/src/");
    assert_eq!(total, 1);

    let (_, total) = find(&ix, "*.rs/");
    assert_eq!(total, 0);
}

#[test]
fn literal_prefilter_survives_alternates_classes_and_limits() {
    let ix = fixture();
    let (paths, total) = find(&ix, "**/foo{a,b}bar.txt");
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src\fooabar.txt"]);
    let (_, total) = find(&ix, "**/foo[ab]bar.txt");
    assert_eq!(total, 1);

    let (hits, total) = ix
        .find_glob("*.rs", &query(), &ascii_upcase, true, 1)
        .expect("*.rs");
    assert_eq!(total, 3);
    assert_eq!(hits.len(), 1);
}

#[test]
fn glob_composes_with_extension_and_path_prefix_constraints() {
    let ix = fixture();
    let ext_txt = Query {
        exts: Some(vec![ascii_upcase(&utf16("txt"))]),
        files: true,
        dirs: true,
        ..Default::default()
    };
    let (_, total) = ix
        .find_glob("*.rs", &ext_txt, &ascii_upcase, true, 100)
        .expect("*.rs");
    assert_eq!(total, 0);

    let under_src = Query {
        path_prefix: Some(ascii_upcase(&utf16(r"\Dev\src"))),
        files: true,
        dirs: true,
        ..Default::default()
    };
    let (hits, total) = ix
        .find_glob("*.rs", &under_src, &ascii_upcase, true, 100)
        .expect("*.rs");
    assert_eq!(total, 1);
    assert_eq!(hits[0].path, r"\Dev\src\main.rs");
}

#[test]
fn negative_globs_and_later_overrides_follow_ripgrep() {
    let ix = fixture();
    let (_, total) = find_multi(&ix, &["*.txt", "!fooabar.txt"], true);
    assert_eq!(total, 3);
    let (_, total) = find_multi(&ix, &["!fooabar.txt", "*.txt"], true);
    assert_eq!(total, 4);
    let (_, total) = find_multi(&ix, &["!fooabar.txt"], true);
    assert_eq!(total, ix.node_count() - 1);
}

#[test]
fn ignored_parent_directories_exclude_descendants() {
    let mut ix = fixture();
    ix.upsert_record(mkfrn(17, 1), &record(true, 7, "target"));
    ix.upsert_record(mkfrn(18, 1), &record(false, 17, "inside.rs"));
    let (paths, total) = find_multi(&ix, &["*.rs", "!target"], true);
    assert_eq!(total, 3);
    assert!(!paths.contains(&r"\Dev\src\target\inside.rs".to_string()));
}

#[test]
fn escaped_bang_hash_and_trailing_spaces_follow_gitignore_lines() {
    let ix = fixture();
    let (paths, total) = find(&ix, r"\!note.txt");
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src\!note.txt"]);

    let (paths, total) = find(&ix, r"\#hash.txt");
    assert_eq!(total, 1);
    assert_eq!(paths, [r"\Dev\src\#hash.txt"]);

    let (_, total) = find(&ix, "#hash.txt");
    assert_eq!(total, ix.node_count());

    let (_, total) = find(&ix, "Cargo.toml   ");
    assert_eq!(total, 1);
}

#[test]
fn empty_and_comment_patterns_are_noops() {
    let ix = fixture();
    let (_, total) = find(&ix, "");
    assert_eq!(total, ix.node_count());
    let (_, total) = find(&ix, "#comment");
    assert_eq!(total, ix.node_count());
}

#[test]
fn invalid_globs_are_rejected() {
    let ix = fixture();
    assert!(ix
        .find_glob("[", &query(), &ascii_upcase, true, 100)
        .is_err());
    assert!(ix
        .find_glob("{", &query(), &ascii_upcase, true, 100)
        .is_err());
    assert!(ix
        .find_glob(r"\", &query(), &ascii_upcase, true, 100)
        .is_err());
    assert!(ix
        .find_globs(&[], &query(), &ascii_upcase, true, true, 100)
        .is_err());
}

fn unicode_upcase(units: &[u16]) -> Vec<u16> {
    units
        .iter()
        .map(|u| {
            if *u >= 'a' as u16 && *u <= 'z' as u16 {
                *u - 32
            } else if *u == 'é' as u16 {
                'É' as u16
            } else {
                *u
            }
        })
        .collect()
}

#[test]
fn slash_inside_brace_alternation_does_not_break_prefilter() {
    let mut ix = Index::new(0);
    ix.upsert_record(mkfrn(5, 5), &record(true, 5, "."));
    ix.upsert_record(mkfrn(20, 1), &record(false, 5, "az"));
    ix.upsert_record(mkfrn(21, 1), &record(true, 5, "ax"));
    ix.upsert_record(mkfrn(22, 1), &record(false, 21, "y"));
    let (paths, total) = find(&ix, "a{x/y,z}");
    assert_eq!(total, 2, "{paths:?}");
    assert!(paths.iter().any(|p| p.ends_with("az")), "{paths:?}");
    assert!(paths.iter().any(|p| p.ends_with("y")), "{paths:?}");
}

#[test]
fn trailing_nonspace_whitespace_is_trimmed_like_ignore() {
    let ix = fixture();
    for suffix in ["\t", "\r", "\n", "\u{b}", "\u{c}"] {
        let pattern = format!("Cargo.toml{suffix}");
        let (paths, total) = find(&ix, &pattern);
        assert_eq!(total, 1, "pattern with {suffix:?}: {paths:?}");
    }
}

#[test]
fn whitespace_only_noop_cannot_capture_prefilter_gate() {
    let ix = fixture();
    let (paths, total) = find_multi(&ix, &["[cm]argo.toml", "\t"], true);
    assert_eq!(total, 1, "{paths:?}");
    assert!(paths[0].ends_with("Cargo.toml"), "{paths:?}");
}

#[test]
fn hardlink_each_link_is_matched_and_emitted() {
    let mut ix = Index::new(0);
    ix.upsert_record(mkfrn(5, 5), &record(true, 5, "."));
    ix.upsert_record(mkfrn(20, 1), &record(true, 5, "A"));
    ix.upsert_record(mkfrn(21, 1), &record(true, 5, "B"));
    let rec = RecordData {
        is_dir: false,
        names: vec![
            (mkfrn(20, 1), utf16("zzz.txt"), 1),
            (mkfrn(21, 1), utf16("foo.rs"), 1),
        ],
        ..Default::default()
    };
    ix.upsert_record(mkfrn(22, 1), &rec);

    let (paths, total) = find(&ix, "*.rs");
    assert_eq!(total, 1, "{paths:?}");
    assert!(paths[0].ends_with("foo.rs"), "{paths:?}");

    let (paths, total) = find(&ix, "foo.rs");
    assert_eq!(total, 1, "{paths:?}");
    assert!(paths[0].contains("B"), "{paths:?}");

    let (paths, _) = find(&ix, "!nothing");
    assert!(paths.iter().any(|p| p.ends_with("zzz.txt")), "{paths:?}");
    assert!(paths.iter().any(|p| p.ends_with("foo.rs")), "{paths:?}");

    let (paths, _) = find_multi(&ix, &["*", "!zzz.txt"], true);
    assert!(!paths.iter().any(|p| p.ends_with("zzz.txt")), "{paths:?}");
    assert!(paths.iter().any(|p| p.ends_with("foo.rs")), "{paths:?}");
}

#[test]
fn mixed_glob_and_iglob_groups_follow_ripgrep_precedence() {
    // rg 15.2: -g "*.rs" --iglob "!x.rs" over [X.rs, other.RS, good.rs]
    // yields exactly [good.rs]; neither uniform mode can express this.
    let mut ix = Index::new(0);
    ix.upsert_record(mkfrn(5, 5), &record(true, 5, "."));
    ix.upsert_record(mkfrn(20, 1), &record(false, 5, "X.rs"));
    ix.upsert_record(mkfrn(21, 1), &record(false, 5, "other.RS"));
    ix.upsert_record(mkfrn(22, 1), &record(false, 5, "good.rs"));
    let globs = vec!["*.rs".to_string()];
    let iglobs = vec!["!x.rs".to_string()];
    let (hits, total) = ix
        .find_override(&globs, &iglobs, &query(), &ascii_upcase, true, 100)
        .expect("valid");
    let paths: Vec<String> = hits.into_iter().map(|h| h.path).collect();
    assert_eq!(total, 1, "{paths:?}");
    assert!(paths[0].ends_with("good.rs"), "{paths:?}");

    // positive iglob beats negative glob: the iglob group has precedence
    let globs = vec!["!x.rs".to_string()];
    let iglobs = vec!["*.rs".to_string()];
    let (hits, total) = ix
        .find_override(&globs, &iglobs, &query(), &ascii_upcase, true, 100)
        .expect("valid");
    let paths: Vec<String> = hits.into_iter().map(|h| h.path).collect();
    assert!(paths.iter().any(|p| p.ends_with("X.rs")), "{paths:?}");
    assert!(total >= 2, "{paths:?}");
}

#[test]
fn non_ascii_path_prefix_uses_real_upcase_table() {
    let mut ix = Index::new(0);
    ix.upsert_record(mkfrn(5, 5), &record(true, 5, "."));
    ix.upsert_record(mkfrn(20, 1), &record(true, 5, "édir"));
    ix.upsert_record(mkfrn(21, 1), &record(false, 20, "main.rs"));
    let q = Query {
        files: true,
        dirs: true,
        path_prefix: Some(unicode_upcase(&utf16("\\édir"))),
        ..Default::default()
    };
    let patterns = vec!["*.rs".to_string()];
    let (hits, total) = ix
        .find_globs(&patterns, &q, &unicode_upcase, true, true, 100)
        .expect("valid");
    assert_eq!(total, 1);
    assert!(hits[0].path.ends_with("main.rs"));
}

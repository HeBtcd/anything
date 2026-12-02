//! Falsification loop 1 (poor-man's oracle, zero extra deps):
//! scan the volume, then compare index contents for a subtree against
//! independent recursive enumeration via std::fs. Bidirectional:
//!   forward: every fs-enumerated name must exist in the index
//!   backward: every index path under the prefix must exist on disk
//! Any mismatch is printed, never hidden.
//!
//! Run: cargo run -p core --example verify_subtree --release -- C C:\example

use std::path::Path;

fn main() {
    let letter = std::env::args().nth(1).unwrap_or_else(|| "C".into());
    let subtree = std::env::args().nth(2).unwrap_or_else(|| "C:\\example".into());
    let vol = ntfs_io::Volume::open(&letter).expect("volume open");
    let guid = ntfs_io::volume_guid(&letter).expect("guid");
    eprintln!("scanning...");
    let scan = core::scan::scan_volume(&vol, *guid.as_bytes()).expect("scan");
    let index = scan.index;
    let up = scan.upcase;
    let upcase = |units: &[u16]| up.upcase_units(units);
    eprintln!("scan done, verifying subtree {}", subtree);

    // collect every index path, then filter by the drive-letterless prefix
    // (index paths are volume-rooted "\foo\bar", never carry "C:")
    let mut index_paths = vec![];
    for (slot, node) in index.iter_nodes() {
        if node.sequence == 0 {
            continue;
        }
        if !node.flags.contains(core::index::NodeFlags::IN_USE) {
            continue;
        }
        let links = index.links_of(slot);
        for li in 0..links.len() {
            if let Some(p) = index.path_of(slot, li) {
                index_paths.push(p);
            }
        }
    }
    // normalize: strip "X:" from the prefix for comparison
    let bare_prefix = subtree
        .trim_start_matches(|c: char| c.is_ascii_alphabetic())
        .trim_start_matches(':');
    let bare_prefix_up: Vec<u16> = upcase(&bare_prefix.encode_utf16().collect::<Vec<_>>());
    index_paths.retain(|p| {
        let pu = upcase(&p.encode_utf16().collect::<Vec<_>>());
        pu.len() >= bare_prefix_up.len() && pu[..bare_prefix_up.len()] == bare_prefix_up[..]
    });
    index_paths.sort();
    println!("index paths under {}: {}", bare_prefix, index_paths.len());

    // forward: enumerate filesystem independently
    let mut fs_paths = vec![];
    let root = Path::new(&subtree);
    walk(root, &mut fs_paths, 0);
    println!("fs-enumerated paths: {}", fs_paths.len());

    // compare as sets, index paths need the drive letter re-attached
    let drive: String = subtree.chars().take(2).collect(); // "C:"
    let index_set: std::collections::BTreeSet<String> = index_paths
        .iter()
        .map(|p| format!("{}{}", drive, p).replace('/', "\\"))
        .collect();
    let fs_set: std::collections::BTreeSet<String> = fs_paths
        .iter()
        .map(|p| p.trim_end_matches('\\').to_string())
        .collect();

    // case-insensitive set comparison using the volume table
    let fold = |s: &str| -> Vec<u16> {
        upcase(&s.encode_utf16().collect::<Vec<_>>())
    };
    let index_folded: std::collections::BTreeSet<Vec<u16>> = index_set.iter().map(|s| fold(s)).collect();
    let fs_folded: std::collections::BTreeSet<Vec<u16>> = fs_set.iter().map(|s| fold(s)).collect();

    let mut missing_in_index = 0;
    let mut missing_on_disk = 0;
    for f in &fs_folded {
        if !index_folded.contains(f) {
            missing_in_index += 1;
            if missing_in_index <= 10 {
                println!("  MISSING-IN-INDEX: {}", String::from_utf16_lossy(f));
            }
        }
    }
    for i in &index_folded {
        if !fs_folded.contains(i) {
            missing_on_disk += 1;
            if missing_on_disk <= 10 {
                println!("  MISSING-ON-DISK: {}", String::from_utf16_lossy(i));
            }
        }
    }
    println!(
        "RESULT: fs={} index={} missing-in-index={} missing-on-disk={}",
        fs_folded.len(),
        index_folded.len(),
        missing_in_index,
        missing_on_disk
    );
    if missing_in_index == 0 && missing_on_disk == 0 {
        println!("SUBTREE VERIFIED: exact match");
    } else {
        println!("SUBTREE MISMATCH 鈥?investigate above");
        std::process::exit(1);
    }
}

fn walk(dir: &Path, out: &mut Vec<String>, depth: usize) {
    if depth > 24 || out.len() > 3_000_000 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return; // access denied etc: invisible to both sides symmetrically
    };
    for e in rd.flatten() {
        let p = e.path();
        let s = p.to_string_lossy().to_string();
        out.push(s);
        if e.file_type().map(|t| t.is_dir() && !t.is_symlink()).unwrap_or(false) {
            walk(&p, out, depth + 1);
        }
    }
}


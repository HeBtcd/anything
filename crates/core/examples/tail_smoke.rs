//! End-to-end hot-path falsification on the live volume:
//! 1. cold scan
//! 2. perform known file operations with unique marker names
//! 3. replay journal from the scan watermark
//! 4. assert the index reflects exactly those operations
//!
//! If any create/rename/delete class is mishandled, the assertions fail.
//! Run: cargo run -p core --example tail_smoke --release -- C

use core::tail::apply_batch;
use ntfs_io::{UsnJournal, Volume};
use std::time::Instant;

fn main() {
    let letter = std::env::args().nth(1).unwrap_or_else(|| "C".into());
    let vol = Volume::open(&letter).expect("volume open");
    let guid = ntfs_io::volume_guid(&letter).expect("guid");
    eprintln!("cold scanning...");
    let scan = core::scan::scan_volume(&vol, *guid.as_bytes()).expect("scan");
    let mut index = scan.index;
    let scan_usn = scan.outcome.watermark.usn;
    eprintln!("scan done in-use={} watermark usn={:#x}", scan.outcome.in_use, scan_usn);

    // step 2: unique marker operations in a temp dir on the same volume
    let tag = format!("ntfsagent-tail-{}", std::process::id());
    let dir = std::env::temp_dir().join(&tag);
    std::fs::create_dir_all(&dir).unwrap();
    let f_a = dir.join("alpha-marker.txt");
    let f_b = dir.join("beta-renamed.txt");
    let f_dead = dir.join("deadfile.txt");
    std::fs::write(&f_a, b"hello").unwrap();
    std::fs::write(&f_dead, b"mortal").unwrap();
    std::fs::rename(&f_a, &f_b).unwrap();
    std::fs::remove_file(&f_dead).unwrap();
    eprintln!("marker ops done in {}", dir.display());

    // step 3: drain journal from scan watermark
    let t0 = Instant::now();
    let journal = UsnJournal::query(&vol).expect("journal query");
    eprintln!("journal next usn now {:#x}, replaying from {:#x}", journal.next_usn, scan_usn);
    let mut total_applied = 0usize;
    let mut total_skipped = 0usize;
    let mut last_usn = scan_usn;
    let opts = ntfs_io::ReadUsnOptions::immediate(scan_usn, 0xFFFF_FFFF, journal.usn_journal_id);
    for batch in ntfs_io::UsnJournal::read_batches_with_options(&vol, opts).expect("read") {
        let batch = batch.expect("batch io");
        for rec in batch.records() {
            // trace marker-related events for diagnosis
            for parsed in ntfs_parse::usn::iterate_records(rec).flatten() {
                let name = parsed.file_name().unwrap_or("").to_string();
                if name.contains("marker") || name.contains("beta-renamed") || name.contains("deadfile") || name.contains(&tag) {
                    println!(
                        "  event usn={:#x} reason={:#x} kind={:?} frn={:#x} parent={:#x} name={:?}",
                        parsed.usn().unwrap_or(0),
                        parsed.reason().unwrap_or(0),
                        core::tail::classify(parsed.reason().unwrap_or(0)),
                        parsed.file_id128().map(|f| f.low_u64()).unwrap_or(0),
                        parsed.parent_file_id128().map(|f| f.low_u64()).unwrap_or(0),
                        name,
                    );
                }
            }
            let (a, s, m) = apply_batch(&mut index, rec);
            total_applied += a;
            total_skipped += s;
            if m > last_usn {
                last_usn = m;
            }
        }
    }
    eprintln!(
        "replayed in {:?}: applied={} skipped={} last_usn={:#x}",
        t0.elapsed(),
        total_applied,
        total_skipped,
        last_usn
    );

    // step 4: assertions — the falsification gate.
    // real volume $UpCase from the scan, not a synthetic table: case folding
    // correctness is part of what is being tested
    let up = scan.upcase;
    let upcase_fn = |units: &[u16]| up.upcase_units(units);

    let check_absent = |want: Vec<u16>| -> bool {
        let q = core::query::Query {
            name_substring: Some(want),
            files: true,
            ..Default::default()
        };
        let (hits, _) = index.find(&q, &upcase_fn, 10);
        !hits.iter().any(|h| h.path.contains(&tag))
    };
    let _ = &check_absent;

    // diagnostic: walk the chain for the marker file slot manually
    {
        let target_slot = 0x2b1936usize; // observed marker file slot family
        for (slot, node) in index.iter_nodes() {
            if node.sequence == 0 { continue; }
            let links = index.links_of(slot);
            if links.iter().any(|l| index.names.get_string(l.name) == "beta-renamed.txt") {
                println!("diag: beta file at slot {slot} seq={} links={}", node.sequence, links.len());
                let mut cur = slot;
                for depth in 0..12 {
                    let links = index.links_of(cur);
                    match links.first() {
                        None => { println!("diag:   chain end at slot {cur} (no parent link)"); break; }
                        Some(l) => {
                            let n = index.names.get_string(l.name);
                            let p = l.parent as usize;
                            let pinuse = index.iter_nodes().nth(p).map(|(_, pn)| pn.sequence != 0).unwrap_or(false);
                            println!("diag:   slot {cur} name={n:?} parent={p} parent_in_use={pinuse}");
                            if p == cur { break; }
                            cur = p;
                        }
                    }
                    if depth > 10 { break; }
                }
            }
        }
        let _ = target_slot;
    }

    let up_beta: Vec<u16> = "BETA-RENAMED.TXT".encode_utf16().collect();
    let q = core::query::Query {
        name_substring: Some(up_beta),
        files: true,
        ..Default::default()
    };
    let (hits, _) = index.find(&q, &upcase_fn, 10);
    let pass_rename = hits.iter().any(|h| h.path.ends_with("beta-renamed.txt"));
    println!("check renamed-file-present: {}", if pass_rename { "PASS" } else { "FAIL" });

    // alpha must be GONE as a final path (renamed away)
    let up_alpha: Vec<u16> = "ALPHA-MARKER.TXT".encode_utf16().collect();
    let q2 = core::query::Query {
        name_substring: Some(up_alpha),
        files: true,
        ..Default::default()
    };
    let (hits2, _) = index.find(&q2, &upcase_fn, 10);
    let pass_alpha_gone = !hits2.iter().any(|h| h.path.ends_with("alpha-marker.txt"));
    println!("check renamed-away-gone: {}", if pass_alpha_gone { "PASS" } else { "FAIL" });

    let pass_dead = check_absent("DEADFILE.TXT".encode_utf16().collect());
    println!("check deleted-file-absent: {}", if pass_dead { "PASS" } else { "FAIL" });

    std::fs::remove_dir_all(&dir).ok();

    if pass_rename && pass_alpha_gone && pass_dead {
        println!("HOT PATH: ALL PASS");
    } else {
        println!("HOT PATH: FAILURES — see above");
        std::process::exit(1);
    }
}

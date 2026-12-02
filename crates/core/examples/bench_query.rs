//! Query latency benchmark on a live volume: scan once, then time
//! find_fast vs find on representative queries.
//! Usage: bench_query <letter> [substring]

use std::time::Instant;

fn main() {
    let letter = std::env::args().nth(1).unwrap_or_else(|| "C".into());
    let needle = std::env::args().nth(2).unwrap_or_else(|| "cargo".into());
    let vol = ntfs_io::Volume::open(&letter).expect("volume open");
    let guid = ntfs_io::volume_guid(&letter).expect("guid");
    eprintln!("scanning...");
    let scan = core::scan::scan_volume(&vol, *guid.as_bytes()).expect("scan");
    eprintln!("scanned, benchmarking...");

    let upcase = |units: &[u16]| -> Vec<u16> { scan.upcase.upcase_units(units) };
    // verify ascii fastpath license: volume table must fold a-z to A-Z
    let test: Vec<u16> = (b'a'..=b'z').map(|c| c as u16).collect();
    let folded = upcase(&test);
    let ascii_ok = folded.iter().zip(b'A'..=b'Z').all(|(f, c)| *f == c as u16);
    println!("ascii fastpath licensed: {}", ascii_ok);

    let sub: Vec<u16> = needle
        .encode_utf16()
        .map(|u| if u >= 'a' as u16 && u <= 'z' as u16 { u - 32 } else { u })
        .collect();

    for round in 0..3 {
        let q = core::query::Query {
            name_substring: Some(sub.clone()),
            files: true,
            dirs: true,
            ..Default::default()
        };
        let t0 = Instant::now();
        let (hits, total) = scan.index.find_fast(&q, &upcase, ascii_ok, 50);
        let fast_t = t0.elapsed();
        let t1 = Instant::now();
        let (hits2, total2) = scan.index.find(&q, &upcase, 50);
        let slow_t = t1.elapsed();
        println!(
            "round {}: fast={:?} slow={:?} | total fast={} slow={} | first-hit-agree={}",
            round,
            fast_t,
            slow_t,
            total,
            total2,
            hits.first().map(|h| &h.path) == hits2.first().map(|h| &h.path)
        );
    }
}

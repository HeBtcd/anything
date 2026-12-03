use std::time::Instant;

fn main() {
    let letter = std::env::args().nth(1).unwrap_or_else(|| "C".into());
    let needle = std::env::args().nth(2).unwrap_or_else(|| "cargo".into());
    let vol = anything_ntfs_io::Volume::open(&letter).expect("volume open");
    let guid = anything_ntfs_io::volume_guid(&letter).expect("guid");
    eprintln!("scanning...");
    let scan = anything_core::scan::scan_volume(&vol, *guid.as_bytes()).expect("scan");
    eprintln!("scanned, benchmarking...");

    let upcase = |units: &[u16]| -> Vec<u16> { scan.upcase.upcase_units(units) };
    let test: Vec<u16> = (b'a'..=b'z').map(|c| c as u16).collect();
    let folded = upcase(&test);
    let ascii_ok = folded.iter().zip(b'A'..=b'Z').all(|(f, c)| *f == c as u16);
    println!("ascii fastpath licensed: {}", ascii_ok);

    let sub: Vec<u16> = needle
        .encode_utf16()
        .map(|u| {
            if u >= 'a' as u16 && u <= 'z' as u16 {
                u - 32
            } else {
                u
            }
        })
        .collect();

    for round in 0..3 {
        let q = anything_core::query::Query {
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

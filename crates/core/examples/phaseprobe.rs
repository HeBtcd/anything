use std::time::Instant;

fn main() {
    let letter = std::env::args().nth(1).unwrap_or_else(|| "C".into());
    let root = std::env::args().nth(2).unwrap_or_else(|| "C:/Windows".into());
    let vol = anything_ntfs_io::Volume::open(&letter).expect("volume open");
    let guid = anything_ntfs_io::volume_guid(&letter).expect("guid");
    let t_scan = Instant::now();
    let scan = anything_core::scan::scan_volume(&vol, *guid.as_bytes()).expect("scan");
    println!("scan took {:?}", t_scan.elapsed());
    let upcase = |units: &[u16]| -> Vec<u16> { scan.upcase.upcase_units(units) };
    let test: Vec<u16> = (b'a'..=b'z').map(|c| c as u16).collect();
    let folded = upcase(&test);
    let ascii_ok = folded.iter().zip(b'A'..=b'Z').all(|(f, c)| *f == c as u16);
    for round in 0..3 {
        let q = anything_core::query::Query {
            roots: vec![anything_core::query::SearchRoot {
                canonical: root.clone(),
                display: root.clone(),
                is_dir: true,
            }],
            files: true,
            dirs: false,
            volume: Some(format!("{}:", letter)),
            ..Default::default()
        };
        let preds = anything_core::find::FindPredicates {
            names: vec![],
            paths: vec![],
            file_type: Some(anything_core::find::FindType::File),
            size: None,
            mtime: None,
            maxdepth: None,
        };
        let t0 = Instant::now();
        let r = scan
            .index
            .find_with_predicates(&[], &[], &preds, &q, &upcase, ascii_ok, 1_000_000)
            .expect("query");
        println!(
            "round {}: wall {:?} hits {} total {}",
            round,
            t0.elapsed(),
            r.0.len(),
            r.1
        );
    }
}

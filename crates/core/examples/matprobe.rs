use std::time::Instant;

fn main() {
    let letter = std::env::args().nth(1).unwrap_or_else(|| "F".into());
    let vol = anything_ntfs_io::Volume::open(&letter).expect("volume open");
    let guid = anything_ntfs_io::volume_guid(&letter).expect("guid");
    let scan = anything_core::scan::scan_volume(&vol, *guid.as_bytes()).expect("scan");

    let upcase = |units: &[u16]| -> Vec<u16> { scan.upcase.upcase_units(units) };
    let test: Vec<u16> = (b'a'..=b'z').map(|c| c as u16).collect();
    let folded = upcase(&test);
    let ascii_ok = folded.iter().zip(b'A'..=b'Z').all(|(f, c)| *f == c as u16);

    let preds = anything_core::find::FindPredicates {
        names: vec![],
        paths: vec![],
        file_type: Some(anything_core::find::FindType::File),
        size: None,
        mtime: None,
        maxdepth: None,
    };
    for round in 0..6 {
        // A/B alternation within one process: even rounds run with the
        // materialize prefetch disabled, odd rounds enabled, so machine
        // noise hits both arms equally and the comparison is honest.
        if round % 2 == 0 {
            unsafe { std::env::set_var("MAT_NO_PF", "1") };
        } else {
            unsafe { std::env::remove_var("MAT_NO_PF") };
        }
        let q = anything_core::query::Query {
            roots: std::env::var_os("PROBE_ROOT").map(|r| {
                vec![anything_core::query::SearchRoot {
                    canonical: r.to_string_lossy().to_string(),
                    display: r.to_string_lossy().to_string(),
                    is_dir: true,
                }]
            })
            .unwrap_or_default(),
            files: true,
            dirs: false,
            volume: Some(format!("{}:", letter)),
            present_mode: if std::env::var_os("NO_PRESENT").is_some() {
                None
            } else {
                Some(anything_core::query::PresentMode::Find)
            },
            ..Default::default()
        };
        let t0 = Instant::now();
        let mut bytes = 0usize;
        let mut chunks = 0usize;
        let total = scan
            .index
            .find_with_predicates_streaming(
                &[],
                &[],
                &preds,
                &q,
                &upcase,
                ascii_ok,
                100_000_000,
                &mut |chunk: &[u8]| {
                    bytes += chunk.len();
                    chunks += 1;
                },
            )
            .expect("query");
        println!(
            "round {} [{}]: stream_wall {:?} total {} bytes {} chunks {}",
            round,
            if round % 2 == 0 { "no-pf" } else { "pf" },
            t0.elapsed(),
            total,
            bytes,
            chunks
        );
    }
}

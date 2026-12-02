//! Live cold-scan smoke/probe: `cargo run -p core --example scan_smoke --release -- C`
//! Read-only. Prints scan statistics; the oracle diff is the correctness gate,
//! this binary only proves the mechanics and measures baseline speed/memory.

use std::time::Instant;

fn main() {
    let letter = std::env::args().nth(1).unwrap_or_else(|| "C".into());
    eprintln!("opening volume {}...", letter);
    let vol = ntfs_io::Volume::open(&letter).expect("volume open");
    let guid = ntfs_io::volume_guid(&letter).expect("volume guid");
    eprintln!("scanning...");
    let t0 = Instant::now();
    let scan = core::scan::scan_volume(&vol, guid_bytes(&guid)).expect("scan");
    let elapsed = t0.elapsed();
    let o = &scan.outcome;
    println!("scan wall time: {:?}", elapsed);
    println!("records scanned: {}", o.records_scanned);
    println!("in use: {}", o.in_use);
    println!("free: {}", o.free);
    println!("torn: {}", o.torn);
    println!("parse errors: {}", o.parse_errors);
    println!("extension records: {}", o.extension_records);
    println!("attribute lists followed: {}", o.attribute_list_followed);
    println!("watermark: {}", o.watermark);
    println!("index nodes (path-bearing): {}", scan.index.node_count());
    println!(
        "interner: {} unique names, ~{} bytes heap",
        scan.index.names.len(),
        scan.index.names.heap_bytes()
    );
    // sample a few paths as a sanity display
    let mut shown = 0;
    for (slot, node) in scan.index.iter_nodes() {
        if shown >= 8 {
            break;
        }
        if node.sequence == 0 {
            continue;
        }
        if let Some(p) = scan.index.path_of(slot, 0) {
            println!("  sample: {}", p);
            shown += 1;
        }
    }
}

fn guid_bytes(u: &ntfs_io::Uuid) -> [u8; 16] {
    *u.as_bytes()
}

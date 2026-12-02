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
    println!(
        "process: private_bytes={}MB peak_private={}MB ({} slots)",
        private_bytes() / 1048576,
        peak_private_bytes() / 1048576,
        scan.index.slot_count()
    );
    println!("node_size_bytes={}", std::mem::size_of::<core::index::Node>());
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

#[repr(C)]
struct Pmc {
    cb: u32,
    page_faults: u32,
    peak_ws: usize,
    ws: usize,
    quota_peak_paged: usize,
    quota_paged: usize,
    quota_peak_nonpaged: usize,
    quota_nonpaged: usize,
    pagefile: usize,
    peak_pagefile: usize,
}

#[link(name = "psapi")]
extern "system" {
    fn GetProcessMemoryInfo(process: isize, counters: *mut Pmc, cb: u32) -> i32;
}

fn read_pmc() -> (usize, usize) {
    unsafe {
        let mut pmc: Pmc = std::mem::zeroed();
        pmc.cb = std::mem::size_of::<Pmc>() as u32;
        if GetProcessMemoryInfo(-1, &mut pmc, pmc.cb) != 0 {
            (pmc.pagefile, pmc.peak_pagefile)
        } else {
            (0, 0)
        }
    }
}

fn private_bytes() -> usize {
    read_pmc().0
}
fn peak_private_bytes() -> usize {
    read_pmc().1
}

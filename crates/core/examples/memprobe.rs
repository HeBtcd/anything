use anything_ntfs_io::{volume_guid, Volume};

fn main() {
    let vol = std::env::args().nth(1).unwrap_or_else(|| "F".to_string());
    let v = Volume::open(&vol).unwrap();
    let guid = volume_guid(&vol).unwrap();
    let t0 = std::time::Instant::now();
    let scan = anything_core::scan::scan_volume(&v, *guid.as_bytes()).unwrap();
    eprintln!("scan wall {:?}", t0.elapsed());
    let ix = &scan.index;
    probe_at_end(ix);
    for (name, bytes) in ix.names.memory_breakdown() {
        eprintln!("  interner/{name}: {:.1}MB", bytes as f64 / 1048576.0);
    }
    for (name, bytes) in ix.names.memory_breakdown() {
        eprintln!("  interner/{name}: {:.1}MB", bytes as f64 / 1048576.0);
    }
    for (name, bytes) in ix.memory_breakdown() {
        eprintln!("{name}: {:.1}MB", bytes as f64 / 1048576.0);
    }
}

// Private-bytes probe: if the process holds far more than the structural
// total after scan completes, the gap is allocator-level fragmentation or
// retention, not any single data structure.
fn private_bytes() -> u64 {
    #[repr(C)]
    struct Counters {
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
    unsafe extern "system" {
        fn GetProcessMemoryInfo(p: isize, c: *mut Counters, cb: u32) -> i32;
    }
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
    }
    unsafe {
        let mut c: Counters = std::mem::zeroed();
        c.cb = std::mem::size_of::<Counters>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) != 0 {
            c.pagefile as u64
        } else {
            0
        }
    }
}

#[allow(dead_code)]
fn probe_at_end(ix: &anything_core::index::Index) {
    let structural: usize = ix.memory_breakdown().iter().map(|(_, b)| *b).sum();
    eprintln!(
        "private_bytes: {:.1}MB structural_sum: {:.1}MB ratio: {:.2}",
        private_bytes() as f64 / 1048576.0,
        structural as f64 / 1048576.0,
        private_bytes() as f64 / structural as f64,
    );
}

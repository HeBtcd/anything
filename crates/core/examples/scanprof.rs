// In-process scan+materialize profiler: measures the real kernel cost
// distribution for a scoped enumeration query, no daemon, no IPC, no noise
// from machine load beyond the process itself.
use std::time::Instant;

fn main() {
    let letter = std::env::args().nth(1).unwrap_or_else(|| "C".into());
    let root_arg = std::env::args().nth(2).unwrap_or_else(|| "\\Windows\\System32".into());
    let vol = anything_ntfs_io::Volume::open(&letter).expect("volume open");
    let guid = anything_ntfs_io::volume_guid(&letter).expect("guid");
    let scan = anything_core::scan::scan_volume(&vol, *guid.as_bytes()).expect("scan");
    let ix = &scan.index;
    eprintln!("scan done, {} slots", ix.slot_count());

    // resolve root slot
    let root_slot = ix.slot_for_path(&root_arg).expect("root resolves");
    let input = ix.subtree_slots(root_slot);
    eprintln!("scan input len {}", input.len());

    let nodes = ix.nodes_slice();
    use anything_core::index::NodeFlags;

    // bare iteration over input (memory-access floor)
    let mut best_bare = f64::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        let mut acc = 0u64;
        for &slot in &input {
            let node = &nodes[slot];
            acc = acc.wrapping_add(node.size32 as u64 + node.parent as u64);
        }
        let el = t.elapsed().as_secs_f64() * 1000.0;
        if el < best_bare { best_bare = el; }
        if acc == 1 { eprintln!("x"); }
    }
    // kernel-shaped: flags + metadata-ish + first link access
    let mut best_kern = f64::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        let mut count = 0usize;
        for &slot in &input {
            let node = &nodes[slot];
            if !node.flags.contains(NodeFlags::IN_USE) { continue; }
            if node.flags.contains(NodeFlags::EXTENSION) { continue; }
            let is_dir = node.flags.contains(NodeFlags::IS_DIR);
            if is_dir { continue; } // files only
            if node.parent == anything_core::index::NO_LINK { continue; }
            let extra = ix.extra_links_of(slot);
            count += 1 + extra.map(|e| e.len()).unwrap_or(0);
        }
        let el = t.elapsed().as_secs_f64() * 1000.0;
        if el < best_kern { best_kern = el; }
        if count == 0 { eprintln!("y"); }
    }
    eprintln!(
        "bare {:.2}ms ({:.0}ns/cand)  kernel-shaped {:.2}ms ({:.0}ns/cand)  n={}",
        best_bare,
        best_bare * 1e6 / input.len() as f64,
        best_kern,
        best_kern * 1e6 / input.len() as f64,
        input.len()
    );
}

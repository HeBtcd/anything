//! Export an index snapshot in oracle JSONL format for independent diffing.
//! Usage: export_snap <letter-or-volume-guid-path> <out.jsonl>

fn main() {
    let volspec = std::env::args().nth(1).expect("volume spec");
    let out = std::env::args().nth(2).expect("output path");
    let vol = ntfs_io::Volume::open(&volspec).expect("volume open");
    // guid best-effort: for letter volumes resolve properly; guid-path
    // volumes parse from the path itself; watermark correctness is not
    // what this export is measuring
    let guid_bytes = if volspec.len() <= 2 {
        *ntfs_io::volume_guid(&volspec).expect("guid").as_bytes()
    } else {
        ntfs_io::Uuid::parse_volume_path(&volspec)
            .map(|u| *u.as_bytes())
            .unwrap_or([0u8; 16])
    };
    eprintln!("scanning {}...", volspec);
    let scan = core::scan::scan_volume(&vol, guid_bytes).expect("scan");
    eprintln!(
        "scanned: in_use={} torn={} errors={} alist={} ext={}",
        scan.outcome.in_use, scan.outcome.torn, scan.outcome.parse_errors, scan.outcome.attribute_list_followed, scan.outcome.extension_records
    );
    let mut f = std::io::BufWriter::new(std::fs::File::create(&out).expect("create output"));
    let stats = core::snapshot::export_snapshot(&scan.index, &mut f);
    use std::io::Write;
    let _ = f.flush();
    println!(
        "exported {} records ({} unmaterializable) to {}",
        stats.records, stats.skipped_unmaterializable, out
    );
}

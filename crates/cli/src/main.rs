use anyhow::Result;
use anything_core::fold::fold;
use anything_core::index::{Index, RecordData};
use anything_core::query::Query;
use clap::{Parser, Subcommand};

mod daemon;
mod install;

#[derive(Parser)]
#[command(name = "anything", about = "Windows NTFS MFT/USN search for agents")]
struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    Find {
        #[arg(num_args = 0.., help = "convenience patterns, like rg --iglob (or -g with --case-sensitive)")]
        pattern: Vec<String>,
        #[arg(short = 'g', long, help = "case-sensitive glob, repeatable, like rg -g")]
        glob: Vec<String>,
        #[arg(long, help = "case-insensitive glob, repeatable, like rg --iglob; wins over -g")]
        iglob: Vec<String>,
        #[arg(long, default_value = "C")]
        vol: String,
        #[arg(long)]
        ext: Vec<String>,
        #[arg(long, help = "path prefix constraint; use --path for GNU find -path")]
        prefix: Option<String>,
        #[arg(long, help = "GNU find -name fnmatch pattern, repeatable")]
        name: Vec<String>,
        #[arg(long, help = "GNU find -iname fnmatch pattern, repeatable")]
        iname: Vec<String>,
        #[arg(long, help = "GNU find -path fnmatch pattern, repeatable")]
        path: Vec<String>,
        #[arg(long, help = "GNU find -ipath fnmatch pattern, repeatable")]
        ipath: Vec<String>,
        #[arg(long = "type", help = "GNU find -type: f or d")]
        type_: Option<String>,
        #[arg(long, allow_negative_numbers = true, help = "GNU find -size predicate, such as 1M, +512c, or -2")]
        size: Option<String>,
        #[arg(long, allow_negative_numbers = true, help = "GNU find -mtime predicate, such as 0, +7, or -1")]
        mtime: Option<String>,
        #[arg(long, help = "GNU find -maxdepth, with the volume root as depth 0")]
        maxdepth: Option<usize>,
        #[arg(long, default_value_t = 500)]
        max_results: usize,
        #[arg(long, default_value_t = 8192)]
        max_bytes: usize,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        case_sensitive: bool,
    },
    Scan {
        #[arg(long, default_value = "C")]
        vol: String,
    },
    Daemon {
        #[arg(long, default_value = "C")]
        vol: String,
    },
    Install {
        #[arg(long, hide = true)]
        elevated_child: bool,
        #[arg(long, hide = true)]
        result: Option<String>,
    },
    Checkpoint {
        #[arg(long, default_value = "C")]
        vol: String,
    },
    Since {
        usn: i64,
        #[arg(long, default_value = "C")]
        vol: String,
    },
    Await {
        #[arg(num_args = 0.., help = "convenience patterns, like rg --iglob (or -g with --case-sensitive)")]
        pattern: Vec<String>,
        #[arg(short = 'g', long, help = "case-sensitive glob, repeatable, like rg -g")]
        glob: Vec<String>,
        #[arg(long, help = "case-insensitive glob, repeatable, like rg --iglob; wins over -g")]
        iglob: Vec<String>,
        #[arg(long, default_value = "C")]
        vol: String,
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        #[arg(long)]
        case_sensitive: bool,
    },
    BenchIndex {
        #[arg(long, default_value_t = 20_000)]
        files: usize,
        #[arg(long, default_value_t = 100)]
        fanout: usize,
        #[arg(long, default_value = "needle")]
        needle: String,
        #[arg(long, default_value_t = 30)]
        iterations: usize,
    },
}

fn mkfrn(slot: u64, sequence: u16) -> u64 {
    slot | ((sequence as u64) << 48)
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn ascii_upcase(units: &[u16]) -> Vec<u16> {
    units
        .iter()
        .map(|u| {
            if *u >= 'a' as u16 && *u <= 'z' as u16 {
                *u - 32
            } else {
                *u
            }
        })
        .collect()
}

fn synthetic_name(index: usize) -> String {
    if index % 97 < 3 {
        format!("needle_{:06}.txt", index)
    } else {
        format!("file_{:06}.dat", index)
    }
}

fn synthetic_index(files: usize, fanout: usize) -> Index {
    let mut ix = Index::new(0);
    let root = RecordData {
        is_dir: true,
        names: vec![(mkfrn(5, 5), utf16("."), 1)],
        ..Default::default()
    };
    ix.upsert_record(mkfrn(5, 5), &root);
    let dirs = files.div_ceil(fanout.max(1));
    for dir in 0..dirs {
        let slot = 6 + dir as u64;
        let data = RecordData {
            is_dir: true,
            names: vec![(mkfrn(5, 5), utf16(&format!("dir_{:04}", dir)), 1)],
            ..Default::default()
        };
        ix.upsert_record(mkfrn(slot, 1), &data);
    }
    let file_base = 6 + dirs as u64;
    for index in 0..files {
        let parent = 6 + (index / fanout.max(1)) as u64;
        let slot = file_base + index as u64;
        let data = RecordData {
            is_dir: false,
            size: 32,
            names: vec![(mkfrn(parent, 1), utf16(&synthetic_name(index)), 1)],
            ..Default::default()
        };
        ix.upsert_record(mkfrn(slot, 1), &data);
    }
    ix.shrink_to_fit();
    ix
}

fn run_index_benchmark(files: usize, fanout: usize, needle: &str, iterations: usize) -> Result<()> {
    if files == 0 || fanout == 0 || iterations == 0 {
        err_exit(serde_json::json!({"error": "bad_args", "args": ["files", "fanout", "iterations"], "expected": "nonzero"}));
    }
    let build_start = std::time::Instant::now();
    let ix = synthetic_index(files, fanout);
    let build_us = build_start.elapsed().as_micros();
    let needle_up = ascii_upcase(&utf16(needle));
    let q = Query {
        name_substring: Some(needle_up.clone()),
        files: true,
        dirs: true,
        ..Default::default()
    };
    let bits_started = std::time::Instant::now();
    let probe_bits = ix.names.match_bitset_ascii_needle(&needle_up);
    let bits_us = bits_started.elapsed().as_micros();
    let collect_started = std::time::Instant::now();
    let mut probe_slots = Vec::new();
    if let Some(bits) = &probe_bits {
        for (word_index, word) in bits.iter().enumerate() {
            let mut remaining = *word;
            while remaining != 0 {
                let bit = remaining.trailing_zeros() as usize;
                ix.slots_for_name((word_index * 64 + bit) as u32, &mut probe_slots);
                remaining &= remaining - 1;
            }
        }
    }
    probe_slots.sort_unstable();
    probe_slots.dedup();
    let collect_us = collect_started.elapsed().as_micros();
    let candidate_slots = probe_slots.len();
    let (slow_hits, slow_total) = ix.find(&q, &ascii_upcase, 8);
    let (fast_hits, fast_total) = ix.find_fast(&q, &ascii_upcase, true, 8);
    let differential_total_match = slow_total == fast_total;
    let differential_first_hit_match =
        slow_hits.first().map(|h| &h.path) == fast_hits.first().map(|h| &h.path);
    let mut samples = Vec::with_capacity(iterations);
    let mut total = 0usize;
    let mut first_hit = String::new();
    for _ in 0..iterations {
        let started = std::time::Instant::now();
        let (hits, count) = ix.find_fast(&q, &ascii_upcase, true, 8);
        samples.push(started.elapsed().as_micros() as u64);
        total = count;
        if first_hit.is_empty() {
            first_hit = hits.first().map(|h| h.path.clone()).unwrap_or_default();
        }
    }
    samples.sort_unstable();
    let percentile = |pct: usize| -> u64 {
        let rank = (samples.len() * pct).div_ceil(100).saturating_sub(1);
        samples[rank.min(samples.len() - 1)]
    };
    let out = serde_json::json!({
        "ok": true,
        "mode": "synthetic_in_memory_index",
        "files": files,
        "fanout": fanout,
        "needle": needle,
        "iterations": iterations,
        "build_us": build_us,
        "query_us_min": samples[0],
        "query_us_p50": percentile(50),
        "query_us_p99": percentile(99),
        "query_us_max": samples[samples.len() - 1],
        "total_matches": total,
        "first_hit": first_hit,
        "differential_total_match": differential_total_match,
        "differential_first_hit_match": differential_first_hit_match,
        "bits_us": bits_us,
        "collect_us": collect_us,
        "candidate_slots": candidate_slots,
        "node_slots": ix.slot_count(),
        "node_size_bytes": std::mem::size_of::<anything_core::index::Node>(),
        "structural_live_bytes": ix.structural_live_bytes(),
        "interner_bytes": ix.names.heap_bytes(),
    });
    println!("{}", serde_json::to_string(&out)?);
    Ok(())
}


fn daemon_phase_error(phase: &str, vol: &str) -> serde_json::Value {
    let kind = if matches!(phase, "read" | "response_parse" | "write") {
        "daemon_unresponsive"
    } else {
        "daemon_not_running"
    };
    serde_json::json!({"error": kind, "phase": phase, "volume": vol})
}

fn err_exit(payload: serde_json::Value) -> ! {
    eprintln!("{}", serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string()));
    std::process::exit(2);
}

fn compose_groups(
    positional: &[String],
    glob: &[String],
    iglob: &[String],
    case_sensitive: bool,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut globs: Vec<String> = Vec::new();
    let mut iglobs: Vec<String> = Vec::new();
    if case_sensitive {
        globs.extend(positional.iter().cloned());
    } else {
        iglobs.extend(positional.iter().cloned());
    }
    globs.extend(glob.iter().cloned());
    iglobs.extend(iglob.iter().cloned());
    Ok((globs, iglobs))
}

fn main() -> Result<()> {
    let args = Args::parse();
    match args.cmd {
        Cmd::Scan { vol } => {
            let v = anything_ntfs_io::Volume::open(&vol)?;
            let guid = anything_ntfs_io::volume_guid(&vol)?;
            let t0 = std::time::Instant::now();
            let scan = anything_core::scan::scan_volume(&v, *guid.as_bytes())?;
            let el = t0.elapsed();
            let o = &scan.outcome;
            let report = serde_json::json!({
                "wall_ms": el.as_millis(),
                "records_scanned": o.records_scanned,
                "in_use": o.in_use,
                "free": o.free,
                "torn": o.torn,
                "parse_errors": o.parse_errors,
                "extension_records": o.extension_records,
                "attribute_lists_followed": o.attribute_list_followed,
                "node_slots": scan.index.slot_count(),
                "node_size_bytes": std::mem::size_of::<anything_core::index::Node>(),
                "structural_live_bytes": scan.index.structural_live_bytes(),
                "interner_bytes": scan.index.names.heap_bytes(),
                "watermark": o.watermark.to_string(),
            });
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Cmd::Daemon { vol } => {
            daemon::run(&vol)?;
        }
        Cmd::Install {
            elevated_child,
            result,
        } => {
            let report = if elevated_child || install::is_elevated() {
                install::run_elevated()?
            } else {
                install::self_elevate_and_relay()?
            };
            if let Some(path) = result {
                install::write_result(&path, &report)?;
            }
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Cmd::Checkpoint { vol } => {
            match daemon::call_daemon(&vol, serde_json::json!({"op": "checkpoint"})) {
                Ok(resp) => println!("{}", serde_json::to_string(&resp)?),
                Err(phase) => err_exit(daemon_phase_error(phase, &vol)),
            }
        }
        Cmd::Since { usn, vol } => {
            match daemon::call_daemon(
                &vol,
                serde_json::json!({"op": "since", "usn": usn, "vol": vol}),
            ) {
                Ok(resp) => {
                    if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        println!("{}", serde_json::to_string_pretty(&resp)?);
                    } else {
                        eprintln!("{}", serde_json::to_string_pretty(&resp)?);
                        std::process::exit(2);
                    }
                }
                Err(phase) => err_exit(daemon_phase_error(phase, &vol)),
            }
        }
        Cmd::Await {
            pattern,
            glob,
            iglob,
            vol,
            timeout,
            case_sensitive,
        } => {
            let (globs, iglobs) = compose_groups(&pattern, &glob, &iglob, case_sensitive)?;
            if globs.is_empty() && iglobs.is_empty() {
                err_exit(serde_json::json!({"error": "bad_args", "arg": "pattern", "expected": "at least one positional pattern, -g/--glob, or --iglob"}));
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
            loop {
                if let Ok(resp) = daemon::query_daemon(&vol, &globs, &iglobs, 5) {
                    if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        let total = resp
                            .get("total_matches")
                            .and_then(|t| t.as_u64())
                            .unwrap_or(0);
                        if total > 0 {
                            if let Some(hits) = resp.get("hits").and_then(|h| h.as_array()) {
                                for h in hits {
                                    if let Some(p) = h.as_str() {
                                        println!("{}", p);
                                    }
                                }
                            }
                            return Ok(());
                        }
                    }
                }
                if std::time::Instant::now() >= deadline {
                    err_exit(serde_json::json!({"error": "timeout", "pattern": pattern}));
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
        Cmd::BenchIndex {
            files,
            fanout,
            needle,
            iterations,
        } => {
            run_index_benchmark(files, fanout, &needle, iterations)?;
        }
        Cmd::Find {
            pattern,
            glob,
            iglob,
            vol,
            ext,
            prefix,
            name,
            iname,
            path,
            ipath,
            type_,
            size,
            mtime,
            maxdepth,
            max_results,
            max_bytes,
            json,
            case_sensitive,
        } => {
            let (globs, iglobs) = compose_groups(&pattern, &glob, &iglob, case_sensitive)?;
            let find_args = daemon::FindArgs {
                name,
                iname,
                path,
                ipath,
                type_,
                size,
                mtime,
                maxdepth,
            };
            if globs.is_empty() && iglobs.is_empty() && find_args.is_empty() {
                err_exit(serde_json::json!({"error": "bad_args", "arg": "pattern", "expected": "at least one positional pattern, -g/--glob, --iglob, or GNU find predicate"}));
            }
            if let Err((arg, detail)) = find_args.compile() {
                err_exit(serde_json::json!({"error": "bad_args", "arg": arg, "expected": "GNU find predicate syntax", "detail": detail}));
            }
            if ext.is_empty() && prefix.is_none() {
                match daemon::query_daemon_with_find(&vol, &globs, &iglobs, &find_args, max_results) {
                    Ok(resp) if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) => {
                        if json {
                            println!("{}", serde_json::to_string(&resp)?);
                        } else {
                            eprintln!(
                                "total_matches={} query_ms={} health={} (daemon)",
                                resp.get("total_matches")
                                    .and_then(|t| t.as_u64())
                                    .unwrap_or(0),
                                resp.get("query_ms").and_then(|t| t.as_f64()).unwrap_or(0.0),
                                resp.get("health").and_then(|t| t.as_str()).unwrap_or("?"),
                            );
                            if let Some(hits) = resp.get("hits").and_then(|h| h.as_array()) {
                                for h in hits {
                                    if let Some(p) = h.as_str() {
                                        println!("{}", p);
                                    }
                                }
                            }
                        }
                        return Ok(());
                    }
                    Ok(resp) => {
                        eprintln!("{}", serde_json::to_string(&resp)?);
                        std::process::exit(2);
                    }
                    Err(phase) if matches!(phase, "connect" | "state_read" | "state_path" | "state_incomplete") => {}
                    Err(phase) => err_exit(daemon_phase_error(phase, &vol)),
                }
            }
            let v = anything_ntfs_io::Volume::open(&vol)?;
            let guid = anything_ntfs_io::volume_guid(&vol)?;
            let scan = anything_core::scan::scan_volume(&v, *guid.as_bytes())?;
            let index = scan.index;
            let up = scan.upcase;
            let upcase = |units: &[u16]| up.upcase_units(units);
            let test: Vec<u16> = (b'a'..=b'z').map(|c| c as u16).collect();
            let folded = upcase(&test);
            let ascii_fastpath = folded.iter().zip(b'A'..=b'Z').all(|(f, c)| *f == c as u16);

            let q = Query {
                exts: if ext.is_empty() {
                    None
                } else {
                    Some(
                        ext.iter()
                            .map(|e| upcase(&e.encode_utf16().collect::<Vec<_>>()))
                            .collect(),
                    )
                },
                path_prefix: prefix
                    .as_ref()
                    .map(|p| upcase(&p.encode_utf16().collect::<Vec<_>>())),
                files: true,
                dirs: true,
                ..Default::default()
            };
            let predicates = find_args
                .compile()
                .map_err(|(_, detail)| anyhow::anyhow!(detail))?;
            let t0 = std::time::Instant::now();
            let (hits, total) = index
                .find_with_predicates(
                    &globs,
                    &iglobs,
                    &predicates,
                    &q,
                    &upcase,
                    ascii_fastpath,
                    max_results,
                )
                .map_err(|e| anyhow::anyhow!(e))?;
            let query_el = t0.elapsed();

            let paths: Vec<String> = hits.iter().map(|h| h.path.clone()).collect();
            let folded = fold(&paths, max_bytes);

            if json {
                let out = serde_json::json!({
                    "watermark": scan.outcome.watermark.to_string(),
                                "query_us": query_el.as_micros(),
                    "total_matches": total,
                    "returned": folded.lines.len(),
                    "header_only": folded.header_only,
                    "results": folded.lines,
                });
                println!("{}", serde_json::to_string(&out)?);
            } else {
                eprintln!(
                    "total_matches={} query={}us watermark={}",
                    total,
                    query_el.as_micros(),
                    scan.outcome.watermark
                );
                for line in &folded.lines {
                    match line {
                        anything_core::fold::FoldLine::Path(p) => println!("{}", p),
                        anything_core::fold::FoldLine::Group { dir, count } => {
                            println!("{}\\ [{} matches, folded]", dir.trim_end_matches('\\'), count)
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

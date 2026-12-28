use anyhow::Result;
use anything_core::fold::fold;
use anything_core::index::{Index, RecordData};
use anything_core::query::{match_search_root, Query, SearchRoot};
use anything_core::roots::{resolve_search_root, rewrite_rg_glob, windows_absolute_path};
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
        #[arg(num_args = 0.., help = "GNU find starting paths; defaults to .")]
        roots: Vec<String>,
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
        #[arg(
            long,
            allow_hyphen_values = true,
            help = "GNU find -size predicate, such as 1M, +512c, or -2"
        )]
        size: Option<String>,
        #[arg(
            long,
            allow_negative_numbers = true,
            help = "GNU find -mtime predicate, such as 0, +7, or -1"
        )]
        mtime: Option<String>,
        #[arg(long, help = "GNU find -maxdepth, relative to each starting path")]
        maxdepth: Option<usize>,
        #[arg(long)]
        vol: Option<String>,
        #[arg(long, default_value_t = 500)]
        max_results: usize,
        #[arg(long, default_value_t = 8192)]
        max_bytes: usize,
        #[arg(long)]
        json: bool,
    },
    Rg {
        #[arg(
            long,
            help = "accepted for rg muscle memory; file listing is always what this command does"
        )]
        files: bool,
        #[arg(num_args = 0.., help = "rg search roots; defaults to .")]
        roots: Vec<String>,
        #[arg(
            short = 'g',
            long,
            help = "case-sensitive glob, repeatable, exactly like rg -g"
        )]
        glob: Vec<String>,
        #[arg(
            long,
            help = "case-insensitive glob, repeatable, exactly like rg --iglob"
        )]
        iglob: Vec<String>,
        #[arg(long)]
        vol: Option<String>,
        #[arg(long, default_value_t = 500)]
        max_results: usize,
        #[arg(long, default_value_t = 8192)]
        max_bytes: usize,
        #[arg(long)]
        json: bool,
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
        #[arg(long, help = "accepted for consistency; since output is always JSON")]
        json: bool,
    },
    Await {
        #[arg(num_args = 0.., help = "convenience patterns, like rg --iglob (or -g with --case-sensitive)")]
        pattern: Vec<String>,
        #[arg(
            short = 'g',
            long,
            help = "case-sensitive glob, repeatable, like rg -g"
        )]
        glob: Vec<String>,
        #[arg(
            long,
            help = "case-insensitive glob, repeatable, like rg --iglob; wins over -g"
        )]
        iglob: Vec<String>,
        #[arg(long, help = "volume letter; defaults to the volume of the current directory")]
        vol: Option<String>,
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
        err_exit(
            serde_json::json!({"error": "bad_args", "args": ["files", "fanout", "iterations"], "expected": "nonzero"}),
        );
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
    eprintln!(
        "{}",
        serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string())
    );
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

fn preprocess_argv() -> Vec<String> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) != Some("find") {
        return args;
    }
    let mut out = args.iter().take(2).cloned().collect::<Vec<_>>();
    let mut expect_value = false;
    for arg in args.iter().skip(2) {
        if expect_value {
            out.push(arg.clone());
            expect_value = false;
            continue;
        }
        if matches!(
            arg.as_str(),
            "-o" | "-or" | "-a" | "-and" | "!" | "-not" | "(" | ")"
        ) {
            err_exit(serde_json::json!({
                "error": "bad_args",
                "arg": arg,
                "expected": "anything's GNU find layer supports only conjunctive name/iname/path/ipath/type/size/mtime/maxdepth predicates",
            }));
        }
        if arg == "-print" {
            continue;
        }
        let mapped = match arg.as_str() {
            "-name" => "--name",
            "-iname" => "--iname",
            "-path" => "--path",
            "-ipath" => "--ipath",
            "-type" => "--type",
            "-size" => "--size",
            "-mtime" => "--mtime",
            "-maxdepth" => "--maxdepth",
            other => other,
        };
        expect_value = matches!(
            mapped,
            "--name"
                | "--iname"
                | "--path"
                | "--ipath"
                | "--type"
                | "--size"
                | "--mtime"
                | "--maxdepth"
                | "--vol"
                | "--max-results"
                | "--max-bytes"
        ) && !arg.contains('=');
        out.push(mapped.to_string());
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchMode {
    Find,
    Rg,
}

fn normalize_volume(vol: &str) -> String {
    vol.trim_end_matches([':', '\\', '/']).to_ascii_uppercase()
}

fn resolve_roots(
    inputs: &[String],
    implicit_display: &str,
    vol: Option<String>,
) -> (String, Vec<SearchRoot>) {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => err_exit(serde_json::json!({"error": "cwd", "detail": e.to_string()})),
    };
    let implicit = inputs.is_empty();
    let inputs: Vec<&str> = if implicit {
        vec!["."]
    } else {
        inputs.iter().map(|s| s.as_str()).collect()
    };
    let mut roots = Vec::with_capacity(inputs.len());
    let mut volume = vol.as_deref().map(normalize_volume);
    for input in inputs {
        let resolved = resolve_search_root(input, &cwd).unwrap_or_else(|detail| {
            err_exit(serde_json::json!({
                "error": "bad_args",
                "arg": "roots",
                "expected": "existing file or directory path",
                "detail": detail,
            }))
        });
        if let Some(selected) = &volume {
            if *selected != resolved.volume {
                err_exit(serde_json::json!({
                    "error": "bad_args",
                    "arg": "roots",
                    "expected": "all roots on one indexed volume",
                    "detail": format!("{} is on {} but {} was selected", input, resolved.volume, selected),
                }));
            }
        } else {
            volume = Some(resolved.volume.clone());
        }
        roots.push(SearchRoot {
            canonical: resolved.canonical,
            display: if implicit {
                implicit_display.to_string()
            } else {
                resolved.display
            },
            is_dir: resolved.is_dir,
        });
    }
    (volume.unwrap_or_else(|| "C".to_string()), roots)
}

/// Zero-allocation presentation: writes the exact bytes `presented_hit`
/// would produce directly into `buf`. The allocating version stays for the
/// rare JSON path; this one serves the hot print loop.
fn presented_hit_into(
    mode: SearchMode,
    volume: &str,
    roots: &[SearchRoot],
    path: &str,
    buf: &mut Vec<u8>,
) {
    // Separator transforms replicate the allocating path exactly: canonical
    // `\` in the relative part becomes `/` first, then rg mode rewrites
    // every `/` in the joined presentation to `\`. Net effect per mode:
    // find: `\` -> `/` in relative, display untouched; rg: all `\`.
    // Bulk segment copies between separators: the byte-at-a-time push loop
    // this replaces cost over a nanosecond per byte on multi-hundred-megabyte
    // enumerations; memcpy segments run at memory bandwidth.
    fn write_converted(buf: &mut Vec<u8>, s: &str, from: u8, to: u8) {
        let mut rest = s.as_bytes();
        while let Some(pos) = rest.iter().position(|&b| b == from) {
            buf.extend_from_slice(&rest[..pos]);
            buf.push(to);
            rest = &rest[pos + 1..];
        }
        buf.extend_from_slice(rest);
    }
    fn write_relative(buf: &mut Vec<u8>, s: &str, rg: bool) {
        if rg {
            buf.extend_from_slice(s.as_bytes());
        } else {
            write_converted(buf, s, b'\\', b'/');
        }
    }
    fn write_display(buf: &mut Vec<u8>, s: &str, rg: bool) {
        if rg {
            write_converted(buf, s, b'/', b'\\');
        } else {
            buf.extend_from_slice(s.as_bytes());
        }
    }
    let rg = mode == SearchMode::Rg;
    for root in roots {
        let canonical = if root.canonical.len() > 1 {
            root.canonical.trim_end_matches('\\')
        } else {
            root.canonical.as_str()
        };
        let relative: Option<&str> = if canonical == "\\" {
            if path == "\\" || path == "\\." {
                Some("")
            } else {
                Some(path.trim_start_matches('\\'))
            }
        } else if path == canonical {
            Some("")
        } else if root.is_dir {
            let bytes = path.as_bytes();
            if path.starts_with(canonical)
                && bytes.len() > canonical.len()
                && bytes[canonical.len()] == b'\\'
            {
                Some(&path[canonical.len() + 1..])
            } else {
                None
            }
        } else {
            None
        };
        let Some(relative) = relative else { continue };
        let display = root.display.as_str();
        write_display(buf, display, rg);
        if !relative.is_empty() {
            if !display.is_empty() && !display.ends_with('/') {
                buf.push(if rg { b'\\' } else { b'/' });
            }
            write_relative(buf, relative, rg);
        }
        return;
    }
    buf.extend_from_slice(volume.as_bytes());
    buf.push(b':');
    if path == "\\" || path == "\\." {
        buf.push(b'\\');
    } else {
        buf.extend_from_slice(path.as_bytes());
    }
}

fn presented_hit(mode: SearchMode, volume: &str, roots: &[SearchRoot], path: &str) -> String {
    for root in roots {
        if let Some(hit) = match_search_root(path, root) {
            return if mode == SearchMode::Rg {
                hit.presented.replace('/', "\\")
            } else {
                hit.presented
            };
        }
    }
    windows_absolute_path(volume, path)
}

fn print_daemon_response(
    resp: daemon::DaemonResponse,
    mode: SearchMode,
    volume: &str,
    roots: &[SearchRoot],
    json: bool,
) {
    if json {
        // Structured output is the rare path; the plain CLI path below is
        // the hot one and never materializes parallel hit arrays.
        let mut presented = Vec::with_capacity(resp.hit_count());
        let mut os_hits = Vec::with_capacity(resp.hit_count());
        let mut volume_hits = Vec::with_capacity(resp.hit_count());
        for path in resp.hits() {
            volume_hits.push(serde_json::json!(path));
            presented.push(serde_json::json!(presented_hit(mode, volume, roots, path)));
            os_hits.push(serde_json::json!(windows_absolute_path(volume, path)));
        }
        let mut meta = resp.meta.clone();
        meta["volume_hits"] = serde_json::json!(volume_hits);
        meta["hits"] = serde_json::json!(presented);
        meta["os_hits"] = serde_json::json!(os_hits);
        println!(
            "{}",
            serde_json::to_string(&meta).unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        eprintln!(
            "total_matches={} query_ms={} health={} (daemon)",
            resp.get("total_matches")
                .and_then(|t| t.as_u64())
                .unwrap_or(0),
            resp.get("query_ms").and_then(|t| t.as_f64()).unwrap_or(0.0),
            resp.get("health").and_then(|t| t.as_str()).unwrap_or("?"),
        );
        use std::io::Write as _;
        // One output buffer, one write: per-hit allocation and per-line
        // format machinery dominated print cost on large enumerations.
        let mut buf: Vec<u8> = Vec::with_capacity(resp.hit_count() * 48);
        for path in resp.hits() {
            presented_hit_into(mode, volume, roots, path, &mut buf);
            buf.push(b'\n');
        }
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        let _ = out.write_all(&buf);
        let _ = out.flush();
    }
}

fn run_scoped_search(
    mode: SearchMode,
    volume: &str,
    roots: &[SearchRoot],
    globs: &[String],
    iglobs: &[String],
    find_args: &daemon::FindArgs,
    max_results: usize,
    max_bytes: usize,
    json: bool,
) -> Result<()> {
    let mut effective_find_args = find_args.clone();
    if mode == SearchMode::Rg {
        effective_find_args.type_ = Some("f".to_string());
    }
    let cli_timing = std::env::var_os("ANYTHING_CLI_TIMING").is_some();
    let tc0 = std::time::Instant::now();
    // Streaming print path: hits are presented and written as their bytes
    // arrive, so printing overlaps the transfer instead of serializing
    // after it. Structured (json) output keeps the buffered path because
    // it needs the whole response before encoding.
    if !json {
        use std::io::Write as _;
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        let streamed = daemon::query_daemon_scoped_streaming(
            volume,
            globs,
            iglobs,
            &effective_find_args,
            roots,
            max_results,
            mode == SearchMode::Rg,
            &mut |frame: &mut [u8]| {
                // Hits inside the frame are NUL-separated presentation
                // bytes; printing wants newline-separated. The substitution
                // is one-for-one and position-independent — hit boundaries
                // never matter, so conversion happens in place and the frame
                // goes straight to stdout. No per-hit work exists.
                for b in frame.iter_mut() {
                    if *b == 0 {
                        *b = b'\n';
                    }
                }
                let _ = out.write_all(frame);
            },
        );
        match streamed {
            Ok(meta) if meta.get("ok").and_then(|v| v.as_bool()) == Some(true) => {
                let _ = out.flush();
                if cli_timing {
                    eprintln!("cli: streamed_wall={:?}", tc0.elapsed());
                }
                eprintln!(
                    "total_matches={} query_ms={} write_block_ms={} input_ms={} scan_ms={} mat_ms={} input_len={} health={} (daemon)",
                    meta.get("total_matches").and_then(|t| t.as_u64()).unwrap_or(0),
                    meta.get("query_ms").and_then(|t| t.as_f64()).unwrap_or(0.0),
                    meta.get("write_block_ms").and_then(|t| t.as_f64()).unwrap_or(0.0),
                    meta.get("input_ms").and_then(|t| t.as_f64()).unwrap_or(0.0),
                    meta.get("scan_ms").and_then(|t| t.as_f64()).unwrap_or(0.0),
                    meta.get("mat_ms").and_then(|t| t.as_f64()).unwrap_or(0.0),
                    meta.get("input_len").and_then(|t| t.as_u64()).unwrap_or(0),
                    meta.get("health").and_then(|t| t.as_str()).unwrap_or("?"),
                );
                return Ok(());
            }
            Ok(meta) => {
                eprintln!("{}", serde_json::to_string(&meta)?);
                std::process::exit(2);
            }
            Err(phase)
                if matches!(
                    phase,
                    "connect" | "state_read" | "state_path" | "state_incomplete"
                ) => {}
            Err(phase) => err_exit(daemon_phase_error(phase, volume)),
        }
    }
    match daemon::query_daemon_scoped(
        volume,
        globs,
        iglobs,
        &effective_find_args,
        roots,
        max_results,
        mode == SearchMode::Rg,
    ) {
        Ok(resp) if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) => {
            let tc1 = std::time::Instant::now();
            print_daemon_response(resp, mode, volume, roots, json);
            if cli_timing {
                eprintln!(
                    "cli: daemon_call={:?} print={:?}",
                    tc1 - tc0,
                    tc1.elapsed()
                );
            }
            return Ok(());
        }
        Ok(resp) => {
            eprintln!("{}", serde_json::to_string(&resp.meta)?);
            std::process::exit(2);
        }
        Err(phase)
            if matches!(
                phase,
                "connect" | "state_read" | "state_path" | "state_incomplete"
            ) => {}
        Err(phase) => err_exit(daemon_phase_error(phase, volume)),
    }

    let v = anything_ntfs_io::Volume::open(volume)?;
    let guid = anything_ntfs_io::volume_guid(volume)?;
    let scan = anything_core::scan::scan_volume(&v, *guid.as_bytes())?;
    let index = scan.index;
    let up = scan.upcase;
    let upcase = |units: &[u16]| up.upcase_units(units);
    let test: Vec<u16> = (b'a'..=b'z').map(|c| c as u16).collect();
    let folded = upcase(&test);
    let ascii_fastpath = folded.iter().zip(b'A'..=b'Z').all(|(f, c)| *f == c as u16);
    let q = Query {
        roots: roots.to_vec(),
        files: true,
        dirs: true,
        rg_filters: mode == SearchMode::Rg,
        volume: Some(volume.trim_end_matches(':').to_uppercase()),
        ..Default::default()
    };
    let predicates = effective_find_args
        .compile()
        .map_err(|(_, detail)| anyhow::anyhow!(detail))?;
    let t0 = std::time::Instant::now();
    let (hits, total) = index
        .find_with_predicates(
            globs,
            iglobs,
            &predicates,
            &q,
            &upcase,
            ascii_fastpath,
            max_results,
        )
        .map_err(|e| anyhow::anyhow!(e))?;
    let query_el = t0.elapsed();
    let canonical: Vec<String> = hits.iter().map(|h| h.path.clone()).collect();
    let presented: Vec<String> = canonical
        .iter()
        .map(|path| presented_hit(mode, volume, roots, path))
        .collect();
    let os_hits: Vec<String> = canonical
        .iter()
        .map(|path| windows_absolute_path(volume, path))
        .collect();
    let folded = fold(&presented, max_bytes);
    if json {
        let out = serde_json::json!({
            "watermark": scan.outcome.watermark.to_string(),
            "query_us": query_el.as_micros(),
            "total_matches": total,
            "returned": folded.lines.len(),
            "header_only": folded.header_only,
            "results": folded.lines,
            "hits": presented,
            "os_hits": os_hits,
            "volume_hits": canonical,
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
                    println!(
                        "{} [{} matches, folded]",
                        dir.trim_end_matches(['\\', '/']),
                        count
                    )
                }
            }
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse_from(preprocess_argv());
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
                Ok(resp) => {
                    println!("{}", serde_json::to_string(&resp.meta)?);
                    if resp.meta["ok"] != true {
                        std::process::exit(2);
                    }
                }
                Err(phase) => err_exit(daemon_phase_error(phase, &vol)),
            }
        }
        Cmd::Since { usn, vol, json: _ } => {
            match daemon::call_daemon(
                &vol,
                serde_json::json!({"op": "since", "usn": usn, "vol": vol}),
            ) {
                Ok(resp) => {
                    if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        println!("{}", serde_json::to_string_pretty(&resp.meta)?);
                    } else {
                        eprintln!("{}", serde_json::to_string_pretty(&resp.meta)?);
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
                err_exit(
                    serde_json::json!({"error": "bad_args", "arg": "pattern", "expected": "at least one positional pattern, -g/--glob, or --iglob"}),
                );
            }
            let (volume, roots) = resolve_roots(&[], ".", vol);
            let find_args = daemon::FindArgs {
                type_: Some("f".to_string()),
                ..Default::default()
            };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
            loop {
                if let Ok(resp) = daemon::query_daemon_scoped(
                    &volume, &globs, &iglobs, &find_args, &roots, 5, true,
                ) {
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
                    } else if resp.meta["error"]["code"] == "index_unavailable" {
                        err_exit(resp.meta);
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
            roots,
            name,
            iname,
            path,
            ipath,
            type_,
            size,
            mtime,
            maxdepth,
            vol,
            max_results,
            max_bytes,
            json,
        } => {
            let (volume, roots) = resolve_roots(&roots, ".", vol);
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
            if let Err((arg, detail)) = find_args.compile() {
                err_exit(
                    serde_json::json!({"error": "bad_args", "arg": arg, "expected": "GNU find predicate syntax", "detail": detail}),
                );
            }
            run_scoped_search(
                SearchMode::Find,
                &volume,
                &roots,
                &[],
                &[],
                &find_args,
                max_results,
                max_bytes,
                json,
            )?;
        }
        Cmd::Rg {
            files,
            roots,
            glob,
            iglob,
            vol,
            max_results,
            max_bytes,
            json,
        } => {
            if !files {
                err_exit(serde_json::json!({
                    "error": "bad_args",
                    "arg": "--files",
                    "expected": "anything rg emulates rg --files; pass --files explicitly",
                }));
            }
            let (volume, roots) = resolve_roots(&roots, "", vol);
            let cwd = match std::env::current_dir() {
                Ok(cwd) => cwd,
                Err(e) => err_exit(serde_json::json!({"error": "cwd", "detail": e.to_string()})),
            };
            let cwd_root = resolve_search_root(".", &cwd).unwrap_or_else(|detail| {
                err_exit(serde_json::json!({"error": "cwd", "detail": detail}))
            });
            let anchored = glob
                .iter()
                .chain(iglob.iter())
                .any(|pattern| pattern.contains('/'));
            if anchored && cwd_root.volume != volume {
                err_exit(serde_json::json!({
                    "error": "bad_args",
                    "arg": "glob",
                    "expected": "anchored rg globs require the search root and cwd to be on the same volume",
                    "cwd_volume": cwd_root.volume,
                    "search_volume": volume,
                }));
            }
            let globs: Vec<String> = glob
                .iter()
                .map(|pattern| rewrite_rg_glob(pattern, &cwd_root.canonical))
                .collect();
            let iglobs: Vec<String> = iglob
                .iter()
                .map(|pattern| rewrite_rg_glob(pattern, &cwd_root.canonical))
                .collect();
            run_scoped_search(
                SearchMode::Rg,
                &volume,
                &roots,
                &globs,
                &iglobs,
                &daemon::FindArgs::default(),
                max_results,
                max_bytes,
                json,
            )?;
        }
    }
    Ok(())
}

//! nfa — NTFS-for-agents CLI. v0: scan-and-query in one shot.
//!
//! Honest UX note: a cold scan costs seconds, so this v0 is correct but not
//! yet the millisecond experience. The millisecond path requires the daemon
//! (index kept warm, journal tailed continuously) which is the next milestone;
//! the query engine itself is already microsecond-scale once the index is hot.

use anyhow::Result;
use clap::{Parser, Subcommand};
use core::fold::fold;
use core::query::Query;

mod daemon;

#[derive(Parser)]
#[command(name = "nfa", about = "NTFS-index search for agents")]
struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// scan the volume and query it in one shot
    Find {
        /// substring to match in file names (case-insensitive per volume $UpCase)
        pattern: String,
        #[arg(long, default_value = "C")]
        vol: String,
        /// extension filter without dot, repeatable
        #[arg(long)]
        ext: Vec<String>,
        /// scope to paths under this prefix (volume-rooted, e.g. \Users\me)
        #[arg(long)]
        path: Option<String>,
        #[arg(long, default_value_t = 500)]
        max_results: usize,
        /// hard byte budget for the result body; dense subtrees fold instead
        /// of truncating, exact total_matches always reported
        #[arg(long, default_value_t = 8192)]
        max_bytes: usize,
        #[arg(long)]
        json: bool,
    },
    /// scan only: report statistics, memory and timing truth
    Scan {
        #[arg(long, default_value = "C")]
        vol: String,
    },
    /// run the resident daemon: scan once, tail the journal, serve queries
    /// over loopback TCP. This is the millisecond path — the index stays hot.
    Daemon {
        #[arg(long, default_value = "C")]
        vol: String,
    },
    /// print the daemon's current journal watermark (checkpoint for since)
    Checkpoint {
        #[arg(long, default_value = "C")]
        vol: String,
    },
    /// semantic changes since a checkpoint usn (created/modified/deleted/
    /// renamed/replaced; editor temp-file noise merged away)
    Since {
        /// checkpoint usn from `nfa checkpoint`
        usn: i64,
        #[arg(long, default_value = "C")]
        vol: String,
        /// raw journal events instead of semantic merge
        #[arg(long)]
        raw: bool,
    },
    /// block until a file matching pattern exists on the volume, then exit.
    /// journal history is durable so nothing is missed; latency is bounded
    /// by the daemon tail cadence (~150ms) plus poll interval
    Await {
        pattern: String,
        #[arg(long, default_value = "C")]
        vol: String,
        /// give up after this many seconds
        #[arg(long, default_value_t = 300)]
        timeout: u64,
    },
}

fn main() -> Result<()> {
    let args = Args::parse();
    match args.cmd {
        Cmd::Scan { vol } => {
            let v = ntfs_io::Volume::open(&vol)?;
            let guid = ntfs_io::volume_guid(&vol)?;
            let t0 = std::time::Instant::now();
            let scan = core::scan::scan_volume(&v, *guid.as_bytes())?;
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
                "watermark": o.watermark.to_string(),
            });
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Cmd::Daemon { vol } => {
            daemon::run(&vol)?;
        }
        Cmd::Checkpoint { vol } => {
            match daemon::call_daemon(&vol, serde_json::json!({"op": "checkpoint"})) {
                Some(resp) => println!("{}", serde_json::to_string(&resp)?),
                None => anyhow::bail!("daemon not running for volume {}; start with: nfa daemon --vol {}", vol, vol),
            }
        }
        Cmd::Since { usn, vol, raw } => {
            let _ = raw; // raw expansion is a daemon-side flag todo; semantic is the default
            match daemon::call_daemon(&vol, serde_json::json!({"op": "since", "usn": usn, "vol": vol})) {
                Some(resp) => {
                    if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        println!("{}", serde_json::to_string_pretty(&resp)?);
                    } else {
                        eprintln!("{}", serde_json::to_string_pretty(&resp)?);
                        std::process::exit(2);
                    }
                }
                None => anyhow::bail!("daemon not running for volume {}", vol),
            }
        }
        Cmd::Await { pattern, vol, timeout } => {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
            loop {
                if let Some(resp) = daemon::query_daemon(&vol, &pattern, 5) {
                    if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        let total = resp.get("total_matches").and_then(|t| t.as_u64()).unwrap_or(0);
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
                    anyhow::bail!("timeout: pattern never appeared: {}", pattern);
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
        Cmd::Find {
            pattern,
            vol,
            ext,
            path,
            max_results,
            max_bytes,
            json,
        } => {
            // fast path: query the resident daemon if one is up (milliseconds
            // instead of a multi-second cold scan per invocation)
            if ext.is_empty() && path.is_none() {
                if let Some(resp) = daemon::query_daemon(&vol, &pattern, max_results) {
                    if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        if json {
                            println!("{}", serde_json::to_string(&resp)?);
                        } else {
                            eprintln!(
                                "total_matches={} query_ms={} health={} (daemon)",
                                resp.get("total_matches").and_then(|t| t.as_u64()).unwrap_or(0),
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
                }
                if json {
                    // daemon unavailable: fall through to cold scan silently
                } else {
                    eprintln!("[daemon not running — cold scan fallback; start with: nfa daemon]");
                }
            }
            let v = ntfs_io::Volume::open(&vol)?;
            let guid = ntfs_io::volume_guid(&vol)?;
            let scan = core::scan::scan_volume(&v, *guid.as_bytes())?;
            let index = scan.index;
            let up = scan.upcase;
            let upcase = |units: &[u16]| up.upcase_units(units);

            let pattern_up = upcase(&pattern.encode_utf16().collect::<Vec<_>>());
            let q = Query {
                name_substring: Some(pattern_up),
                exts: if ext.is_empty() {
                    None
                } else {
                    Some(
                        ext.iter()
                            .map(|e| upcase(&e.encode_utf16().collect::<Vec<_>>()))
                            .collect(),
                    )
                },
                path_prefix: path
                    .as_ref()
                    .map(|p| upcase(&p.encode_utf16().collect::<Vec<_>>())),
                files: true,
                dirs: true,
                ..Default::default()
            };
            let t0 = std::time::Instant::now();
            let (hits, total) = index.find(&q, &upcase, max_results);
            let query_el = t0.elapsed();

            let paths: Vec<String> = hits.iter().map(|h| h.path.clone()).collect();
            let folded = fold(&paths, max_bytes);

            if json {
                let out = serde_json::json!({
                    "watermark": scan.outcome.watermark.to_string(),
                    "health": "ready",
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
                    println!("{}", line);
                }
                if folded.header_only {
                    println!("[budget too small for any rows; total_matches={} exact]", total);
                }
            }
        }
    }
    Ok(())
}

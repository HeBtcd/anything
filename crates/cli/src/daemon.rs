//! Daemon: resident index + journal tailer + newline-JSON query service.
//!
//! v1 transport: TCP on 127.0.0.1 with a per-start random token, state file
//! in %LOCALAPPDATA%\nfa\ (per-user directory). The spec target is a named
//! pipe with explicit DACL; TCP+token is the documented interim and the
//! threat model difference is written down in STATUS.md, not hidden.
//!
//! Concurrency doctrine (DESIGN-M2M4 L1, cost-adjusted): queries never see
//! torn state because journal application is batched under a single write
//! lock acquisition per drain cycle; readers either observe the index
//! entirely before or entirely after a batch. Batch boundary = snapshot
//! boundary. Copy-on-write publication of a 250MB index is physically
//! infeasible, so snapshot isolation is provided at batch granularity by
//! lock discipline instead of by immutability — same guarantee, honest cost.

use anyhow::{Context, Result};
use core::index::Index;
use core::query::Query;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, RwLock};

pub struct Shared {
    pub index: RwLock<Index>,
    pub upcase: ntfs_parse::UpCaseTable,
    pub usn: RwLock<i64>,
    pub journal_id: u64,
    pub health: RwLock<&'static str>, // ready | resyncing | journal_wrapped
    pub token: String,
    pub ascii_fastpath: bool,
}

fn state_dir() -> Result<std::path::PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .context("LOCALAPPDATA unset")?;
    let dir = base.join("nfa");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn state_file(vol: &str) -> Result<std::path::PathBuf> {
    let letter = vol.trim_end_matches(|c| c == ':' || c == '\\');
    Ok(state_dir()?.join(format!("daemon-{}.json", letter)))
}

fn gen_token() -> String {
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x12345678)
        ^ (std::process::id() as u64) << 32;
    let mut out = String::new();
    for _ in 0..4 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push_str(&format!("{:016x}", x));
    }
    out
}

/// drain available journal records into the index; returns max usn seen.
/// Caller holds nothing; locking happens inside per batch cycle.
fn drain_journal(
    vol: &ntfs_io::Volume,
    shared: &Arc<Shared>,
    from_usn: i64,
) -> Result<i64> {
    let journal = ntfs_io::UsnJournal::query(vol)?;
    if journal.next_usn <= from_usn {
        return Ok(from_usn);
    }
    let opts = ntfs_io::ReadUsnOptions::immediate(from_usn, 0xFFFF_FFFF, journal.usn_journal_id);
    let mut max_usn = from_usn;
    let batches = match ntfs_io::UsnJournal::read_batches_with_options(vol, opts) {
        Ok(b) => b,
        Err(e) => {
            let msg = format!("{}", e);
            if msg.contains("1181") || msg.to_lowercase().contains("journal") {
                *shared.health.write().unwrap() = "journal_wrapped";
            }
            return Err(e.into());
        }
    };
    // one write-lock acquisition per drain cycle: batch-granular snapshots
    let mut ix = shared.index.write().unwrap();
    for batch in batches {
        let batch = batch?;
        for rec in batch.records() {
            let (_a, _s, m) = core::tail::apply_batch(&mut ix, rec);
            if m > max_usn {
                max_usn = m;
            }
        }
    }
    drop(ix);
    *shared.usn.write().unwrap() = max_usn;
    Ok(max_usn)
}

pub fn run(volspec: &str) -> Result<()> {
    eprintln!("[daemon] opening volume {}...", volspec);
    let vol = ntfs_io::Volume::open(volspec)?;
    let guid = ntfs_io::volume_guid(volspec)?;
    eprintln!("[daemon] cold scanning (one-time cost)...");
    let scan = core::scan::scan_volume(&vol, *guid.as_bytes())?;
    let scan_usn = scan.outcome.watermark.usn;
    eprintln!(
        "[daemon] scan done: {} records, replaying journal from {:#x}...",
        scan.outcome.in_use, scan_usn
    );

    let test: Vec<u16> = (b'a'..=b'z').map(|c| c as u16).collect();
    let folded = scan.upcase.upcase_units(&test);
    let ascii_fastpath = folded.iter().zip(b'A'..=b'Z').all(|(f, c)| *f == c as u16);

    let token = gen_token();
    let journal = ntfs_io::UsnJournal::query(&vol)?;
    let shared = Arc::new(Shared {
        index: RwLock::new(scan.index),
        upcase: scan.upcase,
        usn: RwLock::new(scan_usn),
        journal_id: journal.usn_journal_id,
        health: RwLock::new("resyncing"),
        token: token.clone(),
        ascii_fastpath,
    });

    // cold/hot handoff: replay everything since pre-scan watermark
    let cur = drain_journal(&vol, &shared, scan_usn)?;
    eprintln!("[daemon] caught up to usn {:#x}", cur);
    *shared.health.write().unwrap() = "ready";

    // tail thread: poll-drain loop, 150ms batching cadence
    {
        let shared = Arc::clone(&shared);
        let vol_path = volspec.to_string();
        std::thread::spawn(move || {
            let vol = match ntfs_io::Volume::open(&vol_path) {
                Ok(v) => v,
                Err(_) => return,
            };
            loop {
                std::thread::sleep(std::time::Duration::from_millis(150));
                let from = *shared.usn.read().unwrap();
                let _ = drain_journal(&vol, &shared, from);
            }
        });
    }

    // service socket
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let state = serde_json::json!({
        "port": port,
        "token": token,
        "volume": volspec,
        "pid": std::process::id(),
        "version": 1,
    });
    let sf = state_file(volspec)?;
    std::fs::write(&sf, serde_json::to_string_pretty(&state)?)?;
    eprintln!("[daemon] ready on 127.0.0.1:{} state={}", port, sf.display());

    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            let _ = serve_conn(stream, shared);
        });
    }
    Ok(())
}

fn serve_conn(stream: TcpStream, shared: Arc<Shared>) -> Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let resp = handle_request(&line, &shared);
        line.clear();
        writer.write_all(resp.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    Ok(())
}

fn handle_request(line: &str, shared: &Arc<Shared>) -> String {
    let req: serde_json::Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return err_json("bad_json", &format!("{}", e)),
    };
    if req.get("token").and_then(|t| t.as_str()) != Some(shared.token.as_str()) {
        return err_json("unauthorized", "bad token");
    }
    match req.get("op").and_then(|o| o.as_str()) {
        Some("find") => {
            let pattern = req.get("pattern").and_then(|p| p.as_str()).unwrap_or("");
            let limit = req.get("limit").and_then(|l| l.as_u64()).unwrap_or(100) as usize;
            let ix = shared.index.read().unwrap();
            let upcase = |u: &[u16]| shared.upcase.upcase_units(u);
            let sub: Vec<u16> = pattern
                .encode_utf16()
                .map(|u| if u >= 'a' as u16 && u <= 'z' as u16 { u - 32 } else { u })
                .collect();
            let q = Query {
                name_substring: if pattern.is_empty() { None } else { Some(sub) },
                files: true,
                dirs: true,
                ..Default::default()
            };
            let t0 = std::time::Instant::now();
            let (hits, total) = ix.find_fast(&q, &upcase, shared.ascii_fastpath, limit);
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let usn = *shared.usn.read().unwrap();
            let health = *shared.health.read().unwrap();
            let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
            serde_json::json!({
                "ok": true,
                "total_matches": total,
                "returned": paths.len(),
                "hits": paths,
                "watermark": { "journal_id": shared.journal_id, "usn": usn },
                "health": health,
                "query_ms": elapsed_ms,
            })
            .to_string()
        }
        Some("checkpoint") => {
            let usn = *shared.usn.read().unwrap();
            serde_json::json!({
                "ok": true,
                "watermark": { "journal_id": shared.journal_id, "usn": usn },
                "health": *shared.health.read().unwrap(),
            })
            .to_string()
        }
        Some("since") => handle_since(&req, shared),
        Some("ping") => serde_json::json!({"ok": true}).to_string(),
        _ => err_json("unknown_op", "op must be find|since|checkpoint|ping"),
    }
}

/// since: read the journal forward from a watermark and merge raw noise
/// into semantic changes. The journal itself is the event store — no
/// history need be kept in the index. Bounded by journal retention; a
/// position older than the journal's oldest record is a hard error, never
/// a silent empty answer.
fn handle_since(req: &serde_json::Value, shared: &Arc<Shared>) -> String {
    let Some(from_usn) = req.get("usn").and_then(|u| u.as_i64()) else {
        return err_json("bad_args", "since requires integer usn");
    };
    let volspec = req.get("vol").and_then(|v| v.as_str()).unwrap_or("C");
    let vol = match ntfs_io::Volume::open(volspec) {
        Ok(v) => v,
        Err(e) => return err_json("vol_open", &format!("{}", e)),
    };
    let jid = shared.journal_id;
    let opts = ntfs_io::ReadUsnOptions::immediate(from_usn, 0xFFFF_FFFF, jid);
    let batches = match ntfs_io::UsnJournal::read_batches_with_options(&vol, opts) {
        Ok(b) => b,
        Err(e) => {
            let msg = format!("{}", e);
            if msg.contains("1181") || msg.to_lowercase().contains("deleted") {
                return err_json(
                    "journal_wrapped",
                    "the requested position is older than journal retention; re-checkpoint",
                );
            }
            return err_json("journal_read", &msg);
        }
    };
    let ix = shared.index.read().unwrap();
    let mut raw: Vec<core::merge::RawEvent> = Vec::new();
    let mut max_usn = from_usn;
    let cap = 200_000usize;
    'outer: for batch in batches {
        let Ok(batch) = batch else { break };
        for rec in batch.records() {
            for parsed in ntfs_parse::usn::iterate_records(rec).flatten() {
                if raw.len() >= cap {
                    break 'outer;
                }
                let usn = parsed.usn().unwrap_or(0);
                let reason = parsed.reason().unwrap_or(0);
                if usn <= 0 {
                    continue;
                }
                if usn > max_usn {
                    max_usn = usn;
                }
                let frn = parsed.file_id128().map(|f| f.low_u64()).unwrap_or(0);
                let parent_frn = parsed.parent_file_id128().map(|f| f.low_u64()).unwrap_or(0);
                let name = parsed.file_name().unwrap_or("").to_string();
                let parent_slot = core::index::frn_slot(parent_frn);
                let parent_path = ix
                    .path_of(parent_slot, 0)
                    .unwrap_or_else(|| "\\".to_string());
                raw.push(core::merge::RawEvent {
                    usn,
                    frn,
                    kind: core::tail::classify(reason),
                    name,
                    parent_path,
                });
            }
        }
    }
    drop(ix);
    let merged = core::merge::merge_events(&raw);
    let events: Vec<serde_json::Value> = merged
        .iter()
        .take(1000)
        .map(|ev| {
            let (kind, extra) = match &ev.change {
                core::merge::SemanticChange::Created { path_hint } => {
                    ("created", serde_json::json!({"path": path_hint}))
                }
                core::merge::SemanticChange::Modified { path_hint } => {
                    ("modified", serde_json::json!({"path": path_hint}))
                }
                core::merge::SemanticChange::Deleted { path_hint } => {
                    ("deleted", serde_json::json!({"path": path_hint}))
                }
                core::merge::SemanticChange::Renamed { from, to } => {
                    ("renamed", serde_json::json!({"from": from, "to": to}))
                }
                core::merge::SemanticChange::Replaced { path_hint } => {
                    ("replaced", serde_json::json!({"path": path_hint}))
                }
            };
            let mut v = serde_json::json!({
                "kind": kind,
                "frn": ev.frn,
                "first_usn": ev.first_usn,
                "last_usn": ev.last_usn,
            });
            if let (Some(obj), Some(x)) = (v.as_object_mut(), extra.as_object()) {
                for (k, val) in x {
                    obj.insert(k.clone(), val.clone());
                }
            }
            v
        })
        .collect();
    serde_json::json!({
        "ok": true,
        "raw_events": raw.len(),
        "semantic_events": merged.len(),
        "returned": events.len(),
        "events": events,
        "watermark": { "journal_id": jid, "usn": max_usn },
        "health": *shared.health.read().unwrap(),
    })
    .to_string()
}

fn err_json(code: &str, msg: &str) -> String {
    serde_json::json!({"ok": false, "error": {"code": code, "message": msg}}).to_string()
}

/// client side: send one request to a running daemon
pub fn call_daemon(volspec: &str, mut req: serde_json::Value) -> Option<serde_json::Value> {
    let sf = state_file(volspec).ok()?;
    let state: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(sf).ok()?).ok()?;
    let port = state.get("port")?.as_u64()? as u16;
    let token = state.get("token")?.as_str()?;
    req.as_object_mut()?
        .insert("token".to_string(), serde_json::json!(token));
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .ok()?;
    use std::io::Write as _;
    writeln!(stream, "{}", req).ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// client side: query a running daemon, or None if not reachable/state missing
pub fn query_daemon(volspec: &str, pattern: &str, limit: usize) -> Option<serde_json::Value> {
    call_daemon(
        volspec,
        serde_json::json!({"op": "find", "pattern": pattern, "limit": limit}),
    )
}

use anyhow::{Context, Result};
use anything_core::index::Index;
use anything_core::query::Query;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, RwLock};

pub struct Shared {
    pub index: RwLock<Index>,
    pub upcase: anything_ntfs_parse::UpCaseTable,
    pub usn: RwLock<i64>,
    pub journal_id: u64,
    pub health: RwLock<&'static str>,
    pub skipped: RwLock<u64>,
    pub token: String,
    pub ascii_fastpath: bool,
}

fn state_dir() -> Result<std::path::PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .context("LOCALAPPDATA unset")?;
    let dir = base.join("anything");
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

fn drain_journal(
    vol: &anything_ntfs_io::Volume,
    shared: &Arc<Shared>,
    from_usn: i64,
) -> Result<i64> {
    let journal = anything_ntfs_io::UsnJournal::query(vol)?;
    if journal.next_usn <= from_usn {
        return Ok(from_usn);
    }
    let opts =
        anything_ntfs_io::ReadUsnOptions::immediate(from_usn, 0xFFFF_FFFF, journal.usn_journal_id);
    let mut max_usn = from_usn;
    let batches = match anything_ntfs_io::UsnJournal::read_batches_with_options(vol, opts) {
        Ok(b) => b,
        Err(e) => {
            if is_journal_wrap(&e) {
                *shared.health.write().unwrap() = "journal_wrapped";
            }
            return Err(e.into());
        }
    };
    let mut ix = shared.index.write().unwrap();
    for batch in batches {
        let batch = match batch {
            Ok(b) => b,
            Err(e) => {
                if is_journal_wrap(&e) {
                    *shared.health.write().unwrap() = "journal_wrapped";
                }
                return Err(e.into());
            }
        };
        for rec in batch.records() {
            let (_a, s, m) = anything_core::tail::apply_batch(&mut ix, rec);
            if s > 0 {
                *shared.skipped.write().unwrap() += s as u64;
            }
            if m > max_usn {
                max_usn = m;
            }
        }
    }
    drop(ix);
    *shared.usn.write().unwrap() = max_usn;
    Ok(max_usn)
}

fn write_scanning_state(volspec: &str) {
    if let Ok(sf) = state_file(volspec) {
        let state = serde_json::json!({
            "pid": std::process::id(),
        });
        let _ = std::fs::write(
            &sf,
            serde_json::to_string_pretty(&state).unwrap_or_default(),
        );
    }
}

pub fn run(volspec: &str) -> Result<()> {
    write_scanning_state(volspec);
    let vol = anything_ntfs_io::Volume::open(volspec)?;
    let guid = anything_ntfs_io::volume_guid(volspec)?;
    let scan = anything_core::scan::scan_volume(&vol, *guid.as_bytes())?;
    let scan_usn = scan.outcome.watermark.usn;

    let test: Vec<u16> = (b'a'..=b'z').map(|c| c as u16).collect();
    let folded = scan.upcase.upcase_units(&test);
    let ascii_fastpath = folded.iter().zip(b'A'..=b'Z').all(|(f, c)| *f == c as u16);

    let token = gen_token();
    let journal = anything_ntfs_io::UsnJournal::query(&vol)?;
    let shared = Arc::new(Shared {
        index: RwLock::new(scan.index),
        upcase: scan.upcase,
        usn: RwLock::new(scan_usn),
        journal_id: journal.usn_journal_id,
        health: RwLock::new("resyncing"),
        skipped: RwLock::new(0),
        token: token.clone(),
        ascii_fastpath,
    });

    drain_journal(&vol, &shared, scan_usn)?;
    *shared.health.write().unwrap() = "ready";

    {
        let shared = Arc::clone(&shared);
        let vol_path = volspec.to_string();
        std::thread::spawn(move || {
            let vol = match anything_ntfs_io::Volume::open(&vol_path) {
                Ok(v) => v,
                Err(_) => {
                    *shared.health.write().unwrap() = "stale";
                    return;
                }
            };
            loop {
                std::thread::sleep(std::time::Duration::from_millis(150));
                let from = *shared.usn.read().unwrap();
                match drain_journal(&vol, &shared, from) {
                    Ok(_) => {
                        if *shared.health.read().unwrap() == "stale" {
                            *shared.health.write().unwrap() = "ready";
                        }
                    }
                    Err(_) => {
                        if *shared.health.read().unwrap() == "ready" {
                            *shared.health.write().unwrap() = "stale";
                        }
                    }
                }
            }
        });
    }

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let state = serde_json::json!({
        "port": port,
        "token": token,
        "pid": std::process::id(),
    });
    let sf = state_file(volspec)?;
    std::fs::write(&sf, serde_json::to_string_pretty(&state)?)?;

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
        Err(e) => return err_json_with("bad_json", serde_json::json!({"column": e.column()})),
    };
    if req.get("token").and_then(|t| t.as_str()) != Some(shared.token.as_str()) {
        return err_json("unauthorized");
    }
    match req.get("op").and_then(|o| o.as_str()) {
        Some("find") => {
            fn parse_globs(req: &serde_json::Value, key: &str) -> Result<Option<Vec<String>>, ()> {
                match req.get(key) {
                    None | Some(serde_json::Value::Null) => Ok(None),
                    Some(serde_json::Value::String(s)) => Ok(Some(vec![s.clone()])),
                    Some(serde_json::Value::Array(items))
                        if !items.is_empty() && items.iter().all(|i| i.is_string()) =>
                    {
                        Ok(Some(
                            items
                                .iter()
                                .map(|i| i.as_str().unwrap().to_string())
                                .collect(),
                        ))
                    }
                    _ => Err(()),
                }
            }
            let bad_patterns = || {
                err_json_with(
                    "bad_args",
                    serde_json::json!({
                        "op": "find",
                        "arg": "pattern",
                        "expected": "string or array of strings; or glob/iglob groups",
                    }),
                )
            };
            let pattern = match parse_globs(&req, "pattern") {
                Ok(v) => v,
                Err(()) => return bad_patterns(),
            };
            let group_g = match parse_globs(&req, "glob") {
                Ok(v) => v,
                Err(()) => return bad_patterns(),
            };
            let group_i = match parse_globs(&req, "iglob") {
                Ok(v) => v,
                Err(()) => return bad_patterns(),
            };
            let grouped = group_g.is_some() || group_i.is_some();
            if grouped && pattern.is_some() {
                return err_json_with(
                    "bad_args",
                    serde_json::json!({
                        "op": "find",
                        "arg": "pattern",
                        "expected": "pattern/case_sensitive cannot be combined with glob/iglob",
                    }),
                );
            }
            let case_insensitive = !req
                .get("case_sensitive")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let (globs, iglobs) = if grouped {
                (group_g.unwrap_or_default(), group_i.unwrap_or_default())
            } else if let Some(patterns) = pattern {
                if case_insensitive {
                    (Vec::new(), patterns)
                } else {
                    (patterns, Vec::new())
                }
            } else {
                return bad_patterns();
            };
            let limit = req.get("limit").and_then(|l| l.as_u64()).unwrap_or(100) as usize;
            let ix = shared.index.read().unwrap();
            let upcase = |u: &[u16]| shared.upcase.upcase_units(u);
            let q = Query {
                files: true,
                dirs: true,
                ..Default::default()
            };
            let t0 = std::time::Instant::now();
            let (hits, total) = match ix.find_override(
                &globs,
                &iglobs,
                &q,
                &upcase,
                shared.ascii_fastpath,
                limit,
            ) {
                Ok(result) => result,
                Err(detail) => {
                    return err_json_with(
                        "bad_args",
                        serde_json::json!({
                            "op": "find",
                            "arg": "pattern",
                            "expected": "ripgrep --iglob patterns",
                            "detail": detail,
                        }),
                    );
                }
            };
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let usn = *shared.usn.read().unwrap();
            let health = *shared.health.read().unwrap();
            let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
            serde_json::json!({
                "ok": true,
                "total_matches": total,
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
                "skipped": *shared.skipped.read().unwrap(),
            })
            .to_string()
        }
        Some("since") => handle_since(&req, shared),
        Some("ping") => serde_json::json!({"ok": true}).to_string(),
        _ => err_json("unknown_op"),
    }
}

fn handle_since(req: &serde_json::Value, shared: &Arc<Shared>) -> String {
    let Some(from_usn) = req.get("usn").and_then(|u| u.as_i64()) else {
        return err_json_with(
            "bad_args",
            serde_json::json!({"op": "since", "arg": "usn", "expected": "integer"}),
        );
    };
    let volspec = req.get("vol").and_then(|v| v.as_str()).unwrap_or("C");
    let vol = match anything_ntfs_io::Volume::open(volspec) {
        Ok(v) => v,
        Err(e) => return err_json_with("vol_open", os_error_fields(&e)),
    };
    let jid = shared.journal_id;
    let opts = anything_ntfs_io::ReadUsnOptions::immediate(from_usn, 0xFFFF_FFFF, jid);
    let batches = match anything_ntfs_io::UsnJournal::read_batches_with_options(&vol, opts) {
        Ok(b) => b,
        Err(e) => {
            if is_journal_wrap(&e) {
                return err_json("journal_wrapped");
            }
            return err_json_with("journal_read", os_error_fields(&e));
        }
    };
    let ix = shared.index.read().unwrap();
    let mut raw: Vec<anything_core::merge::RawEvent> = Vec::new();
    let mut skipped = 0u64;
    let mut max_usn = from_usn;
    let cap = 200_000usize;
    'outer: for batch in batches {
        let batch = match batch {
            Ok(b) => b,
            Err(e) => {
                if is_journal_wrap(&e) {
                    return err_json("journal_wrapped");
                }
                return err_json_with("journal_read", os_error_fields(&e));
            }
        };
        for rec in batch.records() {
            for parsed in anything_ntfs_parse::usn::iterate_records(rec).flatten() {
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
                let (Some(frn128), Some(parent128), Some(name)) = (
                    parsed.file_id128(),
                    parsed.parent_file_id128(),
                    parsed.file_name(),
                ) else {
                    skipped += 1;
                    continue;
                };
                let frn = frn128.low_u64();
                let parent_frn = parent128.low_u64();
                let name = name.to_string();
                let parent_slot = anything_core::index::frn_slot(parent_frn);
                let parent_path = ix
                    .path_of(parent_slot, 0)
                    .unwrap_or_else(|| "\\".to_string());
                raw.push(anything_core::merge::RawEvent {
                    usn,
                    frn,
                    kind: anything_core::tail::classify(reason),
                    name,
                    parent_path,
                });
            }
        }
    }
    drop(ix);
    let merged = anything_core::merge::merge_events(&raw);
    let events: Vec<serde_json::Value> = merged
        .iter()
        .take(1000)
        .map(|ev| {
            let (kind, extra) = match &ev.change {
                anything_core::merge::SemanticChange::Created { path_hint } => {
                    ("created", serde_json::json!({"path": path_hint}))
                }
                anything_core::merge::SemanticChange::Modified { path_hint } => {
                    ("modified", serde_json::json!({"path": path_hint}))
                }
                anything_core::merge::SemanticChange::Deleted { path_hint } => {
                    ("deleted", serde_json::json!({"path": path_hint}))
                }
                anything_core::merge::SemanticChange::Renamed { from, to } => {
                    ("renamed", serde_json::json!({"from": from, "to": to}))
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
    let merged_truncated = merged.len() > events.len();
    let raw_truncated = raw.len() >= cap;
    let truncated = merged_truncated || raw_truncated;
    let watermark_usn = if merged_truncated {
        merged[events.len()].first_usn
    } else if raw_truncated {
        merged.last().map(|e| e.first_usn).unwrap_or(max_usn)
    } else {
        max_usn
    };
    serde_json::json!({
        "ok": true,
        "raw_events": raw.len(),
        "semantic_events": merged.len(),
        "skipped": skipped,
        "truncated": truncated,
        "events": events,
        "watermark": { "journal_id": jid, "usn": watermark_usn },
        "health": *shared.health.read().unwrap(),
    })
    .to_string()
}

fn err_json(code: &str) -> String {
    serde_json::json!({"ok": false, "error": {"code": code}}).to_string()
}

fn err_json_with(code: &str, extra: serde_json::Value) -> String {
    let mut err = serde_json::json!({"code": code});
    if let (Some(obj), Some(x)) = (err.as_object_mut(), extra.as_object()) {
        for (k, v) in x {
            obj.insert(k.clone(), v.clone());
        }
    }
    serde_json::json!({"ok": false, "error": err}).to_string()
}

const ERROR_JOURNAL_ENTRY_DELETED: u32 = 1181;

fn is_journal_wrap(e: &anything_ntfs_io::Error) -> bool {
    matches!(e, anything_ntfs_io::Error::Os(os) if os.code == ERROR_JOURNAL_ENTRY_DELETED)
}

fn io_error_kind(e: &anything_ntfs_io::Error) -> &'static str {
    use anything_ntfs_io::Error as E;
    match e {
        E::Os(_) => "os",
        E::InvalidVolumePath(_) => "invalid_volume_path",
        E::InvalidGuid(_) => "invalid_guid",
        E::InvalidInput { .. } => "invalid_input",
        E::BufferTooLarge { .. } => "buffer_too_large",
        E::TruncatedOutput { .. } => "truncated_output",
        E::MalformedOutput { .. } => "malformed_output",
        E::NoProgress { .. } => "no_progress",
        E::LockPoisoned => "lock_poisoned",
    }
}

fn os_error_fields(e: &anything_ntfs_io::Error) -> serde_json::Value {
    match e {
        anything_ntfs_io::Error::Os(os) => {
            serde_json::json!({"operation": os.operation, "os_error": os.code})
        }
        other => serde_json::json!({"kind": io_error_kind(other)}),
    }
}

pub fn call_daemon(
    volspec: &str,
    mut req: serde_json::Value,
) -> std::result::Result<serde_json::Value, &'static str> {
    let sf = state_file(volspec).map_err(|_| "state_path")?;
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sf).map_err(|_| "state_read")?)
            .map_err(|_| "state_parse")?;
    let port = state
        .get("port")
        .and_then(|p| p.as_u64())
        .ok_or("state_incomplete")? as u16;
    let token = state
        .get("token")
        .and_then(|t| t.as_str())
        .ok_or("state_incomplete")?;
    req.as_object_mut()
        .ok_or("bad_request")?
        .insert("token".to_string(), serde_json::json!(token));
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|_| "connect")?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .map_err(|_| "connect")?;
    use std::io::Write as _;
    writeln!(stream, "{}", req).map_err(|_| "write")?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|_| "read")?;
    serde_json::from_str(&line).map_err(|_| "response_parse")
}

pub fn query_daemon(
    volspec: &str,
    globs: &[String],
    iglobs: &[String],
    limit: usize,
) -> std::result::Result<serde_json::Value, &'static str> {
    call_daemon(
        volspec,
        serde_json::json!({
            "op": "find",
            "glob": globs,
            "iglob": iglobs,
            "limit": limit,
        }),
    )
}

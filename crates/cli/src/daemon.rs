use anyhow::{Context, Result};
use anything_core::find::{
    parse_find_type, parse_mtime_spec, parse_size_spec, FindPredicates, Fnmatch,
};
use anything_core::index::Index;
use anything_core::query::{Query, SearchRoot};
use anything_ntfs_io::{UsnJournal, UsnJournalData, Volume};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

pub struct Shared {
    state: RwLock<Snapshot>,
    metadata_gate: RwLock<()>,
    token: String,
    volume: String,
}

struct Snapshot {
    index: Index,
    upcase: anything_ntfs_parse::UpCaseTable,
    ascii_fastpath: bool,
    usn: i64,
    journal_id: u64,
    health: &'static str,
    skipped: u64,
    lag_bytes: i64,
    metrics: Metrics,
}

#[derive(Clone, Copy, Default)]
struct Metrics {
    wraps: u64,
    rebuilds: u64,
    rebuild_errors: u64,
    last_rebuild_ms: Option<u64>,
}

fn unavailable(health: &str) -> String {
    serde_json::json!({"ok": false, "health": health, "error": {"code": "index_unavailable"}})
        .to_string()
}

#[derive(Clone, Debug, Default)]
pub struct FindArgs {
    pub name: Vec<String>,
    pub iname: Vec<String>,
    pub path: Vec<String>,
    pub ipath: Vec<String>,
    pub type_: Option<String>,
    pub size: Option<String>,
    pub mtime: Option<String>,
    pub maxdepth: Option<usize>,
}

impl FindArgs {
    pub fn is_empty(&self) -> bool {
        self.name.is_empty()
            && self.iname.is_empty()
            && self.path.is_empty()
            && self.ipath.is_empty()
            && self.type_.is_none()
            && self.size.is_none()
            && self.mtime.is_none()
            && self.maxdepth.is_none()
    }

    pub fn compile(&self) -> std::result::Result<FindPredicates, (&'static str, String)> {
        let mut out = FindPredicates::default();
        out.names
            .extend(self.name.iter().map(|p| Fnmatch::new(p, false)));
        out.names
            .extend(self.iname.iter().map(|p| Fnmatch::new(p, true)));
        out.paths
            .extend(self.path.iter().map(|p| Fnmatch::new(p, false)));
        out.paths
            .extend(self.ipath.iter().map(|p| Fnmatch::new(p, true)));
        if let Some(value) = &self.type_ {
            out.file_type = Some(parse_find_type(value).map_err(|e| ("type", e))?);
        }
        if let Some(value) = &self.size {
            out.size = Some(parse_size_spec(value).map_err(|e| ("size", e))?);
        }
        if let Some(value) = &self.mtime {
            out.mtime = Some(parse_mtime_spec(value).map_err(|e| ("mtime", e))?);
        }
        out.maxdepth = self.maxdepth;
        Ok(out)
    }

    pub fn put_json(&self, req: &mut serde_json::Value) {
        if !self.name.is_empty() {
            req["name"] = serde_json::json!(self.name);
        }
        if !self.iname.is_empty() {
            req["iname"] = serde_json::json!(self.iname);
        }
        if !self.path.is_empty() {
            req["path"] = serde_json::json!(self.path);
        }
        if !self.ipath.is_empty() {
            req["ipath"] = serde_json::json!(self.ipath);
        }
        if let Some(value) = &self.type_ {
            req["type"] = serde_json::json!(value);
        }
        if let Some(value) = &self.size {
            req["size"] = serde_json::json!(value);
        }
        if let Some(value) = &self.mtime {
            req["mtime"] = serde_json::json!(value);
        }
        if let Some(value) = self.maxdepth {
            req["maxdepth"] = serde_json::json!(value);
        }
    }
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

enum Drain {
    Current,
    Wrapped,
}

fn cursor_expired(journal: &UsnJournalData, id: u64, from: i64) -> bool {
    id != journal.usn_journal_id
        || from < journal.first_usn.max(journal.lowest_valid_usn)
        || from > journal.next_usn
}

fn drain_journal(
    vol: &Volume,
    state: &RwLock<Snapshot>,
    volume: &str,
    metadata_gate: &RwLock<()>,
) -> Result<Drain> {
    use std::os::windows::fs::MetadataExt;
    let journal = UsnJournal::query(vol)?;
    let (from, id) = {
        let s = state.read().unwrap();
        (s.usn, s.journal_id)
    };
    let lag = journal.next_usn.saturating_sub(from).max(0);
    state.write().unwrap().lag_bytes = lag;
    if cursor_expired(&journal, id, from) {
        return Ok(Drain::Wrapped);
    }
    if from == journal.next_usn {
        return Ok(Drain::Current);
    }

    let opts = anything_ntfs_io::ReadUsnOptions::immediate(from, u32::MAX, id);
    let mut pending = Vec::new();
    let mut next = from;
    for batch in UsnJournal::read_batches_with_options(vol, opts)? {
        let batch = batch?;
        let cursor = batch.continuation_usn();
        anyhow::ensure!(cursor > next, "journal stopped before its sampled end");
        next = cursor;
        pending.push(batch);
        if next >= journal.next_usn {
            break;
        }
    }
    let _gate = metadata_gate.write().unwrap();
    let mut s = state.write().unwrap();
    let mut hydrate = Vec::new();
    for batch in pending {
        for rec in batch.records() {
            let (_, skipped, _, ids) = anything_core::tail::apply_batch(&mut s.index, rec);
            s.skipped += skipped as u64;
            hydrate.extend(ids);
        }
    }
    s.usn = next;
    drop(s);
    hydrate.sort_unstable();
    hydrate.dedup();
    for chunk in hydrate.chunks(1024) {
        let s = state.read().unwrap();
        let paths: Vec<_> = chunk
            .iter()
            .filter_map(|&frn| {
                let slot = s.index.lookup_frn(frn)?;
                Some((frn, s.index.path_of(slot, 0)?))
            })
            .collect();
        drop(s);
        let updates: Vec<_> = paths
            .into_iter()
            .filter_map(|(frn, path)| {
                let host = format!("\\\\?\\{}:{}", volume, path);
                Some((frn, std::fs::symlink_metadata(host).ok()?))
            })
            .collect();
        let mut s = state.write().unwrap();
        for (frn, md) in updates {
            s.index.hydrate_metadata(
                frn,
                md.file_size(),
                md.creation_time() as i64,
                md.last_write_time() as i64,
                md.file_attributes(),
            );
        }
    }
    Ok(Drain::Current)
}

fn catch_up(
    vol: &Volume,
    state: &RwLock<Snapshot>,
    volume: &str,
    gate: &RwLock<()>,
) -> Result<Drain> {
    match drain_journal(vol, state, volume, gate) {
        Err(e) if e.downcast_ref().is_some_and(is_journal_wrap) => Ok(Drain::Wrapped),
        result => result,
    }
}

fn scan_volume(vol: &Volume, volume: &str) -> Result<Snapshot> {
    let guid = anything_ntfs_io::volume_guid(volume)?;
    let scan = anything_core::scan::scan_volume(vol, *guid.as_bytes())?;
    let test: Vec<u16> = (b'a'..=b'z').map(u16::from).collect();
    let folded = scan.upcase.upcase_units(&test);
    Ok(Snapshot {
        index: scan.index,
        upcase: scan.upcase,
        ascii_fastpath: folded.iter().zip(b'A'..=b'Z').all(|(f, c)| *f == c as u16),
        usn: scan.outcome.watermark.usn,
        journal_id: scan.outcome.watermark.journal_id,
        health: "resyncing",
        skipped: 0,
        lag_bytes: 0,
        metrics: Metrics::default(),
    })
}

fn rebuild(vol: &Volume, shared: &Shared) {
    let start = Instant::now();
    let mut delay = Duration::from_millis(250);
    loop {
        let result = scan_volume(vol, &shared.volume).and_then(|fresh| {
            let candidate = RwLock::new(fresh);
            let outcome = catch_up(vol, &candidate, &shared.volume, &RwLock::new(()))?;
            Ok((outcome, candidate.into_inner().unwrap()))
        });
        match result {
            Ok((Drain::Current, mut fresh)) => {
                let mut old = shared.state.write().unwrap();
                fresh.metrics = old.metrics;
                fresh.metrics.rebuilds += 1;
                fresh.metrics.last_rebuild_ms = Some(start.elapsed().as_millis() as u64);
                fresh.health = "ready";
                std::mem::swap(&mut *old, &mut fresh);
                return;
            }
            Ok((Drain::Wrapped, _)) => shared.state.write().unwrap().metrics.wraps += 1,
            Err(e) => {
                shared.state.write().unwrap().metrics.rebuild_errors += 1;
                eprintln!("rebuild failed: {e:#}");
            }
        }
        std::thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_secs(5));
    }
}

fn refresh(vol: &Volume, shared: &Shared) {
    match catch_up(vol, &shared.state, &shared.volume, &shared.metadata_gate) {
        Ok(Drain::Current) => shared.state.write().unwrap().health = "ready",
        Ok(Drain::Wrapped) => {
            let mut s = shared.state.write().unwrap();
            s.metrics.wraps += 1;
            s.health = "resyncing";
            drop(s);
            rebuild(vol, shared);
        }
        Err(e) => {
            shared.state.write().unwrap().health = "stale";
            eprintln!("journal read failed: {e:#}");
        }
    }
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
    let token = gen_token();
    let shared = Arc::new(Shared {
        state: RwLock::new(scan_volume(&vol, volspec)?),
        metadata_gate: RwLock::new(()),
        token: token.clone(),
        volume: volspec.trim_end_matches(':').to_uppercase(),
    });
    {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || loop {
            match Volume::open(&shared.volume) {
                Ok(vol) => loop {
                    refresh(&vol, &shared);
                    std::thread::sleep(Duration::from_millis(150));
                },
                Err(_) => {
                    shared.state.write().unwrap().health = "stale";
                    std::thread::sleep(Duration::from_secs(1));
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
    // Loopback throughput doubles with large socket buffers (measured
    // 849 -> 1713 MB/s at 4MB): the default window forces a round trip
    // every 64KB on multi-hundred-megabyte hit streams.
    let sock = socket2::SockRef::from(&stream);
    let _ = sock.set_send_buffer_size(4 << 20);
    let _ = sock.set_recv_buffer_size(4 << 20);
    let _ = sock.set_nodelay(true);
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let wants_stream = serde_json::from_str::<serde_json::Value>(&line)
            .ok()
            .and_then(|v| v.get("stream").and_then(|s| s.as_bool()))
            .unwrap_or(false);
        let resp = if wants_stream {
            handle_request(&line, &shared, Some(&mut writer))
        } else {
            handle_request(&line, &shared, None)
        };
        line.clear();
        let wt = std::time::Instant::now();
        writer.write_all(&resp)?;
        writer.flush()?;
        if std::env::var_os("ANYTHING_PHASE_TIMING").is_some() && resp.len() > 1_000_000 {
            eprintln!("daemon: write_all={:?}", wt.elapsed());
        }
    }
    Ok(())
}

fn handle_request(
    line: &str,
    shared: &Arc<Shared>,
    stream_writer: Option<&mut TcpStream>,
) -> Vec<u8> {
    fn framed(resp: String) -> Vec<u8> {
        let mut out = resp.into_bytes();
        out.push(b'\n');
        out
    }
    let req: serde_json::Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return framed(err_json_with("bad_json", serde_json::json!({"column": e.column()}))),
    };
    if req.get("token").and_then(|t| t.as_str()) != Some(shared.token.as_str()) {
        return framed(err_json("unauthorized"));
    }
    match req.get("op").and_then(|o| o.as_str()) {
        Some("find") => {
            fn parse_strings(
                req: &serde_json::Value,
                key: &str,
            ) -> Result<Option<Vec<String>>, ()> {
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
            fn parse_scalar(req: &serde_json::Value, key: &str) -> Result<Option<String>, ()> {
                match req.get(key) {
                    None | Some(serde_json::Value::Null) => Ok(None),
                    Some(serde_json::Value::String(s)) => Ok(Some(s.clone())),
                    Some(serde_json::Value::Number(n)) if n.is_u64() || n.is_i64() => {
                        Ok(Some(n.to_string()))
                    }
                    _ => Err(()),
                }
            }
            fn parse_roots(req: &serde_json::Value) -> Result<Vec<SearchRoot>, ()> {
                match req.get("roots") {
                    None | Some(serde_json::Value::Null) => Ok(Vec::new()),
                    Some(serde_json::Value::Array(items)) if !items.is_empty() => {
                        let mut roots = Vec::with_capacity(items.len());
                        for item in items {
                            let Some(obj) = item.as_object() else {
                                return Err(());
                            };
                            let Some(canonical) = obj.get("canonical").and_then(|v| v.as_str())
                            else {
                                return Err(());
                            };
                            let display = obj
                                .get("display")
                                .and_then(|v| v.as_str())
                                .unwrap_or(canonical);
                            let is_dir =
                                obj.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(true);
                            roots.push(SearchRoot {
                                canonical: canonical.to_string(),
                                display: display.to_string(),
                                is_dir,
                            });
                        }
                        Ok(roots)
                    }
                    _ => Err(()),
                }
            }
            let bad_arg = |arg: &str, expected: &str| {
                err_json_with(
                    "bad_args",
                    serde_json::json!({
                        "op": "find",
                        "arg": arg,
                        "expected": expected,
                    }),
                )
            };
            let bad_patterns = || {
                bad_arg(
                    "pattern",
                    "string or array of strings; glob/iglob groups; or GNU find predicates",
                )
            };
            let pattern = match parse_strings(&req, "pattern") {
                Ok(v) => v,
                Err(()) => return framed(bad_patterns()),
            };
            let group_g = match parse_strings(&req, "glob") {
                Ok(v) => v,
                Err(()) => return framed(bad_patterns()),
            };
            let group_i = match parse_strings(&req, "iglob") {
                Ok(v) => v,
                Err(()) => return framed(bad_patterns()),
            };
            let roots = match parse_roots(&req) {
                Ok(roots) => roots,
                Err(()) => {
                    return framed(bad_arg(
                        "roots",
                        "non-empty array of {canonical, display, is_dir} objects",
                    ))
                }
            };
            let mut find_args = FindArgs::default();
            for (key, target) in [
                ("name", &mut find_args.name),
                ("iname", &mut find_args.iname),
                ("path", &mut find_args.path),
                ("ipath", &mut find_args.ipath),
            ] {
                *target = match parse_strings(&req, key) {
                    Ok(Some(values)) => values,
                    Ok(None) => Vec::new(),
                    Err(()) => return framed(bad_arg(key, "string or array of strings")),
                };
            }
            for (key, target) in [
                ("type", &mut find_args.type_),
                ("size", &mut find_args.size),
                ("mtime", &mut find_args.mtime),
            ] {
                *target = match parse_scalar(&req, key) {
                    Ok(value) => value,
                    Err(()) => return framed(bad_arg(key, "string")),
                };
            }
            find_args.maxdepth = match req.get("maxdepth") {
                None | Some(serde_json::Value::Null) => None,
                Some(value) => match value.as_u64() {
                    Some(depth) => Some(depth as usize),
                    None => return framed(bad_arg("maxdepth", "integer>=0")),
                },
            };
            let predicates = match find_args.compile() {
                Ok(predicates) => predicates,
                Err((arg, detail)) => {
                    return framed(err_json_with(
                        "bad_args",
                        serde_json::json!({
                            "op": "find",
                            "arg": arg,
                            "expected": "GNU find predicate syntax",
                            "detail": detail,
                        }),
                    ));
                }
            };
            let grouped = group_g.is_some() || group_i.is_some();
            if grouped && pattern.is_some() {
                return framed(err_json_with(
                    "bad_args",
                    serde_json::json!({
                        "op": "find",
                        "arg": "pattern",
                        "expected": "pattern/case_sensitive cannot be combined with glob/iglob",
                    }),
                ));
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
            } else if find_args.is_empty() && roots.is_empty() {
                return framed(bad_patterns());
            } else {
                (Vec::new(), Vec::new())
            };
            let limit = req.get("limit").and_then(|l| l.as_u64()).unwrap_or(100) as usize;
            let gate = (find_args.size.is_some() || find_args.mtime.is_some())
                .then(|| shared.metadata_gate.read().unwrap());
            let snapshot = shared.state.read().unwrap();
            drop(gate);
            if snapshot.health != "ready" {
                return framed(unavailable(snapshot.health));
            }
            let ix = &snapshot.index;
            let upcase = |u: &[u16]| snapshot.upcase.upcase_units(u);
            let rg_filters = req
                .get("rg_filters")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let present_mode = match req.get("present").and_then(|v| v.as_str()) {
                Some("rg") => Some(anything_core::query::PresentMode::Rg),
                Some("find") => Some(anything_core::query::PresentMode::Find),
                _ => None,
            };
            let q = Query {
                roots,
                files: true,
                dirs: true,
                rg_filters,
                volume: Some(shared.volume.clone()),
                present_mode,
                ..Default::default()
            };
            let t0 = std::time::Instant::now();
            if let Some(writer) = stream_writer {
                let usn = snapshot.usn;
                let health = snapshot.health;
                let meta = serde_json::json!({
                    "ok": true,
                    "stream": 1,
                    "watermark": { "journal_id": snapshot.journal_id, "usn": usn },
                    "health": health,
                })
                .to_string();
                if writer.write_all(meta.as_bytes()).is_err()
                    || writer.write_all(b"\n").is_err()
                {
                    return Vec::new();
                }
                let mut write_failed = false;
                let mut hits_bytes = 0usize;
                let mut write_ns = 0u128;
                let phase = std::env::var_os("ANYTHING_PHASE_TIMING").is_some();
                // Decouple transport from compute: the coordinator thread
                // would otherwise serialize TCP backpressure into the query
                // engine, so writes could never overlap with the scan and
                // materialize work happening on the workers. A bounded
                // channel keeps catastrophic backpressure intact (a stalled
                // client still throttles production) while absorbing the
                // transient burst imbalance in the common case.
                let writer_pair = writer.try_clone().ok().map(|mut ws| {
                    let (wtx, wrx) =
                        std::sync::mpsc::sync_channel::<Vec<u8>>(32);
                    let handle = std::thread::spawn(move || {
                        let mut ok = true;
                        while let Ok(chunk) = wrx.recv() {
                            let len = (chunk.len() as u32).to_le_bytes();
                            if ws.write_all(&len).is_err()
                                || ws.write_all(&chunk).is_err()
                            {
                                ok = false;
                                while wrx.recv().is_ok() {}
                                break;
                            }
                        }
                        ok
                    });
                    (wtx, handle)
                });
                let result = {
                    let mut sink = |chunk: &[u8]| {
                        if write_failed {
                            return;
                        }
                        if chunk.is_empty() {
                            return;
                        }
                        let tw = std::time::Instant::now();
                        let failed = match &writer_pair {
                            Some((wtx, _)) => wtx.send(chunk.to_vec()).is_err(),
                            None => {
                                let len = (chunk.len() as u32).to_le_bytes();
                                writer.write_all(&len).is_err()
                                    || writer.write_all(chunk).is_err()
                            }
                        };
                        write_ns += tw.elapsed().as_nanos();
                        if failed {
                            write_failed = true;
                            return;
                        }
                        hits_bytes += chunk.len();
                    };
                    ix.find_with_predicates_streaming(
                        &globs,
                        &iglobs,
                        &predicates,
                        &q,
                        &upcase,
                        snapshot.ascii_fastpath,
                        limit,
                        &mut sink,
                    )
                };
                let total = match result {
                    Ok(total) => total,
                    Err(_) => 0,
                };
                // Drain the writer thread: close the channel, then wait for
                // the transport to flush whatever the engine outran. The join
                // time is the honest write-block cost of the query — it is
                // exactly the overlap the decoupling failed to hide.
                if let Some((wtx, handle)) = writer_pair {
                    drop(wtx);
                    let tj = std::time::Instant::now();
                    let thread_ok = handle.join().unwrap_or(false);
                    write_ns += tj.elapsed().as_nanos();
                    if !thread_ok {
                        write_failed = true;
                    }
                }
                if write_failed {
                    return Vec::new();
                }
                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                let (input_ns, scan_ns, mat_ns, input_len) =
                    anything_core::query::take_last_phases();
                let trailer = serde_json::json!({
                    "total_matches": total,
                    "hits_bytes": hits_bytes,
                    "query_ms": elapsed_ms,
                    "write_block_ms": write_ns as f64 / 1e6,
                    "input_ms": input_ns as f64 / 1e6,
                    "scan_ms": scan_ns as f64 / 1e6,
                    "mat_ms": mat_ns as f64 / 1e6,
                    "input_len": input_len,
                })
                .to_string();
                let mut tail = Vec::with_capacity(4 + trailer.len() + 1);
                tail.extend_from_slice(&0u32.to_le_bytes());
                tail.extend_from_slice(trailer.as_bytes());
                tail.push(b'\n');
                if std::env::var_os("ANYTHING_PHASE_TIMING").is_some()
                    && hits_bytes > 1_000_000
                {
                    eprintln!(
                        "daemon: stream engine+write={elapsed_ms:.1}ms write_block={:.1}ms bytes={hits_bytes}",
                        write_ns as f64 / 1e6
                    );
                }
                return tail;
            }
            let (blob, total) = match ix.find_with_predicates_blob(
                &globs,
                &iglobs,
                &predicates,
                &q,
                &upcase,
                snapshot.ascii_fastpath,
                limit,
            ) {
                Ok(result) => result,
                Err(detail) => {
                    return framed(err_json_with(
                        "bad_args",
                        serde_json::json!({
                            "op": "find",
                            "arg": "pattern",
                            "expected": "ripgrep --iglob patterns",
                            "detail": detail,
                        }),
                    ));
                }
            };
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let usn = snapshot.usn;
            let health = snapshot.health;
            // Hits travel as a NUL-delimited binary block after the metadata
            // line, never inside the JSON tree. NUL cannot appear in an NTFS
            // name, so the framing needs no escaping and neither side pays
            // per-hit JSON string construction or parsing. `hits_bytes` is
            // the exact byte length of the block because the connection is
            // kept alive for further requests.
            let meta = serde_json::json!({
                "ok": true,
                "total_matches": total,
                "hits_bytes": blob.len(),
                "watermark": { "journal_id": snapshot.journal_id, "usn": usn },
                "health": health,
                "query_ms": elapsed_ms,
            })
            .to_string();
            let meta_bytes = meta.into_bytes();
            let mut out = Vec::with_capacity(meta_bytes.len() + 1 + blob.len());
            out.extend_from_slice(&meta_bytes);
            out.push(b'\n');
            out.extend_from_slice(&blob);
            return out;
        }
        Some("checkpoint") => {
            let snapshot = shared.state.read().unwrap();
            let mut body = serde_json::json!({
                "ok": snapshot.health == "ready",
                "watermark": { "journal_id": snapshot.journal_id, "usn": snapshot.usn },
                "health": snapshot.health,
                "skipped": snapshot.skipped,
                "last_poll_lag_bytes": snapshot.lag_bytes,
                "wraps": snapshot.metrics.wraps,
                "rebuilds": snapshot.metrics.rebuilds,
                "rebuild_errors": snapshot.metrics.rebuild_errors,
                "last_rebuild_ms": snapshot.metrics.last_rebuild_ms,
            });
            if snapshot.health != "ready" {
                body["error"] = serde_json::json!({"code": "index_unavailable"});
            }
            let body = body.to_string();
            framed(body)
        }
        Some("stats") => {
            let snapshot = shared.state.read().unwrap();
            let ix = &snapshot.index;
            let breakdown = ix.memory_breakdown();
            let mut map = serde_json::Map::new();
            let mut total = 0usize;
            for (name, bytes) in breakdown {
                total += bytes;
                map.insert(name.to_string(), serde_json::json!(bytes));
            }
            let (live, dense_len, dense_cap, free_pending, slot_map_len) = ix.dense_stats();
            map.insert("live_nodes".to_string(), serde_json::json!(live));
            map.insert("dense_len".to_string(), serde_json::json!(dense_len));
            map.insert("dense_capacity".to_string(), serde_json::json!(dense_cap));
            map.insert("free_pending".to_string(), serde_json::json!(free_pending));
            map.insert("slot_map_len".to_string(), serde_json::json!(slot_map_len));
            // Self private bytes via psapi: the fragmentation verdict is
            // private_bytes versus the structural sum, not either alone.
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
            let (private_bytes, ws_bytes) = unsafe {
                let mut c: Counters = std::mem::zeroed();
                c.cb = std::mem::size_of::<Counters>() as u32;
                if GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) != 0 {
                    (c.pagefile as u64, c.ws as u64)
                } else {
                    (0, 0)
                }
            };
            let body = serde_json::json!({
                "ok": true,
                "breakdown": serde_json::Value::Object(map),
                "structural_total": total,
                "private_bytes": private_bytes,
                "working_set": ws_bytes,
            })
            .to_string();
            framed(body)
        }
        Some("since") => framed(handle_since(&req, shared)),
        Some("ping") => framed(serde_json::json!({"ok": true}).to_string()),
        _ => framed(err_json("unknown_op")),
    }
}

fn handle_since(req: &serde_json::Value, shared: &Arc<Shared>) -> String {
    let Some(from_usn) = req.get("usn").and_then(|u| u.as_i64()) else {
        return err_json_with(
            "bad_args",
            serde_json::json!({"op": "since", "arg": "usn", "expected": "integer"}),
        );
    };
;
    let snapshot = shared.state.read().unwrap();
    if snapshot.health != "ready" {
        return unavailable(snapshot.health);
    }
    let jid = snapshot.journal_id;
    let health = snapshot.health;
    let vol = match Volume::open(&shared.volume) {
        Ok(v) => v,
        Err(e) => return err_json_with("vol_open", os_error_fields(&e)),
    };
    match UsnJournal::query(&vol) {
        Ok(journal) if cursor_expired(&journal, jid, from_usn) => return err_json("journal_wrapped"),
        Err(e) => return err_json_with("journal_read", os_error_fields(&e)),
        Ok(_) => {}
    }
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
    let ix = &snapshot.index;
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
                let parent_path = ix
                    .lookup_frn(parent_frn)
                    .and_then(|slot| ix.path_of(slot, 0))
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
    drop(snapshot);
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
        "health": health,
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

/// Daemon response: the small JSON metadata header plus the hits decoded
/// from the NUL-delimited binary block that follows it. Hits never enter a
/// serde JSON tree on either side of the wire.
pub struct DaemonResponse {
    pub meta: serde_json::Value,
    /// Raw NUL-delimited hit bytes exactly as received off the wire.
    blob: Vec<u8>,
    /// (start, len) of each hit within `blob`.
    spans: Vec<(u32, u32)>,
}

impl DaemonResponse {
    pub fn get(&self, key: &str) -> Option<&serde_json::Value> {
        self.meta.get(key)
    }

    pub fn hit_count(&self) -> usize {
        self.spans.len()
    }

    pub fn hit_bytes(&self, i: usize) -> &[u8] {
        let (start, len) = self.spans[i];
        &self.blob[start as usize..(start + len) as usize]
    }

    pub fn hit(&self, i: usize) -> &str {
        let bytes = self.hit_bytes(i);
        debug_assert!(std::str::from_utf8(bytes).is_ok());
        // Every hit originates as a Rust `String` inside the daemon - the
        // interner stores names as valid UTF-8 by Rust's own type invariant -
        // and NUL cannot appear inside a UTF-8 multibyte sequence, so each
        // NUL-delimited piece reproduces one of those original strings
        // exactly. The unchecked conversion restates that invariant; the
        // debug assertion above validates it in debug builds.
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }

    pub fn hits(&self) -> impl Iterator<Item = &str> {
        (0..self.spans.len()).map(move |i| self.hit(i))
    }
}

pub fn call_daemon(
    volspec: &str,
    mut req: serde_json::Value,
) -> std::result::Result<DaemonResponse, &'static str> {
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
    {
        let sock = socket2::SockRef::from(&stream);
        let _ = sock.set_send_buffer_size(4 << 20);
        let _ = sock.set_recv_buffer_size(4 << 20);
        let _ = sock.set_nodelay(true);
    }
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .map_err(|_| "connect")?;
    use std::io::Write as _;
    writeln!(stream, "{}", req).map_err(|_| "write")?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|_| "read")?;
    let meta: serde_json::Value = serde_json::from_str(&line).map_err(|_| "response_parse")?;
    let hits_bytes = meta
        .get("hits_bytes")
        .and_then(|h| h.as_u64())
        .unwrap_or(0) as usize;
    let mut blob = Vec::new();
    let mut spans = Vec::new();
    if hits_bytes > 0 {
        use std::io::Read as _;
        let tr = std::time::Instant::now();
        blob = vec![0u8; hits_bytes];
        reader.read_exact(&mut blob).map_err(|_| "read")?;
        if std::env::var_os("ANYTHING_CLI_TIMING").is_some() {
            eprintln!("cli: blob_read={:?} bytes={}", tr.elapsed(), hits_bytes);
        }
        let mut start = 0usize;
        for (i, b) in blob.iter().enumerate() {
            if *b == 0 && i > start {
                spans.push((start as u32, (i - start) as u32));
            }
            if *b == 0 {
                start = i + 1;
            }
        }
    }
    Ok(DaemonResponse { meta, blob, spans })
}

pub fn query_daemon(
    volspec: &str,
    globs: &[String],
    iglobs: &[String],
    limit: usize,
) -> std::result::Result<DaemonResponse, &'static str> {
    query_daemon_with_find(volspec, globs, iglobs, &FindArgs::default(), limit)
}

fn find_request(
    globs: &[String],
    iglobs: &[String],
    find_args: &FindArgs,
    limit: usize,
) -> serde_json::Value {
    find_request_with_roots(globs, iglobs, find_args, &[], limit, false)
}

fn find_request_with_roots(
    globs: &[String],
    iglobs: &[String],
    find_args: &FindArgs,
    roots: &[SearchRoot],
    limit: usize,
    rg_filters: bool,
) -> serde_json::Value {
    let mut req = serde_json::json!({
        "op": "find",
        "limit": limit,
        "rg_filters": rg_filters,
    });
    if !globs.is_empty() {
        req["glob"] = serde_json::json!(globs);
    }
    if !iglobs.is_empty() {
        req["iglob"] = serde_json::json!(iglobs);
    }
    if !roots.is_empty() {
        req["roots"] = serde_json::json!(roots
            .iter()
            .map(|root| serde_json::json!({
                "canonical": root.canonical,
                "display": root.display,
                "is_dir": root.is_dir,
            }))
            .collect::<Vec<_>>());
    }
    find_args.put_json(&mut req);
    req
}

pub fn query_daemon_with_find(
    volspec: &str,
    globs: &[String],
    iglobs: &[String],
    find_args: &FindArgs,
    limit: usize,
) -> std::result::Result<DaemonResponse, &'static str> {
    call_daemon(volspec, find_request(globs, iglobs, find_args, limit))
}

/// Streaming consumption of the NUL-framed hit blob: bytes are read as
/// they arrive and each completed hit is passed to `on_hit` immediately,
/// so presentation and printing overlap the transfer instead of waiting
/// for the full blob. The wire format is unchanged — hits_bytes still
/// frames the stream exactly — because hit bytes are position-independent.
/// Returns the metadata line. Used by the plain CLI print path; structured
/// consumers keep the buffered variant.
pub fn query_daemon_scoped_streaming(
    volspec: &str,
    globs: &[String],
    iglobs: &[String],
    find_args: &FindArgs,
    roots: &[SearchRoot],
    limit: usize,
    rg_filters: bool,
    on_frame: &mut dyn FnMut(&mut [u8]),
) -> std::result::Result<serde_json::Value, &'static str> {
    let mut req = find_request_with_roots(globs, iglobs, find_args, roots, limit, rg_filters);
    req["present"] = serde_json::json!(if rg_filters { "rg" } else { "find" });
    req["stream"] = serde_json::json!(true);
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
    {
        let sock = socket2::SockRef::from(&stream);
        let _ = sock.set_send_buffer_size(4 << 20);
        let _ = sock.set_recv_buffer_size(4 << 20);
        let _ = sock.set_nodelay(true);
    }
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .map_err(|_| "connect")?;
    use std::io::Write as _;
    writeln!(stream, "{}", req).map_err(|_| "write")?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|_| "read")?;
    let meta: serde_json::Value = serde_json::from_str(&line).map_err(|_| "response_parse")?;
    let mut meta = meta;
    let streaming = meta.get("stream").is_some();
    use std::io::Read as _;
    if streaming {
        loop {
            let mut len_buf = [0u8; 4];
            reader.read_exact(&mut len_buf).map_err(|_| "read")?;
            let len = u32::from_le_bytes(len_buf) as usize;
            if len == 0 {
                break;
            }
            let mut taken = reader.by_ref().take(len as u64);
            let mut buf = Vec::with_capacity(len);
            let got = taken.read_to_end(&mut buf).map_err(|_| "read")?;
            if got != len {
                return Err("read");
            }
            // Frame-level delivery: hits inside the frame are NUL-separated
            // presentation bytes, and the consumer's newline conversion is a
            // position-independent byte substitution — no per-hit splitting,
            // copying, or scanning needed anywhere in the pipeline.
            on_frame(&mut buf);
        }
        let mut trailer = String::new();
        reader.read_line(&mut trailer).map_err(|_| "read")?;
        if let Ok(trailer_json) = serde_json::from_str::<serde_json::Value>(&trailer) {
            if let (Some(dst), Some(src)) = (meta.as_object_mut(), trailer_json.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }
        return Ok(meta);
    }
    let hits_bytes = meta
        .get("hits_bytes")
        .and_then(|h| h.as_u64())
        .unwrap_or(0) as usize;
    if hits_bytes > 0 {
        let mut chunk = vec![0u8; 1 << 20];
        let mut remaining = hits_bytes;
        while remaining > 0 {
            let want = remaining.min(chunk.len());
            let n = reader.read(&mut chunk[..want]).map_err(|_| "read")?;
            if n == 0 {
                return Err("read");
            }
            remaining -= n;
            on_frame(&mut chunk[..n]);
        }
    }
    Ok(meta)
}

pub fn query_daemon_scoped(
    volspec: &str,
    globs: &[String],
        iglobs: &[String],
    find_args: &FindArgs,
    roots: &[SearchRoot],
    limit: usize,
    rg_filters: bool,
) -> std::result::Result<DaemonResponse, &'static str> {
    call_daemon(
        volspec,
        find_request_with_roots(globs, iglobs, find_args, roots, limit, rg_filters),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use anything_core::index::RecordData;

    fn mkfrn(slot: u64, sequence: u16) -> u64 {
        slot | ((sequence as u64) << 48)
    }

    fn utf16(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn record(is_dir: bool, parent: u64, name: &str) -> RecordData {
        RecordData {
            is_dir,
            names: vec![(mkfrn(parent, 1), utf16(name), 1)],
            ..Default::default()
        }
    }

    fn test_upcase() -> anything_ntfs_parse::UpCaseTable {
        let mut bytes = Vec::with_capacity(anything_ntfs_parse::UPCASE_BYTE_LEN);
        for unit in 0..=u16::MAX {
            let mapped = if (b'a' as u16..=b'z' as u16).contains(&unit) {
                unit - 32
            } else {
                unit
            };
            bytes.extend_from_slice(&mapped.to_le_bytes());
        }
        anything_ntfs_parse::UpCaseTable::parse(&bytes).expect("upcase")
    }

    fn test_shared() -> Arc<Shared> {
        let mut ix = Index::new(0);
        ix.upsert_record(mkfrn(5, 5), &record(true, 5, "."));
        ix.upsert_record(mkfrn(6, 1), &record(true, 5, "Dev"));
        ix.upsert_record(mkfrn(7, 1), &record(true, 6, "src"));
        ix.upsert_record(mkfrn(8, 1), &record(false, 7, "main.rs"));
        let mut small = record(false, 7, "small.bin");
        small.size = 513;
        ix.upsert_record(mkfrn(9, 1), &small);
        Arc::new(Shared {
            state: RwLock::new(Snapshot {
                index: ix,
                upcase: test_upcase(),
                usn: 0,
                journal_id: 1,
                health: "ready",
                skipped: 0,
                ascii_fastpath: true,
                lag_bytes: 0,
                metrics: Metrics::default(),
            }),
            metadata_gate: RwLock::new(()),
            token: "t".to_string(),
            volume: "C".to_string(),
        })
    }

    fn request(shared: &Arc<Shared>, value: serde_json::Value) -> serde_json::Value {
        let mut value = value;
        value["token"] = serde_json::json!("t");
        let raw = handle_request(&value.to_string(), shared, None);
        let newline = raw
            .iter()
            .position(|b| *b == b'\n')
            .expect("header newline");
        let mut meta: serde_json::Value =
            serde_json::from_slice(&raw[..newline]).expect("response json");
        let hits_bytes = meta
            .get("hits_bytes")
            .and_then(|h| h.as_u64())
            .unwrap_or(0) as usize;
        let blob = &raw[newline + 1..];
        assert_eq!(blob.len(), hits_bytes, "framing length must be exact");
        let hits: Vec<serde_json::Value> = blob
            .split(|b| *b == 0)
            .filter(|piece| !piece.is_empty())
            .map(|piece| serde_json::json!(String::from_utf8_lossy(piece).into_owned()))
            .collect();
        meta["hits"] = serde_json::json!(hits);
        meta
    }

    #[test]
    fn expired_cursors_require_rebuilding_even_at_zero_lag() {
        let mut journal = UsnJournalData {
            usn_journal_id: 1,
            first_usn: 10,
            lowest_valid_usn: 5,
            next_usn: 20,
            max_usn: i64::MAX,
            maximum_size: 1024,
            allocation_delta: 256,
            min_supported_major_version: None,
            max_supported_major_version: None,
            flags: None,
            range_track_chunk_size: None,
            range_track_file_size_threshold: None,
            bytes_returned: 0,
        };
        assert!(cursor_expired(&journal, 1, 0));
        assert!(!cursor_expired(&journal, 1, 10));
        assert!(!cursor_expired(&journal, 1, 20));
        assert!(cursor_expired(&journal, 2, 20));
        assert!(cursor_expired(&journal, 1, 21));
        journal.lowest_valid_usn = 12;
        assert!(cursor_expired(&journal, 1, 11));
    }

    #[test]
    fn unhealthy_index_rejects_queries_and_reports_recovery() {
        let shared = test_shared();
        for health in ["stale", "resyncing"] {
            shared.state.write().unwrap().health = health;
            for op in ["find", "checkpoint", "since"] {
                let resp = request(
                    &shared,
                    serde_json::json!({"op": op, "name": "*", "usn": 0}),
                );
                assert_eq!(resp["ok"], false);
                assert_eq!(resp["error"]["code"], "index_unavailable");
                assert_eq!(resp["health"], health);
                assert_eq!(resp["hits"], serde_json::json!([]));
            }
        }
    }

    #[test]
    fn find_predicates_do_not_require_rg_patterns() {
        let shared = test_shared();
        let resp = request(
            &shared,
            serde_json::json!({"op": "find", "name": "*.bin", "type": "f", "size": "2"}),
        );
        assert_eq!(resp["ok"], true, "{resp}");
        assert_eq!(resp["total_matches"], 1, "{resp}");
        assert_eq!(resp["hits"][0], r"\Dev\src\small.bin", "{resp}");
    }

    #[test]
    fn find_predicates_compose_with_rg_groups() {
        let shared = test_shared();
        let resp = request(
            &shared,
            serde_json::json!({"op": "find", "iglob": "*.rs", "name": "main.*"}),
        );
        assert_eq!(resp["ok"], true, "{resp}");
        assert_eq!(resp["total_matches"], 1, "{resp}");
        assert_eq!(resp["hits"][0], r"\Dev\src\main.rs", "{resp}");
    }

    #[test]
    fn invalid_find_predicate_is_structured_bad_args() {
        let shared = test_shared();
        let resp = request(&shared, serde_json::json!({"op": "find", "size": "12x"}));
        assert_eq!(resp["ok"], false, "{resp}");
        assert_eq!(resp["error"]["code"], "bad_args", "{resp}");
        assert_eq!(resp["error"]["arg"], "size", "{resp}");
    }

    #[test]
    fn roots_scope_find_and_make_predicateless_queries_valid() {
        let shared = test_shared();
        let roots = serde_json::json!([{"canonical": r"\Dev", "display": ".", "is_dir": true}]);
        let resp = request(&shared, serde_json::json!({"op": "find", "roots": roots}));
        assert_eq!(resp["ok"], true, "{resp}");
        assert_eq!(resp["total_matches"], 4, "{resp}");

        let roots = serde_json::json!([{"canonical": r"\Dev", "display": ".", "is_dir": true}]);
        let resp = request(
            &shared,
            serde_json::json!({"op": "find", "roots": roots, "maxdepth": 1}),
        );
        assert_eq!(resp["ok"], true, "{resp}");
        assert_eq!(resp["total_matches"], 2, "{resp}");

        let roots = serde_json::json!([{"canonical": r"\Dev", "display": ".", "is_dir": true}]);
        let resp = request(
            &shared,
            serde_json::json!({"op": "find", "roots": roots, "path": "./src/main.rs"}),
        );
        assert_eq!(resp["ok"], true, "{resp}");
        assert_eq!(resp["total_matches"], 1, "{resp}");
        assert_eq!(resp["hits"][0], r"\Dev\src\main.rs", "{resp}");
    }

    #[test]
    fn client_requests_omit_empty_glob_groups() {
        let shared = test_shared();
        let mut find_args = FindArgs::default();
        find_args.name.push("*.bin".to_string());
        find_args.type_ = Some("f".to_string());
        let resp = request(&shared, find_request(&[], &[], &find_args, 100));
        assert_eq!(resp["ok"], true, "{resp}");
        assert_eq!(resp["hits"][0], r"\Dev\src\small.bin", "{resp}");

        let resp = request(
            &shared,
            find_request(&[], &["*.rs".to_string()], &FindArgs::default(), 100),
        );
        assert_eq!(resp["ok"], true, "{resp}");
        assert_eq!(resp["hits"][0], r"\Dev\src\main.rs", "{resp}");
    }
}

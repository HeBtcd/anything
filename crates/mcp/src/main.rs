use anything_core::query::SearchRoot;
use anything_core::roots::{resolve_search_root, rewrite_rg_glob, windows_absolute_path};
use anything_mcp::{
    error_frame, initialize_result, parse_line, result_frame, tool_result_error, tool_result_text,
    Incoming,
};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;

fn volume_key(vol: &str) -> String {
    vol.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

fn state_file(vol: &str) -> Option<std::path::PathBuf> {
    let key = volume_key(vol);
    if key.is_empty() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from)?;
    Some(base.join("anything").join(format!("daemon-{}.json", key)))
}

fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::OpenProcess;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        CloseHandle(h);
        true
    }
}

fn anything_exe() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("anythingd.exe"))
}

fn try_bootstrap(vol: &str) -> &'static str {
    let task = format!("anything-daemon-{}", volume_key(vol));
    let via_task = std::process::Command::new("schtasks.exe")
        .args(["/run", "/tn", &task])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if via_task {
        return "task";
    }
    if let Some(exe) = anything_exe() {
        let spawned = std::process::Command::new(exe)
            .args(["--vol", vol])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if spawned.is_ok() {
            return "spawn";
        }
    }
    "none"
}

fn daemon_error(vol: &str, phase: &str) -> String {
    let state = state_file(vol).and_then(|p| std::fs::read_to_string(p).ok());
    let pid = state
        .as_deref()
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .and_then(|v| v.get("pid").and_then(|p| p.as_u64()))
        .map(|p| p as u32);
    let booted = state
        .as_deref()
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .map(|v| v.get("port").is_some() && v.get("token").is_some())
        .unwrap_or(false);
    let alive = pid.map(pid_alive).unwrap_or(false);
    let status = if alive && booted {
        "daemon_unresponsive"
    } else if alive {
        "daemon_starting"
    } else {
        let via = try_bootstrap(vol);
        if via == "none" {
            "daemon_unavailable"
        } else {
            "daemon_bootstrapped"
        }
    };
    json!({
        "error": status,
        "volume": vol,
        "phase": phase,
    })
    .to_string()
}

fn connect_daemon(vol: &str, mut req: Value) -> Result<Value, String> {
    let path = state_file(vol).ok_or_else(|| "state_path".to_string())?;
    let text = std::fs::read_to_string(path).map_err(|_| "state_read".to_string())?;
    let state: Value = serde_json::from_str(&text).map_err(|_| "state_parse".to_string())?;
    let port = state
        .get("port")
        .and_then(|p| p.as_u64())
        .ok_or_else(|| "state_incomplete".to_string())? as u16;
    let token = state
        .get("token")
        .and_then(|t| t.as_str())
        .ok_or_else(|| "state_incomplete".to_string())?;
    req["token"] = json!(token);
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|_| "connect".to_string())?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .map_err(|_| "connect".to_string())?;
    writeln!(stream, "{}", req).map_err(|_| "write".to_string())?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|_| "read".to_string())?;
    let mut meta: Value = serde_json::from_str(&line).map_err(|_| "response_parse".to_string())?;
    // Hits arrive as a NUL-delimited binary block after the metadata line;
    // re-inject them so downstream code sees the same shape as before.
    let hits_bytes = meta
        .get("hits_bytes")
        .and_then(|h| h.as_u64())
        .unwrap_or(0) as usize;
    if hits_bytes > 0 {
        use std::io::Read as _;
        let mut blob = vec![0u8; hits_bytes];
        reader
            .read_exact(&mut blob)
            .map_err(|_| "read".to_string())?;
        let hits: Vec<Value> = blob
            .split(|b| *b == 0)
            .filter(|piece| !piece.is_empty())
            .map(|piece| json!(String::from_utf8_lossy(piece).into_owned()))
            .collect();
        meta["hits"] = json!(hits);
    }
    Ok(meta)
}

fn call_daemon(vol: &str, req: Value) -> Result<Value, String> {
    match connect_daemon(vol, req.clone()) {
        Ok(v) => Ok(v),
        Err(phase) => Err(daemon_error(vol, &phase)),
    }
}

fn bad_args(tool: &str, arg: &str, expected: &str) -> Value {
    json!({"error": "bad_args", "tool": tool, "arg": arg, "expected": expected})
}

fn opt_strings(args: &Value, key: &str) -> Result<Option<Vec<String>>, ()> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(vec![s.clone()])),
        Some(Value::Array(items)) if items.iter().all(|item| item.is_string()) => Ok(Some(
            items
                .iter()
                .map(|item| item.as_str().unwrap().to_string())
                .collect(),
        )),
        _ => Err(()),
    }
}

fn opt_scalar(args: &Value, key: &str) -> Result<Option<String>, ()> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(Value::Number(n)) if n.is_u64() || n.is_i64() => Ok(Some(n.to_string())),
        _ => Err(()),
    }
}

fn opt_u64(args: &Value, key: &str, default: u64, minimum: u64) -> Result<u64, ()> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => match value.as_u64().filter(|n| *n >= minimum) {
            Some(n) => Ok(n),
            None => Err(()),
        },
    }
}

fn normalize_volume(vol: &str) -> String {
    vol.trim_end_matches([':', '\\', '/']).to_ascii_uppercase()
}

fn looks_absolute_windows_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || text.starts_with('\\')
        || text.starts_with('/')
}

struct PreparedRoots {
    volume: String,
    roots: Vec<SearchRoot>,
    cwd: SearchRoot,
    cwd_volume: String,
}

fn roots_json(roots: &[SearchRoot]) -> Value {
    json!(roots
        .iter()
        .map(|root| json!({
            "canonical": root.canonical,
            "display": root.display,
            "is_dir": root.is_dir,
        }))
        .collect::<Vec<_>>())
}

fn prepare_roots(args: &Value, tool: &str) -> Result<PreparedRoots, Value> {
    let volume_arg = match opt_scalar(args, "volume") {
        Ok(value) => value.map(|v| normalize_volume(&v)),
        Err(()) => return Err(bad_args(tool, "volume", "string")),
    };
    let default_volume = volume_arg.clone().unwrap_or_else(|| "C".to_string());
    let cwd_input = match opt_scalar(args, "cwd") {
        Ok(value) => value,
        Err(()) => return Err(bad_args(tool, "cwd", "absolute Windows path string")),
    };
    let cwd_resolved = if let Some(cwd) = cwd_input {
        if !looks_absolute_windows_path(&cwd) {
            return Err(bad_args(
                tool,
                "cwd",
                "absolute Windows path; relative cwd is ambiguous for an MCP server",
            ));
        }
        let process_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from(r"C:\"));
        resolve_search_root(&cwd, &process_cwd)
            .map_err(|detail| json!({"error": "bad_args", "tool": tool, "arg": "cwd", "expected": "existing absolute directory", "detail": detail}))?
    } else {
        let anchor = PathBuf::from(format!(r"{}:\", default_volume));
        resolve_search_root("\\", &anchor)
            .map_err(|detail| json!({"error": "bad_args", "tool": tool, "arg": "cwd", "expected": "existing volume root", "detail": detail}))?
    };
    if !cwd_resolved.is_dir {
        return Err(bad_args(tool, "cwd", "existing directory"));
    }
    let cwd_host = PathBuf::from(windows_absolute_path(
        &cwd_resolved.volume,
        &cwd_resolved.canonical,
    ));
    let root_inputs = match opt_strings(args, "roots") {
        Ok(values) => values,
        Err(()) => return Err(bad_args(tool, "roots", "string or array of strings")),
    };
    let implicit = root_inputs.is_none();
    let root_inputs = root_inputs.unwrap_or_else(|| vec![".".to_string()]);
    if root_inputs.is_empty() {
        return Err(bad_args(
            tool,
            "roots",
            "non-empty string or array of strings",
        ));
    }
    let mut selected_volume = volume_arg;
    let mut roots = Vec::with_capacity(root_inputs.len());
    for input in root_inputs {
        let resolved = resolve_search_root(&input, &cwd_host).map_err(|detail| {
            json!({"error": "bad_args", "tool": tool, "arg": "roots", "expected": "existing file or directory path", "detail": detail})
        })?;
        if let Some(volume) = &selected_volume {
            if *volume != resolved.volume {
                return Err(json!({
                    "error": "bad_args",
                    "tool": tool,
                    "arg": "roots",
                    "expected": "all roots on one indexed volume",
                    "detail": format!("{} is on {} but {} was selected", input, resolved.volume, volume),
                }));
            }
        } else {
            selected_volume = Some(resolved.volume.clone());
        }
        roots.push(SearchRoot {
            canonical: resolved.canonical,
            display: if implicit {
                ".".to_string()
            } else {
                resolved.display
            },
            is_dir: resolved.is_dir,
        });
    }
    let volume = selected_volume.unwrap_or_else(|| cwd_resolved.volume.clone());
    Ok(PreparedRoots {
        volume,
        roots,
        cwd: SearchRoot {
            canonical: cwd_resolved.canonical,
            display: cwd_resolved.display,
            is_dir: cwd_resolved.is_dir,
        },
        cwd_volume: cwd_resolved.volume,
    })
}

fn put_find_predicates(args: &Value, req: &mut Value) -> Result<(), (&'static str, &'static str)> {
    for key in ["name", "iname", "path", "ipath"] {
        if let Some(values) =
            opt_strings(args, key).map_err(|_| (key, "string or array of strings"))?
        {
            req[key] = json!(values);
        }
    }
    for key in ["type", "size", "mtime"] {
        if let Some(value) = opt_scalar(args, key).map_err(|_| (key, "string"))? {
            req[key] = json!(value);
        }
    }
    if let Some(value) = args.get("maxdepth") {
        if value.is_null() {
            return Ok(());
        }
        let Some(depth) = value.as_u64() else {
            return Err(("maxdepth", "integer>=0"));
        };
        req["maxdepth"] = json!(depth);
    }
    Ok(())
}

fn rg_request(
    args: &Value,
    tool: &str,
    require_glob: bool,
) -> Result<(PreparedRoots, Value), Value> {
    let prepared = prepare_roots(args, tool)?;
    let glob = match opt_strings(args, "glob") {
        Ok(value) => value.unwrap_or_default(),
        Err(()) => return Err(bad_args(tool, "glob", "string or array of strings")),
    };
    let iglob = match opt_strings(args, "iglob") {
        Ok(value) => value.unwrap_or_default(),
        Err(()) => return Err(bad_args(tool, "iglob", "string or array of strings")),
    };
    if require_glob && glob.is_empty() && iglob.is_empty() {
        return Err(bad_args(
            tool,
            "glob",
            "at least one glob or iglob is required for await",
        ));
    }
    let anchored = glob
        .iter()
        .chain(iglob.iter())
        .any(|pattern| pattern.contains('/'));
    if anchored && prepared.volume != prepared.cwd_volume {
        return Err(json!({
            "error": "bad_args",
            "tool": tool,
            "arg": "glob",
            "expected": "anchored rg globs require cwd and search roots to be on the same indexed volume",
        }));
    }
    let globs: Vec<String> = glob
        .iter()
        .map(|pattern| rewrite_rg_glob(pattern, &prepared.cwd.canonical))
        .collect();
    let iglobs: Vec<String> = iglob
        .iter()
        .map(|pattern| rewrite_rg_glob(pattern, &prepared.cwd.canonical))
        .collect();
    let mut req = json!({"op": "find", "roots": roots_json(&prepared.roots), "type": "f", "rg_filters": true});
    if !globs.is_empty() {
        req["glob"] = json!(globs);
    }
    if !iglobs.is_empty() {
        req["iglob"] = json!(iglobs);
    }
    Ok((prepared, req))
}

fn transform_hits(mut response: Value, volume: &str) -> Value {
    let canonical = response
        .get("hits")
        .and_then(|hits| hits.as_array())
        .cloned()
        .unwrap_or_default();
    let os_hits: Vec<Value> = canonical
        .iter()
        .filter_map(|hit| hit.as_str())
        .map(|path| json!(windows_absolute_path(volume, path)))
        .collect();
    response["volume_hits"] = json!(canonical);
    response["hits"] = json!(os_hits);
    response
}

fn emit_response(id: &Value, response: Value, volume: Option<&str>) -> String {
    let response = if let Some(volume) = volume {
        transform_hits(response, volume)
    } else {
        response
    };
    let text = serde_json::to_string(&response).unwrap_or_else(|_| "{}".to_string());
    if response.get("ok") == Some(&json!(false)) {
        tool_result_error(id, &text)
    } else {
        tool_result_text(id, &text, response)
    }
}

fn tools_list() -> Value {
    json!({
        "tools": [
            {
                "name": "find",
                "description": "GNU-find-style search of the live NTFS index. Roots default to '.' relative to cwd; maxdepth is relative to each root; -path matching uses GNU find's presented path. This is a filename/metadata index, not a content search.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "cwd": {"type": "string", "description": "Absolute Windows working directory used to resolve relative roots. Defaults to the root of the selected volume because MCP servers have no reliable caller cwd."},
                        "roots": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}], "default": ".", "description": "GNU find starting paths. Relative paths are resolved against cwd; absolute Windows paths such as C:\\repo or C:/repo are accepted. Defaults to '.'"},
                        "name": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}], "description": "GNU find -name fnmatch pattern applied to the basename. Repeatable patterns are ANDed."},
                        "iname": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}], "description": "Case-insensitive GNU find -iname fnmatch pattern."},
                        "path": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}], "description": "GNU find -path fnmatch pattern applied to find's presented path. For root '.', use './src/*.rs'; for root 'src', use 'src/*.rs'. '*' and '?' can cross '/'; '**' has no recursive meaning."},
                        "ipath": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}], "description": "Case-insensitive GNU find -ipath fnmatch pattern."},
                        "type": {"type": "string", "enum": ["f", "d"], "description": "GNU find -type: f or d."},
                        "size": {"type": "string", "description": "GNU find -size predicate such as 1M, +512c, or -2."},
                        "mtime": {"type": "string", "description": "GNU find -mtime predicate such as 0, +7, or -1."},
                        "maxdepth": {"type": "integer", "minimum": 0, "description": "GNU find -maxdepth relative to each starting root; the root itself is depth 0."},
                        "volume": {"type": "string", "description": "Optional volume override. Normally inferred from cwd/roots."},
                        "limit": {"type": "integer", "minimum": 1, "default": 100}
                    }
                }
            },
            {
                "name": "rg",
                "description": "ripgrep-style file listing over the live NTFS index. This emulates only 'rg --files': pass glob/iglob exactly as rg -g/--iglob. It never searches file contents and positional roots are paths, not regexes.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "cwd": {"type": "string", "description": "Absolute Windows working directory. rg slash-containing globs are anchored here exactly as they are anchored to rg's invocation cwd."},
                        "roots": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}], "default": ".", "description": "rg search root paths. Defaults to '.' relative to cwd."},
                        "glob": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}], "description": "Case-sensitive rg -g glob. Basename patterns match at any depth; slash-containing patterns are anchored to cwd; prefix ! excludes. Later entries override earlier entries."},
                        "iglob": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}], "description": "Case-insensitive rg --iglob glob. The iglob group has higher precedence than glob, like ripgrep."},
                        "volume": {"type": "string", "description": "Optional volume override. Normally inferred from cwd/roots."},
                        "limit": {"type": "integer", "minimum": 1, "default": 100}
                    }
                }
            },
            {
                "name": "await",
                "description": "Wait until a file or directory matching rg --files-style glob/iglob exists in the live NTFS index, then return the matches. Times out with a structured error.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "cwd": {"type": "string"},
                        "roots": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}], "default": "."},
                        "glob": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]},
                        "iglob": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]},
                        "timeout": {"type": "integer", "minimum": 1, "default": 30, "description": "seconds"},
                        "volume": {"type": "string"},
                        "limit": {"type": "integer", "minimum": 1, "default": 10}
                    }
                }
            },
            {
                "name": "checkpoint",
                "inputSchema": {
                    "type": "object",
                    "properties": {"volume": {"type": "string", "default": "C"}}
                }
            },
            {
                "name": "since",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "usn": {"type": "integer"},
                        "volume": {"type": "string", "default": "C"}
                    },
                    "required": ["usn"]
                }
            }
        ]
    })
}

fn call_tool(id: &Value, params: &Value) -> String {
    let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match name {
        "find" => {
            let prepared = match prepare_roots(&args, "find") {
                Ok(prepared) => prepared,
                Err(error) => return tool_result_error(id, &error.to_string()),
            };
            let limit = match opt_u64(&args, "limit", 100, 1) {
                Ok(limit) => limit,
                Err(()) => {
                    return tool_result_error(
                        id,
                        &bad_args("find", "limit", "integer>=1").to_string(),
                    )
                }
            };
            let mut req =
                json!({"op": "find", "limit": limit, "roots": roots_json(&prepared.roots)});
            if let Err((arg, expected)) = put_find_predicates(&args, &mut req) {
                return tool_result_error(id, &bad_args("find", arg, expected).to_string());
            }
            match call_daemon(&prepared.volume, req) {
                Ok(response) => emit_response(id, response, Some(&prepared.volume)),
                Err(message) => tool_result_error(id, &message),
            }
        }
        "rg" => {
            let (prepared, mut req) = match rg_request(&args, "rg", false) {
                Ok(value) => value,
                Err(error) => return tool_result_error(id, &error.to_string()),
            };
            let limit = match opt_u64(&args, "limit", 100, 1) {
                Ok(limit) => limit,
                Err(()) => {
                    return tool_result_error(
                        id,
                        &bad_args("rg", "limit", "integer>=1").to_string(),
                    )
                }
            };
            req["limit"] = json!(limit);
            match call_daemon(&prepared.volume, req) {
                Ok(response) => emit_response(id, response, Some(&prepared.volume)),
                Err(message) => tool_result_error(id, &message),
            }
        }
        "await" => {
            let (prepared, mut req) = match rg_request(&args, "await", true) {
                Ok(value) => value,
                Err(error) => return tool_result_error(id, &error.to_string()),
            };
            let limit = match opt_u64(&args, "limit", 10, 1) {
                Ok(limit) => limit,
                Err(()) => {
                    return tool_result_error(
                        id,
                        &bad_args("await", "limit", "integer>=1").to_string(),
                    )
                }
            };
            let timeout = match opt_u64(&args, "timeout", 30, 1) {
                Ok(timeout) => timeout,
                Err(()) => {
                    return tool_result_error(
                        id,
                        &bad_args("await", "timeout", "integer>=1 seconds").to_string(),
                    )
                }
            };
            req["limit"] = json!(limit);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
            loop {
                match call_daemon(&prepared.volume, req.clone()) {
                    Ok(response) => {
                        let total = response
                            .get("total_matches")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        if total > 0 {
                            return emit_response(id, response, Some(&prepared.volume));
                        }
                    }
                    Err(message) => return tool_result_error(id, &message),
                }
                if std::time::Instant::now() >= deadline {
                    return tool_result_error(
                        id,
                        &json!({"error": "timeout", "tool": "await", "timeout_seconds": timeout})
                            .to_string(),
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
        "checkpoint" | "since" => {
            let volume = match opt_scalar(&args, "volume") {
                Ok(value) => normalize_volume(&value.unwrap_or_else(|| "C".to_string())),
                Err(()) => {
                    return tool_result_error(id, &bad_args(name, "volume", "string").to_string())
                }
            };
            let req = if name == "checkpoint" {
                json!({"op": "checkpoint"})
            } else {
                let Some(usn) = args.get("usn").and_then(|u| u.as_i64()) else {
                    return tool_result_error(id, &bad_args("since", "usn", "integer").to_string());
                };
                json!({"op": "since", "usn": usn, "vol": volume})
            };
            match call_daemon(&volume, req) {
                Ok(response) => emit_response(id, response, None),
                Err(message) => tool_result_error(id, &message),
            }
        }
        _ => tool_result_error(
            id,
            &json!({"error": "unknown_tool", "tool": name}).to_string(),
        ),
    }
}

fn handle_request(id: &Value, method: &str, params: &Value) -> String {
    match method {
        "initialize" => result_frame(id, initialize_result("anything", env!("CARGO_PKG_VERSION"))),
        "ping" => result_frame(id, json!({})),
        "tools/list" => result_frame(id, tools_list()),
        "tools/call" => call_tool(id, params),
        _ => error_frame(id, -32601, "method not found"),
    }
}

fn main() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let response = match parse_line(&line) {
            Incoming::Request { id, method, params } => Some(handle_request(&id, &method, &params)),
            Incoming::Notification { .. } | Incoming::Response { .. } => None,
            Incoming::Garbage => Some(error_frame(&Value::Null, -32700, "parse error")),
        };
        if let Some(response) = response {
            if writeln!(stdout, "{}", response).is_err() {
                break;
            }
            let _ = stdout.flush();
        }
    }
}

use anything_mcp::{
    error_frame, initialize_result, parse_line, result_frame, tool_result_error, tool_result_text,
    Incoming,
};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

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

fn call_daemon(vol: &str, req: Value) -> Result<Value, String> {
    match connect_daemon(vol, req.clone()) {
        Ok(v) => Ok(v),
        Err(phase) => Err(daemon_error(vol, &phase)),
    }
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
    serde_json::from_str(&line).map_err(|_| "response_parse".to_string())
}

fn tools_list() -> Value {
    json!({
        "tools": [
            {
                "name": "find",
                "description": "Find files and directories in the live NTFS index.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "pattern": {
                            "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}, "minItems": 1}],
                            "description": "One or more ripgrep --iglob patterns. Match volume-relative paths with '/' separators; '\\' is the escape character, not a separator. Later array entries override earlier ones. Without '/', match the basename at any depth. A leading '/' anchors at the volume root. A trailing '/' matches directories only. Prefix with '!' to exclude. Examples: '*.rs', '**/SKILL.md', 'Dev/src/**/Cargo.toml', ['*.rs', '!target/**']."
                        },
                        "case_sensitive": {"type": "boolean", "default": false, "description": "false matches like rg --iglob; true matches like rg -g"},
                        "glob": {
                            "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}, "minItems": 1}],
                            "description": "Case-sensitive globs, exactly like repeatable rg -g. Cannot be combined with pattern. Use with iglob for mixed queries: rg applies all -g globs first, then all --iglob globs, so the iglob group always wins on conflict."
                        },
                        "iglob": {
                            "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}, "minItems": 1}],
                            "description": "Case-insensitive globs, exactly like repeatable rg --iglob. Higher precedence than glob. Example: {glob: '*.rs', iglob: '!x.rs'} matches like rg -g '*.rs' --iglob '!x.rs'."
                        },
                        "name": {
                            "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}, "minItems": 1}],
                            "description": "GNU find -name fnmatch pattern applied to the basename. Repeatable; multiple patterns are ANDed. Unlike rg/gitignore globs: '*' and '?' can match '/', '{}' is literal, '**' has no recursive meaning, leading '!' is literal, and trailing '/' has no directory-only meaning."
                        },
                        "iname": {
                            "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}, "minItems": 1}],
                            "description": "Case-insensitive GNU find -iname fnmatch pattern. Same fnmatch language as name."
                        },
                        "path": {
                            "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}, "minItems": 1}],
                            "description": "GNU find -path fnmatch pattern applied to the volume-relative path with '/' separators and no leading slash. '*' and '?' can cross '/', '{}' is literal, and '**' is just two ordinary stars. Repeatable; multiple patterns are ANDed."
                        },
                        "ipath": {
                            "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}, "minItems": 1}],
                            "description": "Case-insensitive GNU find -ipath fnmatch pattern. Same path language as path."
                        },
                        "type": {"type": "string", "enum": ["f", "d"], "description": "GNU find -type. anything supports 'f' for files and 'd' for directories."},
                        "size": {"type": "string", "description": "GNU find -size predicate: optional '+'/'-', number, optional unit c/w/b/k/M/G. Unitless and b mean 512-byte blocks; sizes are rounded up before comparison. Examples: '1M', '+512c', '-2'."},
                        "mtime": {"type": "string", "description": "GNU find -mtime predicate: optional '+'/'-' and integer days. The age is truncated to whole 24-hour periods before comparison. Examples: '0', '+7', '-1'."},
                        "maxdepth": {"type": "integer", "minimum": 0, "description": "GNU find -maxdepth analogue. The volume root is depth 0, immediate children are depth 1."},
                        "volume": {"type": "string", "default": "C"},
                        "limit": {"type": "integer", "minimum": 1, "default": 100}
                    },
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
    let volume = match args.get("volume") {
        None => "C",
        Some(v) => match v.as_str() {
            Some(s) => s,
            None => return tool_result_error(
                id,
                &json!({"error": "bad_args", "tool": name, "arg": "volume", "expected": "string"})
                    .to_string(),
            ),
        },
    };
    let request = match name {
        "find" => {
            fn opt_globs(args: &Value, key: &str) -> Result<Option<Vec<String>>, ()> {
                match args.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::String(s)) => Ok(Some(vec![s.clone()])),
                    Some(Value::Array(items))
                        if !items.is_empty() && items.iter().all(|item| item.is_string()) =>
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
            fn opt_scalar(args: &Value, key: &str) -> Result<Option<String>, ()> {
                match args.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::String(s)) => Ok(Some(s.clone())),
                    Some(Value::Number(n)) if n.is_u64() || n.is_i64() => Ok(Some(n.to_string())),
                    _ => Err(()),
                }
            }
            let bad = |arg: &str, expected: &str| {
                tool_result_error(
                    id,
                    &json!({"error": "bad_args", "tool": "find", "arg": arg, "expected": expected})
                        .to_string(),
                )
            };
            let pattern = match opt_globs(&args, "pattern") {
                Ok(v) => v,
                Err(()) => return bad("pattern", "string or array of strings"),
            };
            let group_g = match opt_globs(&args, "glob") {
                Ok(v) => v,
                Err(()) => return bad("glob", "string or array of strings"),
            };
            let group_i = match opt_globs(&args, "iglob") {
                Ok(v) => v,
                Err(()) => return bad("iglob", "string or array of strings"),
            };
            let mut find_lists: Vec<(&str, Option<Vec<String>>)> = Vec::new();
            for key in ["name", "iname", "path", "ipath"] {
                let value = match opt_globs(&args, key) {
                    Ok(value) => value,
                    Err(()) => return bad(key, "string or array of strings"),
                };
                find_lists.push((key, value));
            }
            let mut find_scalars: Vec<(&str, Option<String>)> = Vec::new();
            for key in ["type", "size", "mtime"] {
                let value = match opt_scalar(&args, key) {
                    Ok(value) => value,
                    Err(()) => return bad(key, "string"),
                };
                find_scalars.push((key, value));
            }
            let maxdepth = match args.get("maxdepth") {
                None | Some(Value::Null) => None,
                Some(value) => match value.as_u64() {
                    Some(depth) => Some(depth),
                    None => return bad("maxdepth", "integer>=0"),
                },
            };
            let has_find_predicates = find_lists.iter().any(|(_, value)| value.is_some())
                || find_scalars.iter().any(|(_, value)| value.is_some())
                || maxdepth.is_some();
            let grouped = group_g.is_some() || group_i.is_some();
            if grouped && pattern.is_some() {
                return bad("pattern", "cannot be combined with glob/iglob");
            }
            if !grouped && pattern.is_none() && !has_find_predicates {
                return bad(
                    "pattern",
                    "string or array of strings; glob/iglob groups; or GNU find predicates",
                );
            }
            let case_sensitive = match args.get("case_sensitive") {
                None => false,
                Some(value) => match value.as_bool() {
                    Some(value) => value,
                    None => {
                        return tool_result_error(
                            id,
                            &json!({"error": "bad_args", "tool": "find", "arg": "case_sensitive", "expected": "boolean"}).to_string(),
                        );
                    }
                },
            };
            let limit = match args.get("limit") {
                None => 100,
                Some(l) => match l.as_u64().filter(|n| *n >= 1) {
                    Some(n) => n,
                    None => return tool_result_error(id, &json!({"error": "bad_args", "tool": "find", "arg": "limit", "expected": "integer>=1"}).to_string()),
                },
            };
            let mut req = if grouped {
                let mut req = json!({"op": "find", "limit": limit});
                if let Some(g) = group_g {
                    req["glob"] = json!(g);
                }
                if let Some(i) = group_i {
                    req["iglob"] = json!(i);
                }
                req
            } else if let Some(pattern) = pattern {
                json!({"op": "find", "pattern": pattern, "case_sensitive": case_sensitive, "limit": limit})
            } else {
                json!({"op": "find", "limit": limit})
            };
            for (key, value) in find_lists {
                if let Some(value) = value {
                    req[key] = json!(value);
                }
            }
            for (key, value) in find_scalars {
                if let Some(value) = value {
                    req[key] = json!(value);
                }
            }
            if let Some(depth) = maxdepth {
                req["maxdepth"] = json!(depth);
            }
            req
        }
        "checkpoint" => json!({"op": "checkpoint"}),
        "since" => {
            let Some(usn) = args.get("usn").and_then(|u| u.as_i64()) else {
                return tool_result_error(id, &json!({"error": "bad_args", "tool": "since", "arg": "usn", "expected": "integer"}).to_string());
            };
            json!({"op": "since", "usn": usn, "vol": volume})
        }
        _ => {
            return tool_result_error(
                id,
                &json!({"error": "unknown_tool", "tool": name}).to_string(),
            )
        }
    };
    match call_daemon(volume, request) {
        Ok(response) => {
            let text = serde_json::to_string(&response).unwrap_or_else(|_| "{}".to_string());
            if response.get("ok") == Some(&json!(false)) {
                tool_result_error(id, &text)
            } else {
                tool_result_text(id, &text, response)
            }
        }
        Err(message) => tool_result_error(id, &message),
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

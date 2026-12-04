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
    Some(exe.parent()?.join("anything.exe"))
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
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let spawned = std::process::Command::new(exe)
            .args(["daemon", "--vol", vol])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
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
    let alive = pid.map(pid_alive).unwrap_or(false);
    let (status, bootstrapped) = if alive {
        ("daemon_starting", false)
    } else {
        let via = try_bootstrap(vol);
        if via == "none" {
            ("daemon_unavailable", false)
        } else {
            ("daemon_bootstrapped", true)
        }
    };
    json!({
        "error": status,
        "volume": vol,
        "phase": phase,
        "bootstrapped": bootstrapped,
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
    req.as_object_mut()
        .ok_or_else(|| "internal request was not an object".to_string())?
        .insert("token".to_string(), json!(token));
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
                "description": "Find files and directories by case-folded NTFS name substring through the resident anything index daemon.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "pattern": {"type": "string"},
                        "volume": {"type": "string", "default": "C"},
                        "limit": {"type": "integer", "minimum": 1, "default": 100}
                    },
                    "required": ["pattern"]
                }
            },
            {
                "name": "checkpoint",
                "description": "Return the current NTFS USN journal watermark and index health.",
                "inputSchema": {
                    "type": "object",
                    "properties": {"volume": {"type": "string", "default": "C"}}
                }
            },
            {
                "name": "since",
                "description": "Return semantic file changes since a checkpoint USN, bounded by journal retention.",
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
    let volume = args.get("volume").and_then(|v| v.as_str()).unwrap_or("C");
    let request = match name {
        "find" => {
            let Some(pattern) = args.get("pattern").and_then(|p| p.as_str()) else {
                return tool_result_error(id, "find requires string argument pattern");
            };
            let limit = args.get("limit").and_then(|l| l.as_u64()).unwrap_or(100);
            json!({"op": "find", "pattern": pattern, "limit": limit})
        }
        "checkpoint" => json!({"op": "checkpoint"}),
        "since" => {
            let Some(usn) = args.get("usn").and_then(|u| u.as_i64()) else {
                return tool_result_error(id, "since requires integer argument usn");
            };
            json!({"op": "since", "usn": usn, "vol": volume})
        }
        _ => return tool_result_error(id, "unknown tool"),
    };
    match call_daemon(volume, request) {
        Ok(response) => {
            let text = serde_json::to_string(&response).unwrap_or_else(|_| "{}".to_string());
            tool_result_text(id, &text, response)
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
            Incoming::Garbage(_) => Some(error_frame(&Value::Null, -32700, "parse error")),
        };
        if let Some(response) = response {
            if writeln!(stdout, "{}", response).is_err() {
                break;
            }
            let _ = stdout.flush();
        }
    }
}

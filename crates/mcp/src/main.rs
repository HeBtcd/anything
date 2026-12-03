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

fn call_daemon(vol: &str, mut req: Value) -> Result<Value, String> {
    let path = state_file(vol).ok_or_else(|| "daemon state path unavailable".to_string())?;
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("daemon state unreadable: {e}"))?;
    let state: Value =
        serde_json::from_str(&text).map_err(|e| format!("daemon state invalid: {e}"))?;
    let port = state
        .get("port")
        .and_then(|p| p.as_u64())
        .ok_or_else(|| "daemon state missing port".to_string())? as u16;
    let token = state
        .get("token")
        .and_then(|t| t.as_str())
        .ok_or_else(|| "daemon state missing token".to_string())?;
    req.as_object_mut()
        .ok_or_else(|| "internal request was not an object".to_string())?
        .insert("token".to_string(), json!(token));
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .map_err(|e| format!("daemon connect failed: {e}"))?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .map_err(|e| format!("daemon timeout setup failed: {e}"))?;
    writeln!(stream, "{}", req).map_err(|e| format!("daemon write failed: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("daemon read failed: {e}"))?;
    serde_json::from_str(&line).map_err(|e| format!("daemon response invalid: {e}"))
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

use serde_json::{json, Value};

pub const PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Debug, PartialEq)]
pub enum Incoming {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: Value,
    },
    Garbage,
}

pub fn parse_line(line: &str) -> Incoming {
    let v: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return Incoming::Garbage,
    };
    let id = v.get("id").cloned();
    let method = v.get("method").and_then(|m| m.as_str());
    let params = v.get("params").cloned().unwrap_or(Value::Null);
    match (id, method) {
        (Some(id), Some(m)) if !id.is_null() => Incoming::Request {
            id,
            method: m.to_string(),
            params,
        },
        (_, Some(m)) => Incoming::Notification {
            method: m.to_string(),
            params,
        },
        (Some(id), None) => Incoming::Response { id },
        _ => Incoming::Garbage,
    }
}

pub fn result_frame(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

pub fn error_frame(id: &Value, code: i64, message: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message}
    })
    .to_string()
}

pub fn tool_result_text(id: &Value, text: &str, structured: Value) -> String {
    result_frame(
        id,
        json!({
            "content": [{"type": "text", "text": text}],
            "structuredContent": structured,
        }),
    )
}

pub fn tool_result_error(id: &Value, message: &str) -> String {
    result_frame(
        id,
        json!({
            "content": [{"type": "text", "text": message}],
            "isError": true,
        }),
    )
}

pub fn initialize_result(server_name: &str, version: &str) -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": server_name, "version": version},
        "instructions": "Filename/index search over a live NTFS index. Prefer these tools over recursive directory scans. Use find for GNU-find-style filename/metadata queries: roots default to '.' relative to cwd, maxdepth is relative to each root, and name/path use GNU fnmatch. Use rg for ripgrep-style file listing only: it emulates rg --files with glob/iglob, never content search, and positional roots are paths rather than regexes. Slash-containing rg globs are anchored to cwd; basename globs match at any depth. Use await to wait for an rg-style path to appear. Results' hits are Windows absolute paths; volume_hits are daemon-local volume paths. health other than \"ready\" means results may be stale."
    })
}

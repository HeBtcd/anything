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
        "instructions": "Filename/index search over a live NTFS index. Prefer these tools over recursive directory scans. find.pattern is one rg --iglob pattern or an ordered array of them; for exact rg semantics use glob (rg -g) and iglob (rg --iglob) groups instead, where the iglob group always wins on conflict. Use '/' separators; '\\' escapes metacharacters. Later entries override earlier ones. A leading '!' excludes. '*.rs' and 'SKILL.md' match basenames at any depth; 'Dev/src/**/*.rs' matches paths. Set case_sensitive:true for rg -g behavior. GNU find predicates name/iname/path/ipath/type/size/mtime/maxdepth are also supported and AND together; their pattern language is fnmatch, not rg glob: '*' and '?' can cross '/', '{}' is literal, and '**' is not special. health other than \"ready\" means results may be stale."
    })
}

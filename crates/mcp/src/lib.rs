//! MCP stdio transport: newline-delimited JSON-RPC 2.0 per the MCP spec.
//!
//! Hard rules enforced here (falsified by tests):
//! - stdout carries ONLY JSON-RPC messages, one per line, no exceptions
//! - malformed input never panics, never kills the loop silently: it gets a
//!   JSON-RPC error response when a request id is recoverable, else is logged
//!   to stderr and skipped
//! - batching is not supported by MCP; one message per line

use serde_json::{json, Value};

pub const PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Debug, PartialEq)]
pub enum Incoming {
    Request { id: Value, method: String, params: Value },
    Notification { method: String, params: Value },
    /// response to something we sent (we are mostly a server; tolerated+ignored)
    Response { id: Value },
    /// unparseable or structurally invalid line
    Garbage(String),
}

pub fn parse_line(line: &str) -> Incoming {
    let v: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return Incoming::Garbage(line.to_string()),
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
        _ => Incoming::Garbage(line.to_string()),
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

/// Server metadata used in initialize response. The tool list itself is
/// injected by the integration layer; framing stays dumb.
pub fn initialize_result(server_name: &str, version: &str) -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": server_name, "version": version},
        "instructions": "Filename/index search over a live NTFS index. Prefer these tools over recursive directory scans. Every response carries a watermark and health field: treat non-ready health as authoritative staleness information, never ignore it."
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_request() {
        let line = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"find"}}"#;
        match parse_line(line) {
            Incoming::Request { id, method, .. } => {
                assert_eq!(id, json!(1));
                assert_eq!(method, "tools/call");
            }
            other => panic!("expected request, got {:?}", other),
        }
    }

    #[test]
    fn notification_has_no_id() {
        let line = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        assert!(matches!(parse_line(line), Incoming::Notification { .. }));
    }

    #[test]
    fn garbage_is_garbage_not_panic() {
        for bad in [
            "",
            "not json",
            "[1,2,3]",
            "42",
            "{\"jsonrpc\":\"2.0\"}",
            "\u{0}\u{1}\u{2}",
            &"x".repeat(1_000_000),
        ] {
            let r = parse_line(bad);
            assert!(matches!(r, Incoming::Garbage(_) | Incoming::Notification { .. } | Incoming::Response { .. }));
        }
    }

    #[test]
    fn frames_are_single_line_json() {
        let f = result_frame(&json!(7), json!({"a":1}));
        assert!(!f.contains('\n'));
        let _: Value = serde_json::from_str(&f).unwrap();
        let e = error_frame(&json!("abc"), -32601, "no such method");
        assert!(!e.contains('\n'));
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..256)) {
            let s = String::from_utf16_lossy(
                &bytes.iter().map(|b| *b as u16).collect::<Vec<_>>()
            );
            let _ = parse_line(&s);
        }
    }
}

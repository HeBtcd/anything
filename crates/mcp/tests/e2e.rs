use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn stdio_json_rpc_initialize_list_and_error_path_are_black_box_clean() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_anything-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn anything-mcp");
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"unknown\",\"arguments\":{}}}\n"
    );
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write MCP input");
    let output = child.wait_with_output().expect("wait for anything-mcp");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "stdout: {stdout}");
    let frames: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("single-line JSON frame"))
        .collect();
    assert_eq!(frames[0]["result"]["serverInfo"]["name"], "anything");
    assert_eq!(frames[0]["result"]["protocolVersion"], "2025-06-18");
    let tools = frames[1]["result"]["tools"]
        .as_array()
        .expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(names, ["find", "checkpoint", "since"]);
    let instructions = frames[0]["result"]["instructions"]
        .as_str()
        .expect("instructions");
    assert!(instructions.contains("rg --iglob"));
    let pattern_description = tools[0]["inputSchema"]["properties"]["pattern"]["description"]
        .as_str()
        .expect("pattern description");
    assert!(pattern_description.contains("**/SKILL.md"));
    assert!(pattern_description.contains("!target/**"));
    assert!(tools[0]["inputSchema"]["properties"]["case_sensitive"].is_object());
    assert!(tools[0]["inputSchema"]["properties"]["glob"].is_object());
    assert!(tools[0]["inputSchema"]["properties"]["iglob"].is_object());
    for key in ["name", "iname", "path", "ipath", "type", "size", "mtime", "maxdepth"] {
        assert!(
            tools[0]["inputSchema"]["properties"][key].is_object(),
            "missing find predicate schema for {key}"
        );
    }
    let path_description = tools[0]["inputSchema"]["properties"]["path"]["description"]
        .as_str()
        .expect("path description");
    assert!(path_description.contains("fnmatch"));
    assert!(path_description.contains("'*' and '?' can cross '/'"));
    assert_eq!(frames[2]["result"]["isError"], true);
    let text = frames[2]["result"]["content"][0]["text"]
        .as_str()
        .expect("error text");
    let payload: Value =
        serde_json::from_str(text).expect("tool errors must be machine-parseable JSON");
    assert_eq!(payload["error"], "unknown_tool");
    assert_eq!(payload["tool"], "unknown");
}

#[test]
fn tool_argument_errors_are_machine_parseable_json() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_anything-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn anything-mcp");
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"find\",\"arguments\":{}}}
",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"since\",\"arguments\":{}}}
"
    );
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write MCP input");
    let output = child.wait_with_output().expect("wait for anything-mcp");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
    let frames: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("frame"))
        .collect();
    let cases = [
        (
            &frames[0],
            "find",
            "pattern",
            "string or array of strings; glob/iglob groups; or GNU find predicates",
        ),
        (&frames[1], "since", "usn", "integer"),
    ];
    for (frame, tool, arg, expected) in cases {
        assert_eq!(frame["result"]["isError"], true);
        let text = frame["result"]["content"][0]["text"]
            .as_str()
            .expect("error text");
        let payload: Value =
            serde_json::from_str(text).expect("tool errors must be machine-parseable JSON");
        assert_eq!(payload["error"], "bad_args");
        assert_eq!(payload["tool"], tool);
        assert_eq!(payload["arg"], arg);
        assert_eq!(payload["expected"], expected);
    }
}

#[test]
fn malformed_input_gets_json_rpc_error_not_stdout_noise() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_anything-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn anything-mcp");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"not json\n")
        .expect("write malformed input");
    let output = child.wait_with_output().expect("wait for anything-mcp");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
    let frame: Value = serde_json::from_str(stdout.trim()).expect("error frame");
    assert_eq!(frame["error"]["code"], -32700);
    assert!(frame.get("result").is_none());
}

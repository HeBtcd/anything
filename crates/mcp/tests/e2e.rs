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
    assert_eq!(frames[2]["result"]["isError"], true);
    assert!(frames[2]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("unknown tool"));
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

use serde_json::Value;
use std::process::Command;

fn bench_output(files: usize) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_anything"))
        .args([
            "bench-index",
            "--files",
            &files.to_string(),
            "--fanout",
            "100",
            "--needle",
            "needle",
            "--iterations",
            "3",
        ])
        .output()
        .expect("run anything bench-index");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("bench-index JSON")
}

#[test]
fn bench_index_cli_contract_is_machine_json_and_self_validating() {
    let value = bench_output(1000);
    assert_eq!(value["ok"], true);
    assert_eq!(value["mode"], "synthetic_in_memory_index");
    assert_eq!(value["files"], 1000);
    assert_eq!(value["total_matches"], 33);
    assert_eq!(value["first_hit"], "\\dir_0000\\needle_000000.txt");
    assert_eq!(value["differential_total_match"], true);
    assert_eq!(value["differential_first_hit_match"], true);
    assert!(
        value["structural_live_bytes"].as_u64().unwrap()
            >= value["node_slots"].as_u64().unwrap() * 40
    );
    assert!(value["query_us_p99"].is_u64());
}

#[test]
fn bench_index_deterministic_contract_fields_repeat_across_processes() {
    let a = bench_output(512);
    let b = bench_output(512);
    for key in [
        "total_matches",
        "first_hit",
        "node_slots",
        "node_size_bytes",
    ] {
        assert_eq!(a[key], b[key], "field {key} diverged");
    }
}

#[test]
fn help_exposes_agent_commands() {
    let output = Command::new(env!("CARGO_BIN_EXE_anything"))
        .arg("--help")
        .output()
        .expect("run anything help");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    for needle in [
        "find",
        "rg",
        "scan",
        "daemon",
        "checkpoint",
        "since",
        "await",
        "bench-index",
    ] {
        assert!(text.contains(needle), "missing {needle}");
    }
}

#[test]
fn rg_without_files_is_a_structured_error_before_touching_the_daemon() {
    let output = Command::new(env!("CARGO_BIN_EXE_anything"))
        .args(["rg", "-g", "*.rs"])
        .output()
        .expect("run anything rg");
    assert_eq!(output.status.code(), Some(2));
    let payload: Value = serde_json::from_slice(&output.stderr).expect("structured error JSON");
    assert_eq!(payload["error"], "bad_args");
    assert_eq!(payload["arg"], "--files");
}

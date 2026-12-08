#![windows_subsystem = "windows"]

#[path = "../daemon.rs"]
mod daemon;

use serde_json::json;

fn main() {
    let mut vol = "C".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--vol" {
            if let Some(v) = args.next() {
                vol = v;
            }
        }
    }
    if let Err(e) = daemon::run(&vol) {
        if let Ok(sf) = daemon::state_file(&vol) {
            let state = serde_json::json!({
                "pid": std::process::id(),
                "died": format!("{}", e),
            });
            let _ = std::fs::write(
                &sf,
                serde_json::to_string_pretty(&state).unwrap_or_default(),
            );
        }
        std::process::exit(1);
    }
}

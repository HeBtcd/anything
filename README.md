# anything

[English](README.md) / [简体中文](README.zh-CN.md)

Windows NTFS file indexer, USN change-journal daemon, CLI, and stdio MCP server in Rust for fast filename search and build-artifact waits.

* Reads the NTFS MFT once on startup and follows the USN journal in [`daemon.rs`](crates/cli/src/daemon.rs) via [`ntfs-parse`](crates/ntfs-parse/) and [`ntfs-io`](crates/ntfs-io/) without indexing file contents
* Queries the live index from [`anything`](crates/cli/src/main.rs) with `find` (metadata), `rg --files` (globs), and `await` (artifact waits)
* Tracks `checkpoint` watermarks (`journal_id`, `usn`) and queries volume deltas with `since`, surfacing `health`, `skipped`, and `truncated`
* Exposes `find`, `rg`, `await`, `checkpoint`, and `since` over stdio JSON-RPC 2.0 in [`anything-mcp`](crates/mcp/src/main.rs), with optional elevated install in [`install.rs`](crates/cli/src/install.rs)

## Getting Started

Requires Windows and Rust 1.85+ (live NTFS access needs Administrator privileges). Run the synthetic benchmark without touching a volume:

```powershell
cargo build --workspace --release --locked
.\target\release\anything.exe bench-index --files 2000 --fanout 20 --iterations 5
```

With `anything daemon --vol C` running elevated, query from any shell:

```powershell
$cp = anything checkpoint --vol C | ConvertFrom-Json
anything find . -iname "*.rs" -type f -maxdepth 3
anything rg --files . -g "*.toml" --json
anything await -g "target/release/*.exe" --timeout 30
anything since $cp.watermark.usn --vol C
```

Tests: `cargo test --locked -p anything-core -p anything-ntfs-parse -p anything-mcp --lib`, [`crates/core/tests/`](crates/core/tests/), [`live_volume.rs`](crates/ntfs-io/tests/live_volume.rs), [`oracle-diff.rs`](crates/oracle/src/bin/oracle-diff.rs), [`benchmark.py`](scripts/benchmark.py), [`bench.py`](bench/bench.py). [MIT](LICENSE).

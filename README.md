<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/hero-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/hero-light.svg">
  <img alt="anything" src="assets/hero-dark.svg" width="100%">
</picture>

# anything

[English](README.md) / [简体中文](README.zh-CN.md)

Rust Windows NTFS MFT indexer, USN journal daemon, CLI, and stdio JSON-RPC 2.0 MCP server.

* [`daemon.rs`](crates/cli/src/daemon.rs): startup MFT scan via [`ntfs-parse`](crates/ntfs-parse/) and [`ntfs-io`](crates/ntfs-io/) followed by USN journal tailing (filenames/metadata only)
* [`anything`](crates/cli/src/main.rs): `find` (metadata predicates), `rg --files` (globs), and `await` (path polling)
* `checkpoint`: `journal_id` and `usn` watermark; `since`: volume delta query reporting `health`, `skipped`, `truncated`
* [`anything-mcp`](crates/mcp/src/main.rs): stdio JSON-RPC 2.0 server exposing all 5 tools; optional elevated logon task in [`install.rs`](crates/cli/src/install.rs)

## Getting Started

Windows, Rust 1.85+ (live NTFS access requires Administrator):

```powershell
cargo build --workspace --release --locked
.\target\release\anything.exe bench-index --files 2000 --fanout 20 --iterations 5
```

With `anything daemon --vol C` running elevated:

```powershell
$cp = anything checkpoint --vol C | ConvertFrom-Json
anything find . -iname "*.rs" -type f -maxdepth 3
anything rg --files . -g "*.toml" --json
anything await -g "target/release/*.exe" --timeout 30
anything since $cp.watermark.usn --vol C
```

`cargo test --locked -p anything-core -p anything-ntfs-parse -p anything-mcp --lib` · [`crates/core/tests/`](crates/core/tests/) · [`live_volume.rs`](crates/ntfs-io/tests/live_volume.rs) · [`oracle-diff.rs`](crates/oracle/src/bin/oracle-diff.rs) · [`benchmark.py`](scripts/benchmark.py) · [`bench.py`](bench/bench.py) · [MIT](LICENSE)

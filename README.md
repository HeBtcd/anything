# anything

[English](README.md) / [简体中文](README.zh-CN.md)

Find files by name or metadata on a Windows NTFS volume, query changes since a checkpoint, or wait for a build artifact to appear. The [daemon](crates/cli/src/daemon.rs) reads the NTFS master file table once at startup, then follows the USN change journal. The [CLI](crates/cli/src/main.rs) and [MCP server](crates/mcp/src/main.rs) query the same in-memory index. File contents are outside the index.

## Try a synthetic index first

Use Windows and Rust 1.85 or later. From the repository root, build the workspace and run a small in-memory benchmark. This test needs neither a volume handle nor a running daemon.

```powershell
cargo build --workspace --release --locked
.\target\release\anything.exe bench-index --files 2000 --fanout 20 --iterations 5
```

Look for `differential_total_match: true` and `differential_first_hit_match: true` in the JSON. These compare the match count and first hit from two query paths. The timings cover synthetic data only.

## Search a live volume

Add `target\release` to the current shell's `PATH` or use full executable paths. Live scans need administrator access to an NTFS volume with a USN journal. From an elevated console, run `anything daemon --vol C` and leave it open. In another console, change to a project directory on that drive.

```powershell
$before = anything checkpoint --vol C | ConvertFrom-Json
$before.health
anything find . -iname "*.rs" -type f -maxdepth 3
anything rg --files . -g "*.toml" --json
```

Wait for `health` to read `ready`. Start a build in your project, then run the following commands from the same directory. Replace the glob with the path you expect.

```powershell
anything await -g "target/release/*.exe" --timeout 30
anything since $before.watermark.usn --vol C
```

`await` returns when a matching file exists, including an older build. Check the build process separately for success. `since` returns merged create, modify, delete and rename events for the **whole volume**. Filter the results to your project before sharing them.

Keep the volume, `journal_id` and `usn` together. Inspect `health`, `skipped` and `truncated` before assuming the response covers every change. Continue truncated results from the returned watermark. If the journal ID changes or the daemon reports `journal_wrapped`, rebuild the baseline and take a fresh checkpoint.

Use `find` for metadata filters and `rg --files` for globs. A glob with a slash is relative to the working directory. A basename matches at any depth.

## MCP

Configure a trusted client to launch `anything-mcp.exe` over stdio. The server reads newline-delimited JSON-RPC 2.0 messages. It offers `find`, `rg`, `await`, `checkpoint` and `since`. If the daemon is absent, the server may run its scheduled task or launch an adjacent `anythingd.exe`.

Example arguments for the `rg` tool follow. Supply an existing absolute `cwd`. Without it, relative paths start at the selected volume's root. `hits` contains absolute Windows paths and `volume_hits` contains volume-relative paths.

```json
{"cwd":"C:\\work\\project","roots":["."],"glob":["*.rs"],"limit":20}
```

## Operations and tests

- [Installation](crates/cli/src/install.rs) is optional. `anything install` requests elevation and creates elevated logon tasks for fixed NTFS volumes. Keep `anythingd.exe` beside `anything.exe`. For manual use, the foreground daemon is sufficient.
- Run `cargo test --locked -p anything-core -p anything-ntfs-parse -p anything-mcp --lib` for library tests. See [query tests](crates/core/tests/), [live-volume tests](crates/ntfs-io/tests/live_volume.rs) requiring elevation, and [snapshot comparison](crates/oracle/src/bin/oracle-diff.rs).
- See [synthetic comparisons](scripts/benchmark.py) and [interleaved CLI benchmarks](bench/bench.py).

[MIT](LICENSE)

# anything

`anything` is a Windows NTFS MFT/USN file index, background volume daemon, stdio MCP server, and synthetic query benchmark written in Rust (edition 2021, MSRV 1.85, MIT license).

## Workspace Crates

| Crate | Path | Purpose |
| --- | --- | --- |
| `anything-core` | `crates/core` | In-memory file/directory index, name interner, bitset query engine, USN tailing/merging, output folding |
| `anything-ntfs-io` | `crates/ntfs-io` | Windows NTFS volume handle, MFT enumeration, and USN journal I/O via `windows-sys` |
| `anything-ntfs-parse` | `crates/ntfs-parse` | NTFS boot sector, file record, attribute list, data run, upcase table, and USN record parsers |
| `anything` (`anything`, `anythingd`) | `crates/cli` | CLI tool, daemon client/server, and Windows-subsystem volume daemon |
| `anything-mcp` (`anything-mcp`) | `crates/mcp` | Stdio JSON-RPC 2.0 MCP server (`protocolVersion` `2025-06-18`) |
| `anything-oracle` | `crates/oracle` | Differential oracle tools (`oracle-diff`, `oracle-dump`) |
| `anything-lab` | `crates/lab` | Local inspection/experiment harness |
| `anything-chaos` | `crates/chaos` | Synthetic filesystem chaos generator and runner |

## CLI Subcommands & Binaries

Live NTFS volume access (`scan`, `daemon`, `install`, and `find` without a running daemon) requires Windows NTFS and administrator privileges.

| Command | Behavior |
| --- | --- |
| `anything find [root...] [-name <fnmatch>...] [-iname <fnmatch>...] [-path <fnmatch>...] [-ipath <fnmatch>...] [-type f|d] [-size <spec>] [-mtime <spec>] [-maxdepth <n>] [--vol <vol>] [--max-results <n=500>] [--max-bytes <n=8192>] [--json]` | GNU-find-style filename/metadata search. Roots default to `.` relative to the invoking cwd; absolute Windows paths (`C:\...`, `C:/...`) are accepted and canonicalized, so 8.3 short paths work. `maxdepth` and `-path` matching are relative to each starting root, as in GNU find. Supported predicates compose conjunctively; boolean operators are rejected explicitly. Single-dash GNU spellings and double-dash long options both work |
| `anything rg --files [root...] [-g/--glob <glob>...] [--iglob <glob>...] [--vol <vol>] [--max-results <n=500>] [--max-bytes <n=8192>] [--json]` | ripgrep-style file listing. `--files` is required so the command never masquerades as content search. Roots default to `.` and are paths, not regexes. `-g`/`--iglob` use ripgrep override semantics; slash-containing globs are anchored to the invoking cwd, while basename globs match at any depth. |
| `anything scan [--vol <vol=C>]` | Scans an NTFS volume MFT and prints JSON scan counters and watermark |
| `anything daemon [--vol <vol=C>]` | Scans `--vol`, tails its USN journal, and serves loopback TCP JSON requests (`find`, `checkpoint`, `since`, `stats`, `ping`) using state in `%LOCALAPPDATA%/anything/daemon-<vol>.json` |
| `anything install` | Self-elevates if needed and registers `anything-daemon-<vol>` scheduled tasks (`onlogon`, highest runlevel) running `anythingd.exe --vol <vol>` for fixed NTFS volumes |
| `anything checkpoint [--vol <vol=C>]` | Queries daemon watermark, `health`, and `skipped` count |
| `anything since <usn> [--vol <vol=C>]` | Queries merged semantic filesystem events (`created`, `modified`, `deleted`, `renamed`) since `<usn>` |
| `anything await [pattern...] [-g/--glob <glob>...] [--iglob <glob>...] [--vol <vol=C>] [--timeout <secs=300>]` | Polls the daemon until the ripgrep-style glob selection matches or `--timeout` expires |
| `anything bench-index [--files <n=20000>] [--fanout <n=100>] [--needle <str=needle>] [--iterations <n=30>]` | Builds a deterministic synthetic index, cross-checks `find` vs `find_fast`, and prints JSON latency percentiles |
| `anythingd [--vol <vol=C>]` | Background Windows-subsystem daemon binary |

## MCP Server

`anything-mcp` reads newline-delimited JSON-RPC 2.0 requests from `stdin`, writes responses to `stdout`, and connects to the per-volume daemon state at `%LOCALAPPDATA%/anything/daemon-<vol>.json` (attempting to bootstrap `anything-daemon-<vol>` or `anythingd.exe` if not running).

| Tool | Arguments |
| --- | --- |
| `find` | GNU find layer: `cwd`, `roots` (default `"."`), `name`/`iname`/`path`/`ipath`/`type`/`size`/`mtime`/`maxdepth`, optional `volume`, and `limit` |
| `rg` | `rg --files` filename-listing layer: `cwd`, `roots` (default `"."`), `glob`/`iglob`, optional `volume`, and `limit`; never searches content. |
| `await` | waits for an rg-style `glob`/`iglob` match, with `timeout` seconds |
| `checkpoint` | `volume` (string, default `"C"`) |
| `since` | `usn` (required integer), `volume` (string, default `"C"`) |

For MCP `find`/`rg`/`await`, relative roots resolve against the explicit absolute `cwd`; without `cwd` they resolve against the root of the selected volume because an MCP server cannot reliably know the caller's cwd. Structured results use Windows absolute paths in `hits` and volume-local daemon paths in `volume_hits`.

### Daemon `stats` Op

Sending `{"op": "stats"}` over the loopback TCP daemon protocol returns:

- `breakdown`: per-structure index memory usage from `memory_breakdown()`, plus `live_nodes`, `dense_len`, `dense_capacity`, `free_pending`, and `slot_map_len`
- `structural_total`: sum of the structural byte counts
- `private_bytes`: daemon process private bytes (`pagefile` counter via `psapi::GetProcessMemoryInfo`)
- `working_set`: daemon process working set bytes (`ws` counter via `psapi::GetProcessMemoryInfo`)

### Debug Environment Variables

| Variable | Effect |
| --- | --- |
| `ANYTHING_SCAN_DEBUG` | Emits scan-phase memory diagnostics and `$MFT` `$BITMAP` count details (`crates/core/src/scan.rs`) |
| `ANYTHING_PHASE_TIMING` | Emits query phase timing and daemon `write_all` timing for responses over 1 MB (`crates/core/src/query.rs`, `crates/cli/src/daemon.rs`) |
| `ANYTHING_CLI_TIMING` | Emits CLI `blob_read` and end-to-end client timing (`crates/cli/src/daemon.rs`, `crates/cli/src/main.rs`) |

## Build, Test & Benchmark

Requires Windows and Rust `>= 1.85` (`.cargo/config.toml` enables static CRT `+crt-static` on `x86_64-pc-windows-msvc` and `x86_64-pc-windows-gnullvm`).

```sh
cargo build --release
cargo test --workspace
```

`crates/ntfs-io/tests/live_volume.rs` defines 9 `#[ignore]` tests that require elevated administrator access to a live NTFS volume.

To compare `anything bench-index` against `python-os.walk` (and optional `fd` / `es` executables on `PATH`):

```sh
python scripts/benchmark.py --files 20000 --fanout 100 --needle needle --iterations 30 --output benchmark-results.json
```

For randomized interleaved CLI-to-CLI benchmarks comparing `anything` against optional `rg` and Everything (`es`) executables on `PATH`:

```sh
python bench/bench.py --reps 15 --volume C: --out bench-results.json
```

`bench/bench.py` resolves `anything` via `ANYTHING_BIN` (falling back to `PATH`), `rg`/`es` via `PATH`, and the target volume via `--volume` or `ANYTHING_BENCH_VOL` (defaulting to the repo drive or `C:`). Optional flags include `--workload <name>` and `--include-slow`; unavailable tools or target volumes are skipped automatically.

# anything

anything is a Rust Windows NTFS MFT/USN file search and index engine for AI agents.

## Use

| Primitive | Command |
|---|---|
| Cold MFT scan | `anything scan --vol C` |
| Name search | `anything find report --vol C --json` |
| Warm index daemon | `anything daemon --vol C` |
| Journal checkpoint | `anything checkpoint --vol C` |
| Semantic change feed | `anything since <usn> --vol C` |
| MCP server | `anything-mcp` |

Machine output is JSON or newline-delimited paths on stdout; diagnostics stay on stderr. MCP exposes `find`, `checkpoint`, and `since` over stdio JSON-RPC with daemon health and journal watermarks.

## Requirements

Windows, an NTFS volume, and Rust 1.85 or newer. Raw MFT and USN journal access normally require an elevated administrator token. MCP and synthetic benchmarks run without elevation.

## Build and test

```sh
cargo build --release
cargo test --workspace --all-targets
```

## Benchmark

```sh
python scripts/benchmark.py --anything target/release/anything.exe
target/release/anything bench-index --files 1000000 --fanout 1000 --needle needle --iterations 50
```

The script generates a deterministic tree and emits JSON comparing anything with Python `os.walk` plus `fd` and Everything `es` when available. Missing competitors are explicit skips. The direct `bench-index` command reports target-scale index memory and query percentiles without creating one million files.

## Layout

`crates/ntfs-parse`: total byte parsers. `crates/ntfs-io`: read-only volume access. `crates/core`: index, query, scan, merge, fold. `crates/cli` and `crates/mcp`: thin shells. `crates/lab`, `crates/chaos`, and `crates/oracle`: verification tools.

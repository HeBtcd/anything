# STATUS

## Canonical naming

Source, Rust packages, binaries, scripts, documentation, and the hosted repository name use `anything`.

## Implemented surface

- `anything-ntfs-parse`: total byte-level NTFS boot, file-record, attribute, data-run, USN, time, and upcase parsers with deterministic adversarial integration coverage.
- `anything-ntfs-io`: read-only Windows raw-volume and USN FSCTL wrappers. Elevated live-volume probes remain explicitly ignored in ordinary test runs.
- `anything-core`: sequence-aware FRN index, hardlink DAG, compressed UTF-16 interner, sparse reparse/high-water/extra-link side tables, cold MFT scan, USN replay, semantic event merge, token-budget folding, and deterministic snapshot export.
- `anything`: scan/find/daemon/install/checkpoint/since/await CLI plus `bench-index`, a deterministic synthetic-index harness used by black-box tests and `scripts/benchmark.py`.
- `anything-mcp`: stdio JSON-RPC server exposing `find`, `checkpoint`, and `since` through the daemon wire protocol.
- `anything-lab`, `anything-chaos`, `anything-oracle-*`: deterministic pathology seeding, churn, independent enumeration, and snapshot diff tooling.

## M2 memory and query assessment

- Node storage is dense and fixed-width; first links are inline, while rare hardlink, reparse, and per-record high-water data live in sparse side maps.
- The interner stores each distinct name once and uses single-byte storage for ASCII names.
- Cold scan now shrinks node and interner vectors after bulk loading and exposes structural live-byte estimates in scan output.
- ASCII substring queries use a trigram inverted posting index as a candidate prefilter, then exact-case-folded verification before the dense-node phase. Non-ASCII and short needles retain the conservative scan fallback.
- Across five release-mode synthetic one-million-file benchmark runs on this workspace host, `structural_live_bytes` was stable at `127809173`, `node_size_bytes` was `40`, and `query_us_p99` ranged from `3357` to `8483` microseconds with slow/fast differential agreement. This is index-engine evidence, not a raw elevated NTFS volume scan claim.

## Verification floor

- Black-box CLI tests exercise `anything bench-index`, deterministic repeatability, differential fast/full query agreement, memory-report shape, and command discovery.
- Black-box MCP tests spawn `anything-mcp` and verify initialize, tool listing, single-line JSON-RPC framing, malformed-input errors, and unknown-tool errors.
- Parser integration tests remain deterministic boundary/adversarial harnesses rather than `#[cfg(test)]` unit modules.
- Live raw-volume and VHDX tests are host-gated on Windows elevation; the scripts in `scripts/` are present but were not converted into unprivileged tests.

## Benchmark reproducibility

`python scripts/benchmark.py` generates a deterministic tree, measures anything through `bench-index`, measures Python `os.walk` on the same tree, and detects `fd` and Everything `es`. Missing competitors are explicit skips. The synthetic benchmark compares warm indexed queries with cold traversal and labels that measurement distinction in its JSON output. Target-scale index memory and query latency can be reproduced directly with `anything bench-index --files 1000000 --fanout 1000 --needle needle --iterations 50`.

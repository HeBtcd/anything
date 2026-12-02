# STATUS — evidence-based project state

Every claim below cites the measurement that backs it. Nothing here is
aspirational; aspiration lives in the Roadmap section only.

## Proven on the live C: volume (2.81M file records)

| Claim | Evidence |
|---|---|
| Cold scan parses the real MFT end to end | 2,823,936 records in **6.5–8.0s** (2.3–2.9 s/million, budget was 30s/million), 0 parse errors, 0 torn, 13k extension records, 7.6k attribute lists followed — `scan_smoke` example |
| Hot path (USN journal replay) reflects create/rename/delete correctly | `tail_smoke`: all three checks PASS with real volume `$UpCase` folding |
| Index content matches ground truth at scale | `verify_subtree`: 1.97M paths under C:\example vs independent `std::fs` enumeration — **zero unexplained divergence** (4 timing artifacts: git-lfs temp dirs + a concurrent lab test file; 1 harness artifact: the root itself) |
| CLI works end to end | `nfa find "CONTRACTS.md"` located the correct path |

## Measured gaps against spec budgets (honest numbers)

| Metric | Budget | Measured | Verdict |
|---|---|---|---|
| Memory per million files | < 200 MB | **253 MB** (peak private bytes, 2.81M files) | FAIL — M2 work: Node enum overhead + interner double-storage identified |
| Query latency | p99 < 10ms | **392ms** full-scan substring query | FAIL — no inverted index yet; every query walks 2.8M nodes and reallocates link vectors per node |
| Cold scan | < 30s/million | ~2.6s/million | PASS |
| Single static binary | yes | gnullvm + crt-static configured; `dumpbin` verification pending | pending |

## Architecture state

- `ntfs-parse`: pure byte-level parsers, `#![forbid(unsafe_code)]`, 20 tests
  + deterministic mutation harnesses (11k mutated cases) green. Fuzz entry
  points documented for cargo-fuzz (needs MSVC toolchain to actually run
  cargo-fuzz; not installed on this machine).
- `ntfs-io`: all FSCTL wrappers verified against live elevated C: (real probe
  values in git history). 2.8M-record USN enum completed in testing.
- `core`: index DAG (hardlink-correct, FRN sequence validated, idempotent
  replay via per-record USN high-water), token-budget folding with proven
  count conservation (proptest), semantic event merging, query engine,
  cold scan, journal tail bridge.
- `chaos`: deterministic seeded op generator + driver with true atomic-replace
  semantics (MoveFileExW); verified end-to-end on real directory.
- `cli` (`nfa`): scan+find working one-shot.

## Known bugs fixed by falsification (kept as lessons)

1. `$UpCase` is 128 KiB hence non-resident on real volumes; reading only the
   resident form silently fell back to identity case folding and broke ALL
   case-insensitive matching. Caught by `tail_smoke` FAIL, not by inspection.
2. Watermark GUID byte order double-swap. Cosmetic, fixed.
3. **Non-resident `$ATTRIBUTE_LIST` + sector-aligned raw volume IO** (the
   hardest catch): on the seeded VHDX the oracle diff showed 26 missing
   hardlink paths (nlinks 31 vs 5). Chain: 30+ hardlinks spill `$FILE_NAME`
   attributes into 6 extension records; the attribute list itself goes
   non-resident; reading it failed silently because raw volume handles
   require read sizes in whole sectors and the list real_size is arbitrary
   ($UpCase only worked because 128 KiB is aligned). Fix: round reads up to
   whole clusters, truncate after. Verified: export went 440 -> 466 records.

## M1 oracle diff on seeded VHDX (kernel-enumeration oracle vs raw-MFT index)

**444/444 oracle paths matched. Zero divergence in frn / parent_frn /
nlinks / attrs / timestamps / is_dir / case folding.** All 36 remaining
mismatches are classified, none unexplained:

| Class | Count | Verdict |
|---|---|---|
| `missing_in_a` = `$MFT`/`$Boot`/`$Extend`/`$Secure` etc. | 22 | Expected: metafiles exist in the MFT namespace but Win32 enumeration never returns them. Both sides correct. |
| `size_mismatch` on directories only (oracle 4096+, index 0) | 8 | Semantic decision needed: spec says unnamed `$DATA` is authoritative and directories have none (their content lives in `$INDEX_ROOT`/`$INDEX_ALLOCATION`); Win32 synthesizes the index allocation size. Index currently follows spec. |
| `reparse_mismatch` — tag identical, target empty on our side | 6 | Known gap: reparse target extraction exists in `ntfs-parse` (`parse_mount_point_target`/`parse_symlink_target`) but is not wired into the index/export. Needed for M4 loop protection anyway. |

The VHDX corpus used: hardlinks(30+/file), case-sensitive dirs, 8.3 short
names, junctions/symlinks/mountpoints/cycles, deep(220)/wide(10k) trees,
atomic replace, pending-delete. Journal wrap positively proven by SA2.

## Roadmap (NOT yet done — no evidence exists for these)

- M0 remainder: VHDX pathology corpus + kernel oracle differ (SA2 subagent
  still running at time of writing; oracle/lab/scripts partially landed)
- M1 strict: oracle FRN-level diff with sequence awareness on frozen image,
  plus MFTECmd cross-validation
- M2: memory density (inline-single-link representation, interner without
  double storage, possibly last_usn side table) + inverted name index for
  sub-10ms queries; both driven by the measurements above
- M3 strict: chaos soak vs journal replay consistency, journal wrap recovery,
  barrier consistency implementation
- M4: daemon architecture (persistent index + IPC with explicit DACL —
  required for the millisecond UX since scan-per-invocation is 6.5s),
  MCP stdio shell wiring (framing done + tested), await/checkpoint/barrier
  implementation

## Reproduce

```
cargo test -p core -p ntfs-parse -p chaos -p mcp
cargo run -p core --example scan_smoke --release -- C        # needs admin
cargo run -p core --example tail_smoke --release -- C        # needs admin
cargo run -p core --example verify_subtree --release -- C C:\example
target\x86_64-pc-windows-gnullvm\release\nfa.exe find <pattern> --vol C
```

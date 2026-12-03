# CONTRACTS.md — integration backbone for all crates

This file is the single source of truth for shared vocabulary and inter-crate
APIs. Every crate implementation must conform. When uncertain, prefer the
Windows SDK/WDK headers (`winioctl.h`, `ntifs.h`) and probe kernel behavior
over trusting any document, including this one.

## Vocabulary

- **FRN** (File Reference Number): u64. Low 48 bits = index into MFT, high 16
  bits = sequence number. Sequence number MUST be tracked everywhere; a stale
  FRN whose sequence no longer matches the current record is a reused slot
  and must never resolve to the new occupant silently.
- **USN**: i64, byte offset into the USN journal stream. Uses i64 to match
  Win32. Ordering within one `UsnJournalId` is total.
- **Watermark**: `(volume_guid: Uuid, journal_id: u64, usn: i64)` — the precise
  point up to which an answer is valid. Serialized as
  `"<guid>/<journal_id_hex>/<usn_hex>"`.
- **Health**: `ready | resyncing | journal_wrapped | degraded`. Never omit
  from machine output.
- **Path separator**: `\` in user-facing output. Comparison/folding uses the
  volume's `$UpCase` table, never locale, never `to_uppercase` naively.

## Snapshot exchange format (oracle ↔ differ ↔ tests)

JSON Lines, one record per line, sorted by full path ordinal-ignore-case
using the *same* upcasing as the index under test:

```json
{"path":"\\dir\\file.txt","frn":144115188075855872,"parent_frn":1407374883553285,"size":123,"is_dir":false,"reparse":null,"file_id128":null,"nlinks":1,"created":<i64 ntfs-time>,"modified":<i64>,"attrs":32}
```

- `ntfs-time` = 100ns ticks since 1601-01-01 UTC (raw FILETIME value).
- `reparse`: null | `{"tag":<u32>,"target":"..."}`. Tag values per ntifs.h
  (0xA000000C junction/mountpoint, 0xA0000003 symlink, cloud tags 0x9000xxxx).
- `nlinks`: hardlink count of the file record.
- Records for directories and files alike. The root `\` included.
- Oracle output MUST NOT be produced with any anything-ntfs-parse logic: it is the
  independent ground truth (Win32 enumeration + backup semantics).

## Crate ownership and contracts

### `anything-ntfs-parse` (pure, no I/O, no windows-sys, no_std-capable logic style)

Byte-level parsers. Every parser is total: malformed input yields
`Err(ParseError)` or a best-effort value plus explicit `torn` flag — never a
panic, never an out-of-bounds read, never an unbounded loop. Required API:

- `BootSector::parse(&[u8]) -> Result<BootSector>` — bytes/sector,
  sectors/cluster, MFT LCN, MFTMirr LCN, file record size, index record size.
- `FileRecord::parse(&[u8], seq_fixup_allowed) -> Result<FileRecord>` —
  USA fixup validation + application, `in_use`, `is_dir`, `sequence`,
  `base_frn` (extension record detection), hardlink count.
- Attribute iteration: `for_each_attribute(rec, |attr| ...)` covering
  resident/non-resident, `$STANDARD_INFORMATION`, `$FILE_NAME` (all
  namespaces, incl. DOS 8.3 flag), `$DATA` (unnamed authoritative size),
  `$ATTRIBUTE_LIST` (incl. non-resident payload data runs), `$REPARSE_POINT`.
- `data_runs::decode(&[u8]) -> Result<Vec<DataRun>>` — sparse/zero runs,
  signed LCN deltas, overlap/overflow rejection.
- `usn::{Record, iterate(&[u8])}` — USN_RECORD_V2/V3/V4 tolerant iteration,
  major/minor version handling, FRN/parent FRN/reason/timestamp extraction.
- `UpCaseTable::parse(&[u8])` and `fn upcase(&table, s: &str) -> Vec<u16>`.
- Time conversion helpers NTFS epoch ↔ FILETIME passthrough.
- All multi-byte fields little-endian, bounds checked with `get()` style,
  no unsafe except where justified in a comment (goal: zero unsafe).

### `anything-ntfs-io` (Windows-only, thin unsafe FFI wrappers, safe API)

- `Volume::open(letter_or_guid) -> Result<Volume>` — `\\.\C:` style raw
  handle, access/ sharing flags documented.
- `Volume::read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize>`.
- `Volume::fsctl_get_ntfs_file_record(frn) -> Result<Vec<u8>>` (input
  NTFS_FILE_RECORD_INPUT_BUFFER, output with batching).
- `UsnJournal::query(vol) -> Result<UsnJournalData>` — journal id, first/
  next usn, allocation size.
- `UsnJournal::read(vol, start_usn, reason_mask, bytes, return_only_on_close,
  timeout) -> impl Iterator<Item = usn::Record bytes>` — wraps
  FSCTL_READ_USN_JOURNAL with correct USN_READ_DATA struct versioning.
- `UsnJournal::enum_all(vol, start, end) -> iterator` — FSCTL_ENUM_USN_DATA.
- `volume_guid_path(letter) -> String`, `volume_guid(letter) -> uuid`.
- Errors surface OS error codes verbatim; never retry silently in this
  layer. Callers decide policy.
- All `unsafe` confined to this crate and `oracle`'s enumeration.

### `anything-oracle` (independent ground truth, MUST NOT use ntfs-parse)

- `anything_oracle::snapshot(root: &Path, out: impl Write)` — recursive enumeration
  using `FindFirstFileExW`-level APIs with `SeBackupPrivilege` enabled and
  `FILE_FLAG_OPEN_REPARSE_POINT`/`FILE_FLAG_BACKUP_SEMANTICS` semantics:
  does not follow reparse points, records them as data.
  Emits the snapshot JSONL format above. FRN/parent/nlinks via
  `GetFileInformationByHandleEx`/`BY_HANDLE_FILE_INFORMATION`
  (note 64-bit file index, high part included). Reparse tag/target via
  `FSCTL_GET_REPARSE_POINT`/`DeviceIoControl` or `GetReparsePoint`-level
  read. Parent FRN: derived from enumeration position (the dir handle),
  not from the index under test.
- `anything_oracle::diff(a: jsonl, b: jsonl) -> DiffReport` — compares two snapshots,
  classifying every mismatch: missing-in-a/b, size/time/attrs/links/reparse
  mismatch, frn mismatch (sequence-aware). Output human + machine readable.
- Binaries `anything-oracle-dump <root> <out.jsonl>` and `anything-oracle-diff`.

### `anything-lab` (pathology seeder, binary)

`anything-lab seed <volume-root> <scenario>` creating on a mounted test NTFS volume:
fragmented files (written non-contiguously in interleaved order),
100+ hardlinks to one file, 8.3 short-name collisions, unicode/case-only
names, junction + symlink + mountpoint farm, atomic-replace churn,
deep+narrow trees, wide directories (10k entries), pending-delete files.
Deterministic given `--seed`. Also `anything-lab churn` — concurrent writers while
a scan runs. Companion PowerShell in `scripts/` creates/mounts/destroys the
VHDX and forces small USN journal sizes for wrap tests.

### `anything-chaos` (deterministic op-sequence generator + driver)

Given `--seed`, emits and executes a reproducible sequence of fs ops
(create/delete/rename/case-only-rename/move/hardlink/atomic-replace/
write-while-scan), with minimize-on-failure support. Operation log is
append-only JSONL so failures replay exactly.

### `anything-core` (index + query engine; integration happens here only)

SoA/arena layout, FRN→node map with sequence validation, path materialized
on demand, USN consumer with idempotent replay, semantic merge of noisy
events, token/byte budget folding, watermark barriers. Contracts defined
when M1 integration starts; must not leak into parse/io/oracle crates.

### `anything` / `anything-mcp` — thin shells only, defined at M4.

## Non-negotiables

- stdout of every machine-facing binary is machine output only; diagnostics
  to stderr.
- No silently swallowed errors anywhere: unexpected states surface in
  `health` or as hard errors.
- Every claim in docs must cite the probe/test that backs it.

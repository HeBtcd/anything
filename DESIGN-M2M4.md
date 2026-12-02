# DESIGN-M2M4 — lens-derived decisions (payment-first, no philosophy)

Each decision cites the doctrine moment ONLY where it pays concrete
engineering delta. Anything that does not pay is rejected explicitly.

## algebraize — three payment lines, rest rejected

### A1. USN replay is a state-based CRDT (join-semilattice) — PAYS
Carrier: index states. Equality: same live-record set with same
(frn,parent,name,size,timestamps) content. Merge: replay of the event
stream; join = per-record max-usn resolution. Updates are inflationary
by construction (last_usn high-water per record).
**Payment**: idempotent replay stops being a runtime hope and becomes a
theorem-shaped property test: replay(S, e1..en) is associative, so the
cold/hot handoff (scan torn state + replay from pre-scan watermark) is
correct iff every event application is inflationary — chaos soak then
tests exactly one law (commutativity of concurrent-event resolution)
instead of "correctness" vaguely. The barrier implementation inherits:
catch-up = join with current journal tail, no bespoke logic.
Status: partially present in index.rs already; make the law explicit as
proptest: apply(events) then re-apply same events = same index (idempotence),
and shuffled replays converge where causal order is preserved per-frn.

### A2. Query evaluation is a monoid homomorphism — PAYS
Carrier: bag of matching frns. Equality: set equality. find over
partitioned index space: total = union of partition results; count
conservation in folding is the same law one level down.
**Payment**: (a) parallel find across per-volume or per-frn-range
partitions is legal by theorem, not by careful locking; (b) folding
count-conservation proptest already written IS this law — keep it as
the evidence; (c) incremental since-merging: event coalescing must be
associative for streaming evaluation; write the law as a proptest and
let shrinkers hunt.
Rejected: parallelism is NOT the main speedup path (inverted index
makes full scans rare); law still written because it costs one proptest.

### A3. Everything else — REJECTED
No semiring/GraphBLAS instancing for path queries (parent-chain walk is
already O(depth), matrix machinery would be cargo-cult). No CRDT
libraries. No isomorphism tricks.

## lambda-ray — three decisions, rest already satisfied

### L1. Daemon = immutable index versions, queries pure over snapshots
The single most important architectural decision. Journal tailer thread
owns the mutable index exclusively; at each watermark boundary it
publishes an immutable snapshot (Arc swap). Query threads never lock,
never see torn state — torn reads become unrepresentable, not
unlikely. Memory cost of copy-on-write bounded by versioning policy:
publish at most one snapshot per N ms or M events, drop intermediates.
**Payment**: all query concurrency correctness arguments reduce to
"Arc::swap is atomic"; no lock ordering, no rwlock contention, barrier
= wait for snapshot with usn >= target (a pure predicate on a value).

### L2. Essential vs accidental state — inverted index is accidental
The FRN DAG is essential (user-input-derived: disk truth). The inverted
name index is derived data: never authoritative, rebuildable in seconds
from the DAG, droppable under memory pressure. **Payment**: memory
budget becomes a policy decision at runtime, not a data-loss risk;
M2 memory work separates what must shrink (essential, stored dense)
from what can be lazily materialized (accidental, cached).

### L3. Totality boundary stays where it is
Parsers total (fuzz-verified). Query planner total: every malformed
query parses to a precise sum type or is rejected at the shell boundary
once (parse-don''t-validate). No new partial functions in daemon code:
no unwrap/expect outside startup; each existing one in core must name
its caller guarantee or be converted — audit list generated at M4.

## compiler-engineering — query pipeline as nanopass lowering

### C1. find query: three IRs, each pass one task
  surface syntax (string) -> QueryAst (parsed once, precise types)
  QueryAst -> LogicalPlan (case folding baked using volume upcase,
    scope resolution to frn-set constraints)
  LogicalPlan -> PhysicalPlan (choose: inverted-index probe / frn-range
    scan / full scan, by estimated cost = candidate count)
**Payment**: each plan choice is testable in isolation; adding a query
feature never restructures evaluation. Nanopass discipline enforced by
pass-per-module file layout.

### C2. Correctness evidence: differential testing, not faith
Every physical plan must agree with the brute-force full-scan
evaluator on randomized queries over the seeded VHDX corpus AND a
synthetic proptest index. This is translation validation by diff —
same philosophy as the oracle differ that already caught three real
bugs. Cost: one proptest harness. **Payment**: inverted-index bugs
become findable instead of silent.

### C3. since pipeline as passes
raw USN events -> classified -> frn-grouped -> coalesced (tempfile/atomic
-replace noise folding) -> semantic events. Each pass small, pure,
individually proptested; coalescing associativity is A2''s law.

## Scoreboard (user''s five goals, made measurable)

| Goal | Measurable target | How measured |
|---|---|---|
| Memory < Everything | private bytes of daemon < 259MB (measured: Everything''s indexing process on this machine, same volume) | GetProcessMemoryInfo after indexing same volume |
| Package < Everything | nfa.exe (all-in-one) < 1.9MB (Everything installer size; our exe already 798KB unstripped — strip+opt: expect <500KB) | file size |
| AI-native fit | tokens per typical find response < 200; structured error codes; since/await present | MCP integration test measuring response bytes |
| Speed "100x" | end-to-end per-query latency: daemon pipe round-trip < 1ms vs es.exe spawn+IPC ~10-30ms => 10-100x legit. Query engine itself: parity with Everything (both memory-resident), no false claim | hdrhistogram bench vs es.exe same machine |
| "Half the code" | REJECTED as stated (no baseline). Replaced with budget: core crates (parse+io+core) <= 6k lines of non-test Rust; daemon+cli+mcp <= 2k. Adding requires deleting. | tokei / line count gate in CI script |

## Execution order (each step ends with evidence)
1. M2a: memory density of essential state (Node layout: inline single
   link, interner single-storage) — measure private bytes per million
2. M2b: inverted name index as accidental, derived, rebuildable state
   + differential proptest vs brute force (C2 BEFORE trusting it)
3. M3: L1 daemon skeleton + USN tail + snapshot publication + chaos
   soak through the daemon interface (not around it)
4. M4: CLI/MCP thin shells over the pipe; es.exe end-to-end benchmark
   table; strip binary; line-count gate

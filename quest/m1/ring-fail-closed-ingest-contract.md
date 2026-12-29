# [S] Enforce fail-closed auth, transactional dedup, and typed handles in metrics_ring

## Goal

Harden `rattle/metrics_ring`'s public ingest, authorization, dedup, clock, seal/flush, and configuration contracts so unauthorized cross-tenant writes, forged `moq.*`/`.self/*` telemetry, burned `batch_id`s causing silent Delta loss on transient memory backpressure, raw `u64` clock/cursor mixups, and silent `Limits` misconfiguration are unrepresentable or fail closed at the `HotRing` boundary.

Non-goals: the internal 2-slab / string-interning reshape (`/quest/m1/ring-reshape-and-live-hooks.md`) or formal theorem-level conservation proofs (`/quest/m1/ring-conservation-and-bounds-proofs.md`).

## Plan

Decided 2026-12-28 (afk, /quest-afk):
- ✅ **Move `Grant` + `PrincipalRole` authorization into `Source` and `HotRing::ingest` (whole-batch fail-closed):** Today `Source::new(emitter_id, metadata)` carries no scope grant or principal role, forcing four downstream ingest adapters to duplicate scope and reserved `moq.*`/`.self/*` checks in prose. Checking every sample and event in `HotRing::ingest` against `source.grant.allows(&scope)` and `source.role.allows_write(&scope, name)` before mutating dedup state or any series makes cross-tenant writes and reserved-namespace forgery fail closed in one proven place (alternatives: enforce auth only in HTTP/MoQ transport wrappers; drop unauthorized samples per-sample while committing the rest of the batch).
- ✅ **Transactional batch dedup with explicit `IngestOutcome` ACK contract:** Today `HotRing::ingest` commits `(emitter_id, run_id, batch_id)` to the dedup bitmap before applying samples and returns `BatchStatus::Applied` even when transient `bytes_dropped > 0` drops Delta samples — so ACKing loses Delta traffic permanently while retrying is swallowed as `Duplicate`. Deferring dedup commitment until all Delta samples are safely stored or folded (or pre-reserving / rolling back on transient backpressure) and returning `IngestOutcome::{Committed(CommitSummary), Duplicate, Backpressure(BackpressureReason), Stale, Unauthorized}` makes safe-to-ACK vs must-shed/retry explicit in the type system (alternatives: keep pre-apply dedup commitment and rely on callers to inspect `dropped > 0`).
- ✅ **Typed `CollectorTime`, `SealToken`, `HashSeed`, and structured `Limits` / `RingInitError`:** Today `HotRing::ingest(now_ms: u64, ...)` accepts a raw `u64` easily confused with `sample.timestamp_ms` (one `u64::MAX` call permanently advances `self.now_ms` and wipes the ring), `mark_flushed(cursor: u64)` silently clamps unsealed cursors, `HotRing::new(limits, 0, 0)` accepts degenerate zero SipHash keys and collapses config errors with OOM into `Option::None`, and `Limits::new` takes four positional integers without rejecting `max_series_per_scope > max_series`. Typed handles and structured errors eliminate every one of these silent operator/caller traps (alternatives: keep raw `u64` parameters and `Option<HotRing>`).

- **Authenticated `Source` & whole-batch fail-closed authorization (`rattle/metrics_ring/src/table.rt`):**
  - Change `Source::new(emitter_id: u64, grant: metrics_core::Grant, role: metrics_core::PrincipalRole, verified_metadata: Labels) -> Source`.
  - At the start of `HotRing::ingest`, validate every `SeriesGroup` scope/metric name and every `Event` scope/kind against `source.grant.allows(&scope)` and `source.role.allows_write(&scope, name)`. On any violation, return `IngestOutcome::Unauthorized` immediately without touching emitter dedup state, series, or events (incrementing `stats.unauthorized_batches`).
- **Transactional batch dedup & structured `IngestOutcome` (`rattle/metrics_ring/src/table.rt`, `emitter.rt`):**
  - Replace `BatchStatus` + flat `IngestReport` with:
    - `IngestOutcome::Committed(CommitSummary)` — dedup recorded; caller may ACK safely. `CommitSummary` carries `stored`, `folded`, `events_stored`, and explicit per-reason non-backpressure drop counts (`dropped_cardinality`, `dropped_late`, `dropped_future`, `dropped_kind`, `dropped_range`, `dropped_bytes` for cumulative/gauge/event byte refusals that do not trigger Delta `Backpressure`, `dropped_events_duplicate`, `dropped_events_limit`).
    - `IngestOutcome::Duplicate` — already committed; idempotent ACK (when `DurableFrameLog` fsyncs before `HotRing::ingest`, every `Duplicate` is guaranteed already durable).
    - `IngestOutcome::Backpressure(BackpressureReason)` — emitter table full or transient memory/budget refusal on Delta samples; dedup bitmap is **not** mutated (and any partial Delta writes from the batch are prevented by pre-checking / transactional commit, plus a read-only `can_admit` / multi-batch pre-check helper for `metrics_store`'s `DurableFrameLog` pre-append checks and atomic multi-batch HTTP ingest) so the caller MUST NOT ACK and the emitter merges forward or retries cleanly.
    - `IngestOutcome::Stale` — permanent refusal (`batch_id` older than `BATCH_WINDOW`).
    - `IngestOutcome::Unauthorized` — whole-batch auth/reserved-namespace refusal; dedup is **not** mutated.
    - `IngestOutcome::ClockJump { current_ms: u64, received_ms: u64 }` — `CollectorTime` exceeded `current_ms + max_clock_jump_ms`; dedup is **not** mutated so a corrupted or sample-derived far-future timestamp cannot silently wipe the ring (the server event loop must call explicit `HotRing::advance_clock(CollectorTime)` once its trusted OS clock source confirms an intentional large leap).
- **Typed clock, seal/flush, seed, and config errors (`rattle/metrics_ring/src/limits.rt`, `read.rt`, `seed.rt`, `table.rt`):**
  - Add `CollectorTime(u64)` (distinct from sample `timestamp_ms`) and seed `HotRing::new(limits: Limits, seed: HashSeed, initial_time: CollectorTime)` with the collector's starting clock so the first real ingest never triggers `ClockJump`, enforcing `max_clock_jump_ms` on subsequent `ingest`/`sweep` calls with explicit `HotRing::advance_clock(CollectorTime)` for intentional recovery jumps.
  - Change `HotRing::seal(&mut self) -> SealToken` and `HotRing::mark_flushed(&mut self, token: SealToken) -> Result<(), RingError>` (rejecting stale/mismatched tokens instead of silently clamping `cursor.min(self.sealed)`).
  - Add `HashSeed::new(key0: u64, key1: u64) -> Result<HashSeed, RingInitError>` rejecting degenerate `(0, 0)`.
  - Replace positional `Limits::new(u64, u32, u32, u32)` with a named `LimitsConfig` / validated builder returning `Result<Limits, LimitsError>` enforcing `max_series_per_scope <= max_series`, `max_events_per_scope <= max_events`, and `max_prefix_detail <= max_detail_series`.
  - Change `HotRing::new(limits: Limits, seed: HashSeed, initial_time: CollectorTime) -> Result<HotRing, RingInitError>` distinguishing `InsufficientMemoryBudget { required_bytes, max_bytes }` from `AllocationFailed`.
- **Verification:**
  - Preserve `#![never_panics]`, `#![total]`, and `specs/Allows.antt` fallible-allocation freedom, adding postconditions that `HotRing::ingest` never stores a sample or event outside `source.grant`.
  - Regenerate MIR hashes with `quest gate snek prove --write --affected metrics_ring`, update `rattle/metrics_ring/README.md`, and add Rust (`tests/ring.rs`), WasmGC, and LLVM wasm32 (`tests/ring.mjs`) tests covering: cross-tenant whole-batch rejection without mutating dedup, `Tenant` refusal on `moq.*` and `.self`, `Relay` permission on tenant dot-leading paths like `acme/.hidden`, `Backpressure` leaving `batch_id` uncommitted so retry succeeds without losing Delta counts, `ClockJump` refusal, recovery via `advance_clock`, and seeded `initial_time`, `CommitSummary.dropped_bytes`, `SealToken` enforcement, `(0, 0)` seed rejection, and `RingInitError::InsufficientMemoryBudget`.

## Required

- [Reshape metrics_ring with pooled overflow, string interning, unified histograms, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - establishes the 2-slab, string-interned `HotRing` layout
- [Add typed auth, range, and quality primitives to metrics_core](/quest/m0/core-auth-and-range-primitives.md) - supplies `Grant`, `PrincipalRole`, `TimeRange`, and `DataQuality`

## Related

- [Prove Delta conservation, no-fake-increase, and memory bounds for metrics_ring](/quest/m1/ring-conservation-and-bounds-proofs.md) - proves conservation, bounds, and grant-containment theorems over this hardened `HotRing`
- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - consumes `DataQuality` completeness signals and hardened `HotRing`
- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - maps `IngestOutcome::Backpressure` vs `Committed` directly to `PUBLISH` shed vs ACK

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

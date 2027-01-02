# [M] Fix multi-group counter coverage, native dedup admission, live expiry checks, and ring event pressure

## Goal

Close four data-integrity and backpressure-classification bugs uncovered by the post-`#149` audit in `metrics_store` and `metrics_ring`:

- Eliminate silent cumulative-counter double-counting when one wire batch carries multiple `SeriesGroup`s mapping to the same cumulative ring series (`Engine::cover_kind` / `Engine::first_of`).
- Enforce `dedup.native` emitter-table admission on non-HTTP writes so bursts of `> 2 * config.max_emitters` active native emitters cannot silently evict active watermarks and double-count retried deltas after a restart, while protecting `.self` telemetry from starvation.
- Fix `Expired::intact` for open-ended live subscriptions (`TimeRange::live(now_ms)`) so a backward clock correction placing `now_ms` inside a recorded expired span never bypasses expiry detection.
- Fix `HotRing::place_events` so transient `MemoryBudget` pressure from flushed series returns retryable `BackpressureReason::MemoryBudget` (HTTP 429) instead of misclassifying as `BackpressureReason::Unflushed` (permanent HTTP 413 `StoreError::Limit`).

Non-goals: the three rare restart/eviction counter cases already tracked in [issue #206](https://github.com/moq-dev/metrics/issues/206) / PR `#207`, `BlockCache` caching policy ([Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md)), or store hot-path optimization ([Fix metrics_store hot-path bugs, direct ring reads and recovery seeding](/quest/m3/perf-store-engine-and-query-path.md)).

## Plan

Decided 2027-01-02 (`Orchestrator:`, `claude-opus-5-6` advice):
- ✅ **Enforce `dedup.native.available(...)` in `Engine::admit` via `Ledger::admit(Option<&str>, ...)` and keep `dedup.native.max_emitters == config.max_emitters`:** `StoreConfig::limits()` scales `HotRing`'s `max_emitters` by `(2 * max_push_tenants + 1)` specifically because native emitters are the `+1` table; the sizing is already right and only the admission check was skipped when `envelope.owner().is_none()`. Keep replay unchanged (it installs logged decisions without re-running admission) and ensure `.self` (`own_metrics`) cannot be locked out by a full native table after restart (rejected: raising `dedup.native.max_emitters` beyond `config.max_emitters`, which only shifts the silent-eviction cliff, breaks ring sizing, and inflates checkpoints).

- **1. Multi-group cumulative coverage (`rattle/metrics_store/src/engine.rt:535-575`):**
  - `Engine::cover` currently iterates `import.batch.groups()` in wire order and `first_of` only searches a single `SeriesGroup` for `series.points[0].timestamp_ms`. If Group 0 carries a later timestamp (`t = 2000`) and Group 1 carries an earlier timestamp (`t = 1000`) for the same merged cumulative series, `first_of` returns `None` on Group 0, falls back to `last = 2000`, and Group 1 hits `coverage.get(id).is_some()` — leaving `coverage[id].first` too late so later backfills in `[1000, 2000)` silently double-count.
  - Fix `first_of` (or compute `(first, last, has_reset)` per distinct cumulative stream across `import.batch.groups()`) so every matching group for `(scope, metric, stamped labels, kind)` is scanned when locating the opening anchor.
  - Add a failing regression test first: one batch with two `SeriesGroup`s for the same cumulative series (later group first, earlier group second), followed by a historical backfill in between, asserting exact total across live + flush + restart.
- **2. Native emitter dedup admission (`rattle/metrics_store/src/engine.rt:285-315`, `rattle/metrics_store/src/dedup.rt:169-215`):**
  - Refactor `Ledger::admit` to take `owner: Option<&str>` and call it unconditionally from `Engine::admit` so neither HTTP nor native writers can bypass watermark admission. When `owner` is `None`, enforce `self.native.available(emitter_id, now_ms, self.protect_ms)` (returning `StoreError::Backpressure` when full), while reserving or isolating `.self` (`own_metrics` / `PrincipalRole::System` `.self`) so external native emitters filling `dedup.native` never lock out self-metrics after a restart.
  - Keep recovery replay unchanged (never re-run admission on logged records).
  - Add regression tests: fill `dedup.native` with active native emitters, verify the next new native emitter receives `StoreError::Backpressure` (not silent eviction), verify `.self` still admits, flush/restart/resend and verify each delta counts once, and verify a slot frees after `protect_ms`.
- **3. Open-ended live expiry check (`rattle/metrics_store/src/expiry.rt:104-115`):**
  - `Expired::intact` sets `end = range.end_ms().unwrap_or(now)`. For `TimeRange::live(now_ms)` (`start == end == now`), `start < end && span.start < end` evaluates `false` when `now_ms` falls inside an expired span after a backward clock correction, returning `Some((from, span.start))` with `span.start <= start` and bypassing expiry detection in `Reader::offered` / `Store::follow`.
  - Compute `end = range.end_ms().unwrap_or(now.max(start.saturating_add(1)))` (explicitly handling `start == u64::MAX` when a span covers `u64::MAX`), and add a MIR postcondition proving that whenever `intact` returns `Some((from, until))`, `from <= start` and `until >= end` (or `start < until` for open-ended queries).
  - Add a regression test exercising `Store::follow` / `Reader::plan` with `TimeRange::live(now_ms)` inside a recorded expired span after a backward clock correction.
- **4. Ring event pressure classification (`rattle/metrics_ring/src/event.rt:135-165`):**
  - In `HotRing::place_events`, when `event.bytes > left`, returning `BackpressureReason::Unflushed` whenever `count > 0` misclassifies a multi-event batch on an already-flushed ring (where `count` only reflects earlier events in the same batch, or where freeing pinned pre-existing events in `prefix` still cannot fit `event.bytes`), causing `Engine::apply_live` (`engine.rt:458`) to emit permanent `StoreError::Limit` (HTTP 413) instead of retryable `Backpressure` (HTTP 429).
  - Return `BackpressureReason::Unflushed` only when `count >= limits.max_events_per_scope` or when evicting remaining pinned pre-existing events in `prefix` would actually raise `left >= event.bytes`; otherwise return `BackpressureReason::MemoryBudget`.
  - Add regression tests in `tests/ring.rs` and `tests/metrics_store/` covering both multi-event batches under flushed memory pressure (must return `Backpressure` / 429, not `Limit` / 413) and genuinely pin-blocked batches (must still trigger flush via `Unflushed`).
- **5. Verification:**
  - Regenerate affected MIR (`snek prove --write --affected metrics_ring` and `metrics_store`), upload missing packages (`snek upload`), and pass `nix develop --command just ci`.

## Related

- [Fix metrics_store hot-path bugs, direct ring reads and recovery seeding](/quest/m3/perf-store-engine-and-query-path.md) - touches `metrics_store/src/engine.rt`
- [Pack Tier-1 ring memory and speed up steady-state ingest](/quest/m3/perf-ring-and-wire.md) - touches `metrics_ring`

## Hosts

- linux - Rattle proving, MIR regeneration, and confined store tests run on Linux

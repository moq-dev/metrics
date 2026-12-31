# [M] Fix metrics_ring histogram eviction/admit bugs and metrics_live group, backfill, OOM, and keyframe bugs

## Goal

Fix the verified high- and medium-severity correctness, OOM-immutability, and quality-propagation bugs in `rattle/metrics_ring` and `rattle/metrics_live` (plus `metrics_ring`'s `Mourns` spec) before `moq-metrics` (`m3/native-server-and-http.md`) and `metrics_serve` (`m3/moq-query-tracks-core.md`) serve live streaming views in production.

Non-goals: altering the `metrics_ring` slab architecture or adding new `metrics_query` operators.

## Plan

- **`metrics_ring` fixes (`rattle/metrics_ring/src/{table,series,limits,place}.rt`, `specs/Story.antt`):**
  - **Fix seeded cumulative histogram double-counting (`table.rt:747`, `specs/Story.antt:197`):** include `&& series.last_histogram.is_none()` in `HotRing::evict`'s early return (and add `⊎ ((series.last_histogram ≡ None) → ⊥)` to `Mourns` in `specs/Story.antt`) so evicting an idle seeded cumulative histogram baseline buries its tombstone instead of allowing the next sample to re-count the entire lifetime as `PointKind::Start`.
  - **Short-circuit post-`EndOfSeries` histogram baseline (`series.rt:662-664`):** in `Series::change`, short-circuit `(PointKind::Baseline, Counted::Nothing)` before calling `adapter::subtract` so an extreme sum transition (`-f64::MAX` → `+f64::MAX`) or tight heap never drops a valid post-`EndOfSeries` baseline with `Refusal::Range` / `AllocationFailed`.
  - **Fix `can_admit` / `can_admit_all` poison-pill deadlock & stale clock (`table.rt:164-175, 274-315, 375-384`):** skip future (`ts > now + max_future_ms`) and `TooLarge` (`!budget.could_hold(heap)`) Delta histograms in `delta_heap` so `can_admit` agrees with `ingest` (which drops them and commits cleanly) instead of deadlocking forever on `MemoryBudget`; pass effective `self.now_ms.max(now.unix_ms())` into `silent_emitter_at` inside `check_room`.
  - **Harden `seed_cumulative_baseline` (`table.rt:794-851`), `LimitsConfig`, and `place::remember`:** reject `start_ms > last_ms`; validate budget and copy histogram before `seat` (or roll back `seat` on failure so no orphan series leaks); call `self.touch(id)` at the end of `rebase`; require `max_symbols >= 16` in `LimitsConfig::error` (`limits.rt:91-112`) so no shared symbol class has 0 slots; guard `place::remember` (`place.rt:411`) when detail slots are disabled so `Prefix::kept` is not leaked on fallback.
- **`metrics_live` fixes (`rattle/metrics_live/src/{group,view,events,engine,limits}.rt`):**
  - **Fix `[Folded]` group stealing `max_groups` capacity (`group.rt:132-147`):** track whether the `[Folded]` group exists on `Table` (cleared on removal in `commit()`) and exclude it from `exact_groups >= self.max_groups`, eliminating permanent capacity theft and total livelock at `max_groups = 1`.
  - **Fix duplicate future `EndOfSeries` on `MetricView::load` (`view.rt:142-151`):** avoid inserting a synthetic `EndOfSeries` at `series.state.ended_ms` when `ring.points` already carries that `EndOfSeries` (especially when `ended_ms > self.now_ms`), fixing live-point eviction, aggregate corruption, and spurious `CARDINALITY_SHED` on backfill/resync.
  - **Fix `EventView::recover` double-counting on OOM (`events.rt:123-131, 157-218`):** iterate events in strictly increasing cursor order (`ring.oldest_event()` / `newer_event()`) so `self.looked` advances monotonically per accepted event (making `EventRollup::Count` idempotent across OOM retries even when `kept.len() > max_events`); stop deep-copying `Event`s inside `EventView::new` when `rollup.is_some()`.
  - **Reset `until_keyframe` when waking an idle view (`engine.rt:176-183`):** set `view.until_keyframe = 0` when `view.idle_ms.take().is_some()` on `Engine::subscribe` so a fresh subscriber re-attaching during `idle_grace_ms` receives a full keyframe instead of an undecodable delta frame.
  - **Fix `CARDINALITY_SHED` ancestor walk, `Engine::frame` OOM immutability, `OVERFLOW_FOLDED` consistency, and `EventView` scan perf:**
    - Walk `ring.prefix_parent` up to (and stopping at) the **tenant prefix** (strictly below root — never inspecting root, which accumulates drops from unrelated pruned tenants via `drop_prefix`) in both `MetricView::note_drops` (`view.rt:356-368`) and `EventView::note_drops` (`events.rt:243-256`) so intra-tenant drops stamped on a parent prefix before a child is created still propagate `CARDINALITY_SHED` without breaking cross-tenant isolation.
    - Advance `view.next_ms` in `Engine::frame` (`engine.rt:238-244`) **after** `view.frame(&config)` succeeds (or returns `TypeMismatch`), leaving `next_ms` and `engine.next_due(None)` untouched on `Allocation` refusal.
    - Keep `OVERFLOW_FOLDED` / `meta.folded` set in `EventView::quality` (`events.rt:289-291, 315`) while the `[Folded]` row remains active in `counts.table`, and align `MetricView`'s `folded` / `mismatched` tracking (`view.rt:205, 299, 372`) with active series (or document the ring-TTL contract explicitly).
    - Replace `EventView::advance` / `frame`'s permanent `0..counts.table.bound()` full-arena scan (`events.rt:263-273, 309-314`) with active-group tracking / `Wheel` staleness, add explicit upper bounds in `LiveConfig::check` (`limits.rt:28-36`), and verify series key generation in `MetricView::Index` (`view.rt:27`).
- **Verification:**
  - Add targeted regression tests in `tests/ring.rs`, `tests/metrics_live.rs`, and wasm32 parity suites covering every bug above (including checking `engine.next_due(None)` in `a_refused_allocation_leaves_all_views_as_they_were` and sweeping OOM on `EventView::recover` with `max_events = 2` and >4 events).
  - Regenerate and upload MIR for `metrics_ring`, `metrics_live`, and downstream crates; pass `nix develop --command just ci`.

## Related

- [Sans-IO MoQ query track router and timed group framing (metrics_serve)](/quest/m3/moq-query-tracks-core.md) - wraps `metrics_live` frames onto timed MoQ tracks
- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts `metrics_ring` and `metrics_live`
- [Deterministic crash, clock-jump, and HA simulation harness (tests/sim)](/quest/m2/deterministic-crash-and-ha-simulator.md) - exercises ring seeding, eviction, and live handoff under faults

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux

# [S] Close tenant isolation and contract gaps in metrics_live, metrics_ring, metrics_query, and metrics_wire

## Goal

Fix the tenant-isolation regressions, expiry/admission mismatches, and validate-before-allocate gaps uncovered while auditing `#121` and `#123`:
- Eliminate cross-tenant `CARDINALITY_SHED` leakage in `TailView::advance` (`rattle/metrics_live/src/tail.rt`) and the global cross-tenant event scan in `EventView::look` (`rattle/metrics_live/src/events.rt`).
- Align `HotRing::can_admit` / `check_room` with `ingest`'s reclaimable-expiry semantics, enforce `keep_unflushed` across `HotRing::expire` idle/window eviction, and fix `seed_cumulative_baseline` tight-budget rebase (`rattle/metrics_ring/src/table.rt`).
- Restore pre-allocation limit checks (`metrics_query::Plan::track_name`, `metrics_live::Frame::decode`), fix `Tally::idle_until`, share `metrics_core::Scope::depth`, and curb nested pre-reservation stacking + uncharged trie nodes in `metrics_wire`.

Non-goals: Tier-1 ring memory-layout compaction or `metrics_live` inverted view routing (owned by [Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead](/quest/m3/perf-ring-and-wire.md) and [Eliminate O(V) fan-out, histogram churn, and wheel pile-up in metrics_live](/quest/m3/perf-live-views.md)), or capacity-pressure unflushed retention (tracked in [moq-dev/metrics#141](https://github.com/moq-dev/metrics/issues/141)).

## Plan

- **1. Restore tenant isolation in `metrics_live` (`rattle/metrics_live/src/{tail,events,view,frame,tally}.rt`):**
  - Fix `TailView::advance` (`tail.rt:219-236, 435-445`) to stop ancestor drop-watermark walks strictly below `ring.root_prefix()`, reusing the tenant-bounded `drops()` helper (`view.rt:242-265`) so pruned tenants' drops folded onto root (`""`) never leak `CARDINALITY_SHED` into unrelated tenants' `TailFrame`s or live-tail streams.
  - Replace `EventView::look`'s global ring scan (`events.rt:93-107`, currently `O(V * E * log E)` across every event of every tenant on subscribe/recovery) with a prefix-scoped cursor-monotonic walk: traverse the single prefix's cursor-ordered event list directly for `ScopeKind::Exact`, and perform a bounded k-way cursor merge over matching selector prefixes for `ScopeKind::Recursive`, preserving monotonic `self.looked` OOM idempotency while restoring `O(matching_events)` tenant cost isolation.
  - Validate `Frame::decode` (`frame.rt:180-192`) headers and payload slices (`has_text`/`has_groups`/`has_events`) on `&[u8]` before allocating/copying `owned`, so malformed frames return `QueryError::Invalid` even under OOM.
  - Make `Tally::idle_until` (`tally.rt:90-94`) check `!self.pending.is_empty()` so `has_news() == true` never coincides with `idle_until() == u64::MAX`.
- **2. Unify ring admission/expiry & `keep_unflushed` idle retention (`rattle/metrics_ring/src/table.rt`):**
  - Share one clock-aware reclaimability predicate between `HotRing::can_admit` / `check_room` (`table.rt:311-316`) and `ingest`'s `expire()` (checking reclaimable idle series and expired events at `self.now_ms.max(now.unix_ms())` with early exit once `left + reclaimable >= bytes`), so durable callers gating WAL writes on `can_admit` cannot stall on Delta histograms when the ring holds reclaimable expired state.
  - Respect `LimitsConfig::keep_unflushed` inside `HotRing::expire` (`table.rt:341-362`): never evict an idle series or aged event carrying `cursor > self.flushed` before flush completes (complementing the capacity-pressure boundary in [moq-dev/metrics#141](https://github.com/moq-dev/metrics/issues/141)).
  - In `seed_cumulative_baseline` (`table.rt:811-819`), credit an existing `last_histogram`'s bytes before checking budget on rebase (eliminating 2× peak budget demand). Preserve `forgotten_ms` advancement on refusal (documented in `rattle/metrics_ring/README.md` as the double-count guard relied on by `Engine::catch_up` and `seed_page`).
- **3. Pre-allocation limit checks & nested reservation bounds (`rattle/metrics_core`, `rattle/metrics_query`, `rattle/metrics_wire`):**
  - Expose `Scope::depth(&self) -> u8` on `metrics_core::Scope` (`rattle/metrics_core/src/scope.rt:75-78`) and delete `metrics_query/src/ast.rt:169, 380-390`'s duplicate `scope_depth()` scan.
  - Restore the pre-allocation length check in `metrics_query::Plan::track_name` (`canonical.rt:84-94`): reject `prefix.len() + TRACK_PATH.len() > MAX_TRACK_BYTES` before `encode(false)` and check total encoded length before building `out`, preserving `QueryError::Limit` under OOM.
  - Curb nested pre-reservation stacking in `metrics_wire/src/codec.rt:402-411, 520-532, 612-629` (tracking remaining unreserved input bytes or capping initial nested reservations before geometric growth) and charge transient `Dictionary` trie nodes (`codec.rt:671-677`) against `DecodeBudget`, lowering worst-case decoder amplification from `91x` and tightening `tests/metrics_wire.rs` `HeapLimit` ceilings accordingly.
- **4. Verification:**
  - Add regression tests: pruned-tenant root drop does not mark another tenant's `TailView`; `EventView::recover` visits only matching-prefix events (allocation/step check with unrelated tenant noise); `HotRing::expire` preserves unflushed idle series/events when `keep_unflushed` is set; `can_admit` admits Delta histograms when expired state frees sufficient budget; `Plan::track_name` and `Frame::decode` return `Limit`/`Invalid` under OOM; and `seed_cumulative_baseline` rebases within 1× budget while still guarding refused baselines against double-counting.
  - Regenerate and publish MIR across affected crates; pass `nix develop --command just ci`.

## Related

- [Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead](/quest/m3/perf-ring-and-wire.md) - touches `metrics_ring` and `metrics_wire` hot paths
- [Eliminate O(V) fan-out, histogram churn, and wheel pile-up in metrics_live](/quest/m3/perf-live-views.md) - touches `metrics_live` views and `Frame::decode`
- [metrics_ring: capacity pressure can evict acknowledged unflushed points](https://github.com/moq-dev/metrics/issues/141) - tracks the capacity-pressure half of `keep_unflushed`

## Hosts

- linux - Rattle proving, MIR regeneration, and full suite execution require Linux

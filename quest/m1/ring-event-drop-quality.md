# [S] Track per-prefix event-drop watermarks in metrics_ring and flag CARDINALITY_SHED in metrics_live

## Goal

Track a rollback-safe per-prefix event-drop watermark in `rattle/metrics_ring` (propagated to parents on prefix pruning and exported via `HotRing`) and wire it into `rattle/metrics_live::EventView` so live raw-event and event-count views flag `DataQuality::CARDINALITY_SHED` on prefix-scoped event drops without contaminating metric views or unrelated tenants.

Non-goals: tracking exact per-tenant dropped-event counts (global `Stats::events_dropped` stays the exact ring-wide counter), emitting an `IngestDelta::EventDropped` queue variant in the failure path, reusing `last_cardinality_drop_ms` (which would contaminate metric views), or changing `Journal::Op::Marks`.

## Plan

- **Per-prefix event-drop watermark & rollback-safe post-commit stamping (`rattle/metrics_ring`):**
  - Add `pub last_event_drop_ms: Option<u64>` (initialized to `None`) and a monotonic per-prefix drop sequence `pub last_event_drop_seq: u64` (initialized to `0`, stamped from `self.stats.events_dropped` immediately after `refuse_event` increments it) to `Prefix` beside `last_overflow_ms` and `last_cardinality_drop_ms` (`rattle/metrics_ring/src/prefix.rt:73-98`).
  - Propagate both fields up to the parent in `unlist_child` (`rattle/metrics_ring/src/tables.rt:109-119`, called from `Tables::drop_prefix` at `tables.rt:406-416`) via `later(prefix.last_event_drop_ms, event_drop_ms)` and `prefix.last_event_drop_seq.max(event_drop_seq)`. `specs/Tables.antt:123-163,225-226` (`SameShape`, `Stays`, `UnlistsChild`, `SameEnds`) do not depend on watermark fields, keeping `drop_prefix`'s invariant proof (`proofs/Accounts.antt:211-229`) intact.
  - Expose three `no_more` accessors on `HotRing` (`rattle/metrics_ring/src/read.rt:157-160`):
    - `pub fn last_event_drop_ms(&self, key: PrefixKey) -> Option<u64>`
    - `pub fn last_event_drop_seq(&self, key: PrefixKey) -> u64`
    - `pub fn window_ms(&self) -> u64` (needed for raw-event keyframe horizon checks)
    Export all three in `rattle/metrics_ring/snek.toml` (beside lines 56-57) and `rattle/metrics_live/snek.toml` (beside line 75).
  - **Rollback safety & `Refusal::Late` exclusion (`rattle/metrics_ring/src/{tables.rt,event.rt,table.rt}`):**
    - Do **not** mark `Refusal::Late` (out-of-window or future timestamps at `event.rt:107-109`) as `CARDINALITY_SHED`; only mark capacity/cardinality/budget drops (`reached.refusal` in `stage_event` at `event.rt:113-114` and `append_event == false` in `store_events` at `event.rt:151-152`, matching sample drops at `table.rt:591-597,621-623`). Keep `Refusal::Late` incrementing `Stats::events_dropped` and `CommitSummary::dropped_events_limit` via `refuse_event` without stamping any prefix.
    - Because `stage_events` runs *before* `self.commit(log)` (`table.rt:459-463`), do not mutate prefix watermarks during `stage_events`. Instead, stage held `PrefixSlot`s for non-`Allocation`, non-`Late` limit-dropped events alongside `StoredEvent`s (e.g. a `StagedEvent::{Store(StoredEvent), Dropped(PrefixSlot)}` entry under the existing `batch.events().len()` reservation) and release every held slot on `Refusal::Allocation` rollback (`event.rt:75-78`) so rolled-back batches leak zero marks and zero held prefixes.
    - Add a `no_more` `mark_event_drop(prefixes, node, now_ms, seq)` helper and `Tables::mark_event_drop(&mut self, node: PrefixSlot, now_ms: u64, seq: u64)` beside `set_marks` (`tables.rt:148-151,430-434`) preserving `Swaps specs.tables.Stays` + `SameEnds` (`Aside` + `Scopes` on `Tables`, with an invariant proof in `proofs/Accounts.antt` mirroring `tables-impl-Tables-set_marks-invariant_of-self` at lines 312-320). Call `refuse_event` and `self.tables.mark_event_drop(node, self.now_ms, self.stats.events_dropped)` post-commit inside `store_events` (`event.rt:143-155`) before `self.release(node)` (so if `release` prunes `node`, `drop_prefix` immediately hands the new watermark to its parent).
    - Because event drops stamp post-commit, `Journal::Op::Marks` stays unchanged (avoiding churn across `proofs/References.antt:102`, `proofs/Texts.antt:743`, and `proofs/Theory.antt:53,108`), while `stage_events` preserves `Thins` and `store_events` preserves `Tidies` for `proofs/Frames.antt:470-550`.
- **Wire scoped event-drop quality into `EventView` (`rattle/metrics_live`):**
  - Store `dropped_ms: Option<u64>`, `drop_seq: u64`, `seen_drop_seq: u64`, `drops_seen: Option<u64>`, and cached `window_ms: u64` (`ring.window_ms()`) on `EventView` (`rattle/metrics_live/src/events.rt:48-64`).
  - Add `EventView::note_drops(&mut self, ring: &HotRing, plan: &AuthorizedPlan)` gated on `ring.stats().events_dropped` (O(1) early return when `self.drops_seen == Some(drops)`), walking `nearest` / `next_below` like `MetricView::note_drops` (`rattle/metrics_live/src/view.rt:356-367`): update `dropped_ms` via max over `ring.last_event_drop_ms(prefix)` and `drop_seq` via max over `ring.last_event_drop_seq(prefix)`, breaking when `ring.prefix_scope(top) != Some(plan.scope().prefix())` so existing sibling prefixes stay isolated while uncreated or pruned prefixes inherit the nearest ancestor's watermark.
  - Call `view.note_drops(ring, plan)` in `EventView::new` (`events.rt:110-125`) and initialize `view.seen_drop_seq = view.drop_seq` so pre-subscribe drops do not flag initial count-rollup frames or raw-event delta frames (while pre-subscribe drops within `window_ms` still flag the initial raw-event keyframe).
  - Update `Shared::advance` (`rattle/metrics_live/src/engine.rt:91-95`) and `EventView::advance` (`events.rt:236-249`) to pass `(ring, &self.plan, is_due)` and invoke `if is_frame_due { self.note_drops(ring, plan); }` **before** the `let Some(counts) = &mut self.counts else { return; };` early return so both raw-event and count-rollup views refresh watermarks when due.
  - Update `EventView::quality` (`events.rt:264-267`) and `EventView::frame` (`events.rt:274-303`) with exact per-mode semantics:
    - **Count rollups (`events(...) | count | every 1s`) & raw-event delta frames:** flag `DataQuality::CARDINALITY_SHED` iff scoped `self.drop_seq > self.seen_drop_seq` (alongside `self.is_shed`), advancing `self.seen_drop_seq = self.drop_seq` in `EventView::frame` only after frame serialization succeeds (keeping retry-on-OOM atomic). This captures repeated and same-millisecond drops straddling frame boundaries without sticking across subsequent clean frames.
    - **Raw-event keyframes (`counts.is_none() && is_keyframe`):** flag `DataQuality::CARDINALITY_SHED` while `self.dropped_ms.map_or(false, |at| at.saturating_add(self.window_ms) > self.now_ms)` (matching `table.rt:354` event retention and `MetricView::quality`'s strict `>` horizon at `view.rt:373`), alongside `self.cut.is_some()`, `self.is_shed`, and `self.drop_seq > self.seen_drop_seq`.
  - Document in both `rattle/metrics_ring/README.md` (`Completeness`, line 82) and `rattle/metrics_live/README.md` (lines 47-51) that the per-prefix watermark is a coarse quality signal (not an exact per-tenant drop count, unlike global `Stats::events_dropped`), and remove the gap note at `rattle/metrics_live/README.md:51`.
- **Verification:**
  - Keep fail-closed `("", no_more)` `specs/Allows.antt` policies across both crates (adding only genuinely allocating/dropping helpers such as `StagedEvent::impl-Drop` if needed; keeping the new `HotRing` accessors and `mark_event_drop` proven `no_more`).
  - Add Rust + wasm32 contract tests (`tests/ring.rs` beside line 2316, `tests/ring.mjs` beside line 214, `tests/metrics_live.rs` beside `has_refused` at line 571, and `tests/metrics_live.mjs`) covering: batch rollback on `Backpressure`/`Refusal::Allocation` leaking zero watermarks or held prefixes, `Refusal::Late` (past and future) exclusion, exact/direct/recursive/ancestor/sibling isolation, prune-to-parent handoff, repeated and same-millisecond drops across frame boundaries, count-rollup vs raw-event delta vs raw-event keyframe horizon clearing (including `now_ms == dropped_ms + window_ms - 1` vs `dropped_ms + window_ms`), sustained shedding under ring bounds, OOM-injection sweeps, and metric-view non-contamination.
  - Regenerate and publish MIR (`quest gate snek prove --write --affected metrics_ring`, `quest gate snek upload`) and pass `nix develop --command just ci`.

## Closes

- [metrics_ring: mark dropped events per prefix so live event views can flag CARDINALITY_SHED](https://github.com/moq-dev/metrics/issues/80)

## Related

- [Close metrics_core contract gaps, type CoreError, and share seeded SipHash-1-3](/quest/m1/core-contracts-and-seeded-hash.md) - shares `rattle/metrics_ring` and MIR regeneration
- [Tier 2 micro-block durability and Tier 3 cold object-store (metrics_store)](/quest/m2/object-store-cold-tier.md) - downstream consumer of `metrics_ring`

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux

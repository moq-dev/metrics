# [M] Unified 3-tier range query reader and live handoff (metrics_store)

## Goal

Extend `rattle/metrics_store` (`src/query.rt`) with the unified 3-tier range query executor that selects optimal rollup resolution, filters crash-superseded compacted rollup blocks via `replaces` hashes, merges monoid rollup blocks across Tier 3 → Tier 2 → Tier 1 (`metrics_ring`), and transitions open-ended queries cleanly onto `metrics_live` incremental views with zero gaps or double-counted boundary points.

Non-goals: Tier 2 micro-block durability, crash recovery, or Tier 3 cold object-store writes/caching (`/quest/m2/object-store-cold-tier.md`), MoQ track serving (`/quest/m3/moq-query-tracks-core.md`), or HTTP API routing (`/quest/m3/native-server-and-http.md`).

## Plan

- **Unified 3-tier range reader & live handoff (`rattle/metrics_store/src/query.rt`):**
  - Acquire runtime reader leases before scanning blocks and release them in `do { ... } finally { ... }` on success, cancellation, or error. Use the compactor's PCM ghost tokens to prove each live reader has a lease. Read cached `ArcTail<BlockHeader, u8>` blocks through their `KeyedOnce` indexes.
  - Bound scratch memory per query. Once `kixel-ai/snek#661` lands, use `arena::Arena` with O(1) `reset()`.
  - Given a canonical `metrics_query` v2 `Plan` over `Time(start..end)`:
    1. **Exact resolution selection:** choose the coarsest retained resolution `R` that **evenly divides both `step` and `rate_window`** (with `rate_window >= R` whenever a windowed rate/increase is requested). If no coarser rollup evenly divides both (e.g. `rate(10s) | every 1m`, or `every 90s`), fall back to `raw`, or return an explicit `ResolutionUnavailable` error if `raw` retention has already expired for part of the requested range (never silently substituting a 1m average for a 10s rate). For the recent uncompacted tail where `1m`/`1h` rollup blocks have not yet closed, transparently scan raw blocks.
    2. **Atomic superseded-block filtering & monoid merge:** collect all `replaces` block hashes from visible compacted rollup block footers in the queried range and skip any input block whose hash is superseded before applying the commutative rollup monoid (preventing double-counting when compaction crashes between uploading the merged block and deleting its inputs). Stream block ranges from Tier 3 (object store via local LRU cache) → Tier 2 (local LSM) → Tier 1 (`metrics_ring`), evaluating label predicates via `metrics_query`'s proven `Plan::matches_labels` and `metrics_block` postings, deduplicating overlapping raw metric boundaries by `(series, ts_ms)` and structured events strictly by `(scope, emitter_id, seq)`, and advancing a monotonic watermark `handoff_ms`.
    3. **Live tail handoff:** for open-ended queries (`end = None`), attach a `metrics_live` incremental view starting strictly past `handoff_ms` so the caller receives a single unbroken, strictly monotonic stream of frames from history into 1s live updates.
- **Proofs & verification:**
  - Prove `#![never_panics]` on the superseded-block `replaces` filter, resolution selector (`R | step && R | window`), and boundary watermark state machine (no duplicate or skipped boundary timestamps across Tier 3 → Tier 2 → Tier 1 handoff, and no dropped same-ms events).
  - Integration-test crash-interrupted Tier 3 rollup compaction (`A`, `B`, and `C` replacing `{A, B}` all visible simultaneously), `rate(10s) | every 1m` resolution fallback/error behavior, and seamless history-to-live range stitching against an in-memory reference oracle.

## Required

- [Tier 2 micro-block durability and Tier 3 cold object-store (metrics_store)](/quest/m2/object-store-cold-tier.md) - provides Tier 2 micro-blocks, Tier 3 cold store, and local LRU block cache
- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - live tail handoff target and `metrics_query` v2 execution

## Related

- [Sans-IO MoQ query track router and timed group framing (metrics_serve)](/quest/m3/moq-query-tracks-core.md) - maps the stitched frame stream onto timed MoQ groups
- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - exposes stitched range queries over HTTP/JSON

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

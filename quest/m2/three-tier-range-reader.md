# [M] Unified 3-tier range query reader and live handoff (metrics_store)

## Goal

Extend `rattle/metrics_store` (`src/query.rt`) with the unified 3-tier range query executor that selects optimal rollup resolution, filters crash-superseded compacted rollup blocks via `replaces` hashes, merges monoid rollup blocks across Tier 3 → Tier 2 → Tier 1 (`metrics_ring`), and transitions open-ended queries cleanly onto `metrics_live` incremental views with zero gaps or double-counted boundary points.

Non-goals: Tier 2 micro-block durability, crash recovery, or Tier 3 cold object-store writes/caching (`/quest/m2/object-store-cold-tier.md`), MoQ track serving (`/quest/m3/moq-query-tracks-core.md`), or HTTP API routing (`/quest/m3/native-server-and-http.md`).

## Plan

- **Unified 3-tier range reader & live handoff (`rattle/metrics_store/src/query.rt`):**
  - Own the runtime reader-lease table (`BTreeMap<BlockHash, usize>` / `BTreeSet<BlockHash>`) passed into `metrics_compact`'s retention pruner, acquire reader leases before scanning blocks, and release them in `do { ... } finally { ... }` on success, cancellation, or error. Keep lease safety at the Tier-A proof bar here (`#![never_panics]`, `#![total]`, `no_more` read paths, `Grant` containment, plus deterministic lease-safety tests against `metrics_compact`'s proven lease-safe pruner); the `std::algebra` PCM reader-lease token proof is deferred to `/quest/m4/store-pcm-reader-lease-proofs.md` after `metrics_server` integration. Bound scratch memory per query.
  - Given a canonical `metrics_query::AuthorizedPlan` (v3) over a validated half-open `metrics_core::TimeRange` (`Closed { start_ms, end_ms }` or `Live { start_ms }`):
    1. **Exact resolution selection & signal type check:** check `SignalOperatorMatrix::check` against matched series (skipping wrong-kind series and setting `DataQuality::TYPE_MISMATCH_SKIPPED` when valid matching series exist, and failing with `QueryError::TypeMismatch` when zero matched series have a usable kind) and choose the coarsest retained resolution `R` that **evenly divides both `step` and `rate_window`** (with `rate_window >= R` whenever a windowed rate/increase is requested). If no coarser rollup evenly divides both (e.g. `rate(10s) | every 1m`, or `every 90s`), fall back to `raw`, or return an explicit `ResolutionUnavailable` error if `raw` retention has already expired for part of the requested range (never silently substituting a 1m average for a 10s rate). For the recent uncompacted tail where `1m`/`1h` rollup blocks have not yet closed, transparently scan raw blocks.
    2. **Atomic superseded-block filtering & scoped completeness propagation:** collect all `replaces` block hashes from visible compacted rollup block footers in the queried range and skip any input block whose hash is superseded before applying the commutative rollup monoid (preventing double-counting when compaction crashes between uploading the merged block and deleting its inputs). Also skip a raw block whose sources other visible raw blocks cover (`Provenance::covers`), as `metrics_compact` merges no flush that came twice. Stream block ranges from Tier 3 (object store via local LRU cache) → Tier 2 (local LSM) → Tier 1 (`metrics_ring`), evaluating label predicates via `Plan::matches_labels` and `metrics_block` postings, deduplicating overlapping `Gauge` boundaries by `(series, ts_ms)`, deduplicating `Counter`/`ExpHistogram` points by per-epoch `cursor_spans` and `import_batch_hashes` and summing/merging distinct points sharing `(series, ts_ms)`, deduplicating structured events strictly by `(scope, emitter_id, run_id, seq)`, unioning **only** the per-scope-prefix `DataQuality` entries whose prefix matches or covers the queried `ScopeSelector`, and advancing a monotonic half-open watermark `handoff_ms`.
    3. For `TimeRange::Live`, attach a `metrics_live` incremental view starting at `[handoff_ms, +inf)` so the caller receives a single unbroken, strictly monotonic stream of frames (each carrying scoped `DataQuality`) from history into 1s live updates.
  - **Authorized raw-series scan for `metrics_promql` & root operators (`scan_raw_series`):** expose a separate `Grant`-authorized range reader (`scan_raw_series(grant: &Grant, selector: Option<ScopeSelector>, name_filter, label_predicates, range: TimeRange, step, window, operator)`), where `selector == None` scans all scopes including root overflow and requires `Grant::Root`. Apply the same resolution selection using step and window. Use rollups only for aligned intervals and operators answerable from their summaries. Require raw points for `irate` and other sample-dependent operations. Return `ResolutionUnavailable` if any requested interval lacks a compatible resolution. The reader enforces `Grant` containment, preserves `overflow_class` / folded label flags, and returns scoped `DataQuality` while bypassing v3 pipeline aggregation and `SignalOperatorMatrix` so `metrics_promql` can evaluate unaggregated counters (`node_cpu_seconds_total`), `irate`, binary vector joins, and `{__name__=~"..."}` regex selectors.
- **Proofs & verification:**
  - Prove `#![never_panics]` on the superseded-block `replaces` filter, resolution selector (`R | step && R | window`), and boundary watermark state machine (no duplicate or skipped boundary timestamps across Tier 3 → Tier 2 → Tier 1 handoff, and no dropped same-ms or post-restart events).
  - Integration-test crash-interrupted Tier 3 rollup compaction (`A`, `B`, and `C` replacing `{A, B}` all visible simultaneously), `rate(10s) | every 1m` resolution fallback/error behavior, and seamless history-to-live range stitching against an in-memory reference oracle.
  - Test per-prefix quality isolation, mixed-kind skips vs pure type errors, folded labels, raw counters and root-only reads. Check aligned `increase` across retention tiers and `ResolutionUnavailable` for `irate` after raw expiry.

## Required

- [Tier 2 micro-block durability and Tier 3 cold object-store (metrics_store)](/quest/m2/object-store-cold-tier.md) - provides Tier 2 micro-blocks, Tier 3 cold store, and local LRU block cache

## Related

- [Sans-IO MoQ query track router and timed group framing (metrics_serve)](/quest/m3/moq-query-tracks-core.md) - maps the stitched frame stream onto timed MoQ groups
- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - exposes stitched range queries over HTTP/JSON
- [Prove metrics_store reader-lease safety with std::algebra PCM tokens](/quest/m4/store-pcm-reader-lease-proofs.md) - adds Tier-B PCM reader-lease proofs after `metrics_server` integration stabilizes the reader API

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

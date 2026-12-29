# [M] Incremental materialized views for 1-second live tracks (metrics_live)

## Goal

Ship `rattle/metrics_live`: the Tier 1 streaming query engine that attaches to `metrics_ring` updates and maintains incremental materialized views (O(1) per-sample folds for invertible aggregates and O(log n) ordered indexes for `topk`/`min`/`max`) for every active query subscription, emitting compact binary delta/snapshot frames every step (e.g. 1 second) without rescanning raw series.

Non-goals: historical block scanning (`/quest/m2/three-tier-range-reader.md`) or MoQ wire transport (`/quest/m3/moq-query-tracks-core.md`).

## Plan

Decided 2026-12-28 (afk, /quest-afk):
- ✅ **Compile-time `AuthorizedPlan`, `SignalOperatorMatrix`, `DataQuality` frames, seeded view keying, and `(scope, emitter_id, run_id, seq)` event dedup:** Requiring `AuthorizedPlan` prevents unauthorized view execution; enforcing `SignalOperatorMatrix` fails loud (`TypeMismatch`) on e.g. `rate()` on a gauge or `avg` on a histogram; keying shared views on `canonical_bytes` with `SeededState` SipHash-1-3 eliminates FNV-1a collisions; emitting `metrics_core::DataQuality` flags on every frame eliminates silent incomplete results under overflow; and including `run_id` in event dedup prevents post-restart event loss when `seq` resets to `1` (alternatives: accept unchecked `Plan`, ignore type mismatches, key views by unseeded FNV-1a, or omit completeness flags).

- **Incremental operator pipeline (`rattle/metrics_live/src/view.rt`):**
  - Compile a canonical `metrics_query::AuthorizedPlan` (v3 `QueryKind::Metrics` with required metric name, explicit aggregate, and orthogonal grouped `topk`, or `QueryKind::Events`) into a stateful incremental pipeline. Check `SignalOperatorMatrix::check` against matched series' `SeriesKind`: when valid matching series exist alongside mismatched-kind series (e.g. one tenant pushes a gauge under a shared counter metric name in a cross-tenant operator view), skip and count the mismatched series and flag `DataQuality::TYPE_MISMATCH_SKIPPED` so one tenant can never DoS cross-tenant views or alerts; fail with `QueryError::TypeMismatch` when all matched series fail the matrix (zero usable series). Backfill by traversing matching prefixes via `metrics_ring`'s `first_child`/`next_sibling` tree and walking **both** `first_series` and `first_overflow` (plus `first_event` for event plans), then attach to `IngestDelta` (covering exact series, overflow series, and `EventStored`/`EventEvicted`), matching labels via `metrics_query`'s proven `Plan::matches_labels`. If a bounded `IngestDelta` buffer reports `lagged`, rebuild affected views from the prefix index and flag `DataQuality::LATE_OR_LAGGED` so TTL sweeps can never leave stale rows behind.
  - **Per-series rate/delta operator:** maintains a tiny sliding window over `(ts, start_ms, value)` so each incoming `IngestDelta` computes the updated `rate`/`increase` (for counters), interval bucket `increase` merge (for `ExpHistogram` — no `rate` on histograms), or gauge `delta` in O(1), clearing immediately on `EndOfSeries` or expiring stale series to 0 once silence exceeds the query's staleness window.
  - **Grouped fold operator:**
    - Invertible folds (`sum`, `count`, `avg`, and merged sparse `metrics_sketch::ExpHistogram` buckets for `histogram_quantile`) update in **O(1)** on `(old_contrib, new_contrib)` deltas.
    - Non-invertible extrema (`min`, `max`) maintain a bounded ordered multiset per group (`O(log m)` insert/retract, or rescan of the bounded group on retraction) so expiring the series holding the current max/min updates accurately.
    - Group cardinality is bounded with deterministic out-of-band overflow folding (`GroupValue::Exact(String) | GroupValue::Folded`) for Delta groups and explicit overflow counting, preserving out-of-band folded labels from `metrics_ring` without colliding with literal `"__other__"` strings.
  - **Live Top-K & fallible stdlib collections:** maintain the full bounded group table (via **`BTreeMap::try_put`** or a fixed-capacity seeded slab table — avoiding stdlib `HashMap` until a future `snek` pin includes fallible `HashMap::try_*` from `kixel-ai/rattle#3`) alongside an ordered index (`BTreeMap<(OrderKey, GroupId)>` via **`BTreeMap::try_put`** and `BTreeSet::try_put`, both proven OOM-abort-free under `specs/Allows.antt` `fallible_allocations` on the current pin and verified on `mir2llvm` wasm32) using **named `Ord` impls** (`impl Ord for GroupRank as ByValue` / `as ByName`) + `#[keyed_by(...)]` instead of duplicated wrapper newtypes, emitting the top-K prefix on each tick so when `#1` drops or expires, `#K+1` promotes cleanly with zero missing rows.
  - **Structured event stream operator:** filters and forwards matching live `Event`s (e.g. session outcomes) deduplicated by `(scope, emitter_id, run_id, seq)` with optional per-step summary rollups.
- **Output frame encoding & completeness metadata (`rattle/metrics_live/src/frame.rt`):**
  - Emit periodic full keyframes (for late joiners / group boundaries) and compact delta frames (only changed rows/groups since the previous tick) in a flat columnar layout (header offsets into the frame’s `Vec<u8>` + 8-byte-aligned little-endian numeric columns + a single UTF-8 string table + parallel `folded_mask` bitset distinguishing `GroupValue::Folded` from exact strings + explicit `metrics_core::DataQuality` flags: `EXACT`, `OVERFLOW_FOLDED`, `OVERFLOW_EXCLUDED` when active overflow in the queried scope/ancestor cannot satisfy label predicates or an `Exact` selector, `CARDINALITY_SHED`, `LATE_OR_LAGGED`, `TYPE_MISMATCH_SKIPPED`) so steady-state 1s dashboard streams stay tiny, never present degraded totals as exact, and decode in one WASM boundary call in `@moq/metrics`.
  - Reference-count shared canonical views keyed by `canonical_bytes` under `SeededState` SipHash-1-3 (never unseeded FNV-1a): multiple subscribers to the same canonical query share one view instance, and the view tears down cleanly after a short idle grace once demand drops to zero.
- **Proofs & verification:**
  - Prove `#![never_panics]`, OOM-abort freedom under `specs/Allows.antt` (`fallible_allocations` on view admission/growth/frame allocation, `no_more` on read-only rank/lookup helpers), `CallsNeverPanic`/`CallsEnd` on `IngestDelta` observer hooks, and exact equivalence between incremental view output and brute-force batch evaluation over the underlying `metrics_ring` state using `with_maps`/`Ordered`/`BTree`/`bytes` stdlib rulesets and `PREFIX-default_tactic` (differential oracle test across random streams with resets, `EndOfSeries`, staleness expiration, falling top-K leaders, expiring `min`/`max` holders, pure `TypeMismatch` rejection vs mixed-tenant `TYPE_MISMATCH_SKIPPED` isolation, `GroupValue::Folded` round-trip, `DataQuality::OVERFLOW_EXCLUDED` signaling on filtered overflowed scopes, post-restart `run_id` event survival, and series churn).
  - Benchmark per-sample update cost and 1s tick latency at 10,000 active series × 20 concurrent live views (targeting sub-millisecond ticks).

## Required

- [Enforce fail-closed auth, transactional dedup, and typed handles in metrics_ring](/quest/m1/ring-fail-closed-ingest-contract.md) - supplies hardened `HotRing`, `first_series`/`IngestDelta` hooks, and prefix `DataQuality` watermarks
- [Enforce fail-closed query grammar, typed AuthorizedPlan, and anti-DoS limits (metrics_query v3)](/quest/m1/query-fail-closed-and-typed-auth.md) - supplies v3 `AuthorizedPlan`, `SignalOperatorMatrix`, and proven `Plan::matches_labels`

## Related

- [Unified 3-tier range query reader and live handoff (metrics_store)](/quest/m2/three-tier-range-reader.md) - hands historical queries off cleanly into this live tail
- [Sans-IO MoQ query track router and timed group framing (metrics_serve)](/quest/m3/moq-query-tracks-core.md) - wraps each live view as a cached MoQ timed track

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

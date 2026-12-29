# [M] Incremental materialized views for 1-second live tracks (metrics_live)

## Goal

Ship `rattle/metrics_live`: the Tier 1 streaming query engine that attaches to `metrics_ring` updates and maintains incremental materialized views (O(1) per-sample folds for invertible aggregates and O(log n) ordered indexes for `topk`/`min`/`max`) for every active query subscription, emitting compact binary delta/snapshot frames every step (e.g. 1 second) without rescanning raw series.

Non-goals: historical block scanning (`/quest/m2/object-store-cold-tier.md`) or MoQ wire transport (`/quest/m3/moq-query-tracks.md`).

## Plan

- **Incremental operator pipeline (`rattle/metrics_live/src/view.rt`):**
  - Compile a canonical `metrics_query` v2 `Plan` (`QueryKind::Metrics` with orthogonal `aggregate` + `topk`, or `QueryKind::Events`) into a stateful incremental pipeline that backfills by traversing matching prefixes via `metrics_ring`'s `first_child`/`next_sibling` tree and walking **both** `first_series` and `first_overflow` (plus `first_event` for event plans), then attaches to `IngestDelta` (covering exact series, overflow series, and `EventStored`/`EventEvicted`), matching labels via `metrics_query`'s proven `Plan::matches_labels`. If a bounded `IngestDelta` buffer reports `lagged`, rebuild affected views from the prefix index so TTL sweeps can never leave stale rows behind.
  - **Per-series rate/delta operator:** maintains a tiny sliding window over `(ts, start_ms, value)` so each incoming `IngestDelta` computes the updated rate/increase delta in O(1), clearing immediately on `EndOfSeries` or expiring stale series to 0 once silence exceeds the query's staleness window.
  - **Grouped fold operator:**
    - Invertible folds (`sum`, `count`, `avg`, and merged sparse `metrics_sketch::ExpHistogram` buckets) update in **O(1)** on `(old_contrib, new_contrib)` deltas.
    - Non-invertible extrema (`min`, `max`) maintain a bounded ordered multiset per group (`O(log m)` insert/retract, or rescan of the bounded group on retraction) so expiring the series holding the current max/min updates accurately.
    - Group cardinality is bounded with deterministic `__other__` folding for Delta groups and explicit overflow counting.
  - **Live Top-K & fallible stdlib collections:** maintain the full bounded group table (via **`BTreeMap::try_put`** or a fixed-capacity seeded slab table — avoiding stdlib `HashMap` until a future `snek` pin includes fallible `HashMap::try_*` from `kixel-ai/rattle#3`) alongside an ordered index (`BTreeMap<(OrderKey, GroupId)>` via **`BTreeMap::try_put`** and `BTreeSet::try_put`, both proven OOM-abort-free under `specs/Allows.antt` `fallible_allocations` on the current pin and verified on `mir2llvm` wasm32) using **named `Ord` impls** (`impl Ord for GroupRank as ByValue` / `as ByName`) + `#[keyed_by(...)]` instead of duplicated wrapper newtypes, emitting the top-K prefix on each tick so when `#1` drops or expires, `#K+1` promotes cleanly with zero missing rows.
  - **Structured event stream operator:** filters and forwards matching live `Event`s (e.g. session outcomes) deduplicated by `(emitter_id, seq)` with optional per-step summary rollups.
- **Output frame encoding (`rattle/metrics_live/src/frame.rt`):**
  - Emit periodic full keyframes (for late joiners / group boundaries) and compact delta frames (only changed rows/groups since the previous tick) in a flat columnar binary layout written as explicit 8-byte-aligned little-endian numeric columns + a single UTF-8 string table into the frame's `Vec<u8>` (with header offsets) so steady-state 1s dashboard streams stay tiny and decode in one WASM boundary call in `@moq/metrics`.
  - Reference-count shared canonical views: multiple subscribers to the same canonical query share one view instance, and the view tears down cleanly after a short idle grace once demand drops to zero.
- **Proofs & verification:**
  - Prove `#![never_panics]`, OOM-abort freedom under `specs/Allows.antt` (`fallible_allocations` on view admission/growth/frame allocation, `no_more` on read-only rank/lookup helpers), `CallsNeverPanic`/`CallsEnd` on `IngestDelta` observer hooks, and exact equivalence between incremental view output and brute-force batch evaluation over the underlying `metrics_ring` state using `with_maps`/`Ordered`/`BTree`/`bytes` stdlib rulesets and `PREFIX-default_tactic` (plus differential oracle tests across random streams with resets, `EndOfSeries`, staleness expiration, falling top-K leaders, expiring `min`/`max` holders, and series churn).
  - Benchmark per-sample update cost and 1s tick latency at 10,000 active series × 20 concurrent live views (targeting sub-millisecond ticks).

## Required

- [Reshape metrics_ring with pooled overflow, string interning, unified histograms, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - supplies per-prefix `first_series` indexing, `IngestDelta` hooks, and unified `ExpHistogram`
- [Revise metrics_query to AST/track v2 on metrics_core and drop Tier-1 regex](/quest/m1/query-v2-and-shared-core.md) - supplies v2 `Plan` (orthogonal `topk`, `Events` mode) and proven `Plan::matches_labels`

## Related

- [Cold object-store tier, micro-block recovery, and 3-tier range stitching (metrics_store)](/quest/m2/object-store-cold-tier.md) - hands historical queries off cleanly into this live tail
- [Serve canonical live+historical queries over Service::Moq timed tracks](/quest/m3/moq-query-tracks.md) - wraps each live view as a cached MoQ timed track

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

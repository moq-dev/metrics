# [M] Incremental materialized views for 1-second live tracks (metrics_live)

## Goal

Ship `rattle/metrics_live`: the Tier 1 streaming query engine that attaches to `metrics_ring` updates and maintains O(1)-per-sample incremental materialized views (DBSP-style incremental folds) for every active query subscription, emitting compact binary delta/snapshot frames every step (e.g. 1 second) without rescanning raw series.

Non-goals: historical block scanning (`/quest/m2/object-store-cold-tier.md`) or MoQ wire transport (`/quest/m3/moq-query-tracks.md`).

## Plan

- **Incremental operator pipeline (`rattle/metrics_live/src/view.rt`):**
  - Compile a canonical `metrics_query::Plan` into a stateful incremental pipeline subscribed only to series matching its `(scope, metric, label_predicates)` index.
  - **Per-series rate/delta operator:** maintains a tiny sliding window over `(ts, start_ms, value)` so each incoming sample computes the updated rate/increase delta in O(1), automatically expiring stale series to 0 when silence exceeds the query's staleness window (replacing `moq-dash`'s custom `RATE_WINDOW` / `NodeStat` decay logic generically).
  - **Grouped fold operator:** updates `sum`/`count`/`min`/`max`/`avg`, `count_distinct`, and merged `ExpHistogram` accumulators incrementally on `(old_contrib, new_contrib)` deltas, with bounded group cardinality and overflow folding (`__other__`).
  - **Live Top-K operator:** maintains a bounded top-K table (e.g. top 100 broadcasts by egress or viewers) updated incrementally on group delta changes rather than sorting all active series every second.
  - **Structured event stream operator:** filters and forwards matching live `Event`s (e.g. session outcomes) with optional per-step summary rollups.
- **Output frame encoding (`rattle/metrics_live/src/frame.rt`):**
  - Emit periodic full keyframes (for late joiners / group boundaries) and compact delta frames (only changed rows/groups since the previous tick) so steady-state 1s dashboard streams stay tiny.
  - Reference-count shared canonical views: multiple subscribers to the same canonical query share one view instance, and the view tears down cleanly after a short idle grace once demand drops to zero.
- **Proofs & verification:**
  - Prove `#![never_panics]`, OOM-abort freedom under `specs/Allows.antt`, and exact equivalence between incremental fold output and brute-force batch evaluation over the underlying `metrics_ring` state (differential oracle test across random streams with resets, out-of-order ticks, staleness expiration, and series churn).
  - Benchmark per-sample update cost and 1s tick latency at 10,000 active series × 20 concurrent live views (targeting sub-millisecond ticks).

## Required

- [Proven hot ring and per-prefix cardinality bounds (metrics_ring)](/quest/m1/hot-ring-and-cardinality.md) - feeds live sample mutations and initial view backfill
- [Canonical query AST, pipeline/SQL parser, and track-name canonicalizer (metrics_query)](/quest/m1/query-ast-and-parser.md) - supplies compiled canonical query plans

## Related

- [Cold object-store tier, WAL recovery, and 3-tier range stitching (metrics_store)](/quest/m2/object-store-cold-tier.md) - hands historical queries off cleanly into this live tail
- [Serve canonical live+historical queries over Service::Moq timed tracks](/quest/m3/moq-query-tracks.md) - wraps each live view as a cached MoQ timed track

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

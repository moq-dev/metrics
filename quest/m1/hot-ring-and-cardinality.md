# [M] Proven hot ring and per-prefix cardinality bounds (metrics_ring)

## Goal

Ship `rattle/metrics_ring`: the Tier 1 in-memory hot store holding recent high-resolution samples (e.g. 5–15 minutes at 1-second resolution) and structured events per active series, with formally proven memory ceilings (`specs/Allows.antt` OOM-abort freedom), DoS-resistant seeded hashing, explicit `start_time` counter-reset handling, and automatic per-prefix overflow rollup (`<prefix>/*`) so high-cardinality paths or labels can never OOM the collector while keeping prefix totals exact.

Non-goals: durable disk compaction (`/quest/m2/block-codec-and-index.md`) or incremental query views (`/quest/m1/incremental-views.md`).

## Plan

- **Series table & DoS resistance (`rattle/metrics_ring/src/table.rt`):**
  - Key each series by `(scope, metric_name, canonical_labels)` using `SeededState::tag` (never fixed-seed `HashMap::new()`) and a fixed-capacity slab (`Slot` / `Slab`) with LRU eviction of stale inactive series past a configurable idle TTL.
  - Track `last_start_ms` per cumulative series: when `start_ms` changes or a cumulative value decreases, record an explicit reset marker rather than relying on `moq-stats`-style 10-minute grace heuristics or route-identity guessing.
- **Proven per-prefix cardinality protection (`rattle/metrics_ring/src/cardinality.rt`):**
  - Enforce configurable limits per scope prefix (`max_series_per_scope`, `max_children_per_prefix`, `max_total_series`, `max_ring_bytes`).
  - When ephemeral child paths or high-cardinality label values exceed a prefix's cap, deterministically fold excess entries into a synthetic overflow bucket (`<prefix>/*` or `__overflow__`) and increment an internal overflow counter — keeping parent sums/rates exact and total memory strictly bounded.
- **Compact hot ring buffer (`rattle/metrics_ring/src/ring.rt`):**
  - Store fixed-window samples per active series in a compact circular buffer (delta-encoded timestamps + values/histograms) plus a bounded recent-events ring per scope, exposing both point-in-time range reads (for Tier 1 query handoff) and a flush cursor (for Tier 2 block materialization).
- **Proofs & verification:**
  - Prove `#![never_panics]`, OOM-abort freedom under `specs/Allows.antt` on hot-path ingest, strict upper bound on live series & memory across arbitrary adversarial inputs, and exact conservation of totals when overflow rollup triggers.
  - Property-test counter reset detection, out-of-order late sample rejection/acceptance within window bounds, and ring wraparound.

## Required

- [Proven Rattle data model and binary columnar wire codec (metrics_wire)](/quest/m0/data-model-and-wire.md) - defines `Scope`, `Labels`, `Instrument`, and `Event`
- [Proven base-2 exponential histograms and quantile sketches (metrics_sketch)](/quest/m0/histogram-and-sketches.md) - stored in histogram ring slots

## Related

- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - attaches live view listeners to ring mutations
- [Immutable columnar block codec and per-block bitmap postings (metrics_block)](/quest/m2/block-codec-and-index.md) - flushes cold tail of hot rings to Tier 2 blocks

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

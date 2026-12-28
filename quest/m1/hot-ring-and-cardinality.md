# [M] Proven hot ring and per-prefix cardinality bounds (metrics_ring)

## Goal

Ship `rattle/metrics_ring`: the Tier 1 in-memory hot store holding recent high-resolution samples (e.g. 5–15 minutes at 1-second resolution) and structured events per active series, with formally proven memory ceilings (`specs/Allows.antt` OOM-abort freedom), DoS-resistant seeded hashing, explicit `Option<start_ms>` counter-reset and `EndOfSeries` handling, and proven per-prefix cardinality caps (exact overflow folding for Delta streams and fail-loud shedding with diagnostic counters for uncapped cumulative streams) so high-cardinality paths or labels can never OOM the collector.

Non-goals: durable disk compaction (`/quest/m2/block-codec-and-index.md`) or incremental query views (`/quest/m1/incremental-views.md`).

## Plan

- **Series table & DoS resistance (`rattle/metrics_ring/src/table.rt`):**
  - Key each series by `(scope, overflow: bool, metric_name, canonical_labels)` using `SeededState::tag` (never fixed-seed `HashMap::new()`) and a fixed-capacity slab (`Slot` / `Slab`) with LRU eviction of stale inactive series past a configurable idle TTL.
  - Track `last_start_ms: Option<u64>` and `last_val` per cumulative series:
    - When `start_ms` is `Some(t)` and changes, record an explicit reset marker rather than relying on `moq-stats`-style 10-minute grace heuristics or route-identity guessing.
    - When `start_ms` is `None` (unknown start, e.g. legacy scrape sources) **or** when a previously LRU-evicted cumulative series re-enters, treat the first observed sample as a **baseline only** (0 increase, never counting its lifetime value as a fake spike) and detect resets on subsequent decreases (`val < prev_val`).
    - When `EndOfSeries` arrives, mark the series ended immediately so live views clear it without waiting for the staleness timeout.
- **Proven per-prefix cardinality protection (`rattle/metrics_ring/src/cardinality.rt`):**
  - Enforce configurable limits per scope prefix (`max_series_per_scope`, `max_children_per_prefix`, `max_total_series`, `max_ring_bytes`).
  - **Delta streams (MoQ prefix-tree native):** track a bounded per-`emitter_id` batch-ID dedup window (`(emitter_id, batch_id)`) **before** applying or folding Delta samples so ambiguous retries never double-count. When ephemeral child paths exceed `max_children_per_prefix` at any level of the MoQ path hierarchy (e.g. `cdn/pid/roomA/*`), **path overflow collapses only the child path segment** into that parent prefix's reserved overflow series (`overflow: true`, never colliding with valid pushed scopes or `*` wildcard selectors) while **preserving verified `Metadata` (`node`, `region`, `pop`) and bounded low-cardinality labels** (allocated from a reserved per-prefix label-combination budget; only if a label itself exceeds its value budget does that label fold to `__other__`). This keeps totals **100% exact at every prefix depth and across preserved dimensions** while strictly bounding memory.
  - **Cumulative streams:** because folding an untracked cumulative series into a shared bucket without per-series baseline state would fabricate totals, refuse new cumulative series once the prefix cap is full and increment an explicit `metrics.cardinality_dropped` diagnostic counter (never silently double-counting).
- **Compact hot ring buffer (`rattle/metrics_ring/src/ring.rt`):**
  - Store fixed-window samples per active series in a compact circular buffer (delta-encoded timestamps + values/histograms/end markers) plus a bounded recent-events ring per scope deduplicated by `(emitter_id, seq)`, exposing both point-in-time range reads (for Tier 1 query handoff) and a flush cursor (for Tier 2 block materialization).
- **Proofs & verification:**
  - Prove `#![never_panics]`, OOM-abort freedom under `specs/Allows.antt` on hot-path ingest, strict upper bound on live series & memory across arbitrary adversarial inputs, exact conservation of totals for Delta overflow folding, and zero fake spikes when an evicted or unknown-start cumulative series arrives.
  - Property-test counter reset detection (`Some` and `None` `start_ms`), `EndOfSeries` termination, out-of-order late sample handling within window bounds, and ring wraparound.

## Required

- [Proven Rattle data model and binary columnar wire codec (metrics_wire)](/quest/m0/data-model-and-wire.md) - defines `Scope`, `Labels`, `Instrument`, and `Event`
- [Proven base-2 exponential histograms and quantile sketches (metrics_sketch)](/quest/m0/histogram-and-sketches.md) - stored in histogram ring slots

## Related

- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - attaches live view listeners to ring mutations
- [Immutable columnar block codec and per-block bitmap postings (metrics_block)](/quest/m2/block-codec-and-index.md) - flushes cold tail of hot rings to Tier 2 blocks

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

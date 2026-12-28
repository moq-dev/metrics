# [M] LSM compaction, retention pruning, and automatic 1m/1h rollups (metrics_compact)

## Goal

Ship `rattle/metrics_compact`: the proven, sans-IO LSM compaction planner, streaming K-way block merger, retention pruner, and automatic downsampling rollup builder (`raw` → `1m` → `1h`) so multi-month queries answer in milliseconds without scanning raw 1-second samples and disk usage stays strictly bounded.

Non-goals: disk or object-store I/O (`/quest/m2/object-store-cold-tier.md`).

## Plan

- **Tiered LSM compaction planner (`rattle/metrics_compact/src/plan.rt`):**
  - Size-tiered / time-partitioned compaction grouping small flushed blocks (e.g. 1–5 min flushes) into bounded hourly/daily immutable parts (keeping open block count O(log N) per time window and bounding write amplification).
  - Deduplicates overlapping `(series, ts_ms)` samples deterministically (last-writer-wins or explicit exact dedup on retries) and strips expired series past retention policy.
- **Automatic downsampling rollups (`rattle/metrics_compact/src/rollup.rt`):**
  - During compaction out of the raw window, emit parallel `1m` and `1h` rollup blocks carrying per-bucket aggregates:
    - Counters: `(increase, last_value, last_start_ms, reset_count)` so `rate()` / `increase()` over 30–90 days stays exact across node restarts.
    - Gauges: `(min, max, sum, count, last)` so `avg`/`min`/`max`/`last` work at every resolution.
    - `ExpHistogram`: bucket-merged interval `ExpHistogram` so `quantile(0.99)` over 90 days stays accurate without raw samples.
    - `Event`s: per-bucket counts by `(scope, kind, low-cardinality labels)`.
- **Retention pruning (`rattle/metrics_compact/src/retain.rt`):**
  - Independent retention windows per resolution tier (e.g. raw 1s for 7 days, `1m` for 30 days, `1h` for 365 days; configurable per scope) modeled on `rattle/moq_archive`'s proven retention pruner so pruning never deletes the latest active horizon or blocks still referenced by an active reader.
- **Proofs & verification:**
  - Prove `#![never_panics]`, sorted-order preservation across K-way merge, retention safety (pruner only returns blocks strictly older than horizon and never drops active-reader leases), and rollup conservation (`sum` of `1m` counter increases equals raw increase across aligned intervals).
  - Differential test K-way merge + rollup output against brute-force full-scan aggregation on randomized multi-block histories with restarts, out-of-order flushes, and duplicate retries.

## Required

- [Immutable columnar block codec and per-block bitmap postings (metrics_block)](/quest/m2/block-codec-and-index.md) - merges and writes immutable blocks

## Related

- [Cold object-store tier, WAL recovery, and 3-tier range stitching (metrics_store)](/quest/m2/object-store-cold-tier.md) - executes compaction and retention plans against disk and object storage

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

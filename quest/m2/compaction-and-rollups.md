# [M] LSM compaction, retention pruning, and automatic 1m/1h rollups (metrics_compact)

## Goal

Ship `rattle/metrics_compact`: the proven, sans-IO LSM compaction planner, streaming K-way block merger, retention pruner, and automatic downsampling rollup builder (`raw` → `1m` → `1h`) so multi-month queries answer in milliseconds without scanning raw 1-second samples and disk usage stays strictly bounded.

Non-goals: disk or object-store I/O (`/quest/m2/object-store-cold-tier.md`).

## Plan

- **Tiered LSM compaction planner (`rattle/metrics_compact/src/plan.rt`):**
  - Size-tiered / time-partitioned compaction grouping small flushed Tier 2 micro-blocks (10–30s flush cadence) into bounded hourly/daily immutable parts (keeping open block count O(log N) per time window and bounding write amplification).
  - **Crash-safe rollup replacement (`replaces` footer):** whenever compaction merges multiple rollup blocks into a larger compacted rollup block, record the exact hashes of all merged input blocks in the new block's `replaces` footer so readers listing Tier 2/Tier 3 skip superseded inputs atomically even if compaction crashes before deleting them. Before compacting a rollup block `C` into a newer block `E`, verify that all inputs in `C.replaces` have already been deleted (or carry any still-visible hashes forward into `E.replaces`) so chained compactions can never resurrect undeleted inputs.
  - **Distinct dedup keys for metrics vs events:** metric samples deduplicate deterministically on `(series, ts_ms)` (last-writer-wins on identical timestamp retries); structured `Event`s are **exempt** from `(series, ts_ms)` dedup and instead deduplicate strictly on `(scope, emitter_id, seq)` so multiple distinct events in the same millisecond with identical labels all survive compaction.
- **Prompt, late-data-safe downsampling rollups (`rattle/metrics_compact/src/rollup.rt`):**
  - Materialize `1m` rollup blocks promptly as each closed minute flushes into Tier 2 (and `1h` rollups as each hour closes) — **not** waiting until raw retention expires — so 24-hour and 30-day queries read rollups immediately while the reader falls back to raw blocks only for the still-open uncompacted tail.
  - Rollup bucket aggregates:
    - Counters: `(increase, last_value, last_start_ms, reset_count)` so `rate()` / `increase()` over 30–90 days stays exact across node restarts.
    - Gauges: `(min, max, sum, count, last, last_ts_ms)` so `avg`/`min`/`max`/`last` work at every resolution.
    - `ExpHistogram`: bucket-merged interval `ExpHistogram` so `quantile(0.99)` over 90 days stays accurate without raw samples.
    - `Event`s: per-bucket counts by `(scope, kind, low-cardinality labels)`.
  - **Deduped delta-rollup late-data handling (no `generation: u64` full rebuilds):** never overwrite an existing rollup bucket. Whenever late data flushes for an already-closed `1m` or `1h` bucket **within raw retention**, first deduplicate the incoming late rows against the covering raw blocks by `(series, ts_ms)` (for metrics, dropping duplicate retries) or `(scope, emitter_id, seq)` (for events), then emit a small immutable delta rollup block for only the genuinely new rows (note: same-timestamp gauge value corrections are ignored once rolled up, matching append-only telemetry semantics). **Past raw retention**, emit the delta rollup block directly without raw-level deduplication (documented as additive-only past raw retention). On read and during LSM compaction, combine non-superseded overlapping rollup blocks using the exact commutative rollup merge monoid (`increase += late`, `min/max`, `sum/count`, `last` by `last_ts_ms`, `histogram.merge`, `event_count += late`).
- **Retention pruning (`rattle/metrics_compact/src/retain.rt`):**
  - Independent retention windows per resolution tier (e.g. raw 1s for 7 days, `1m` for 30 days, `1h` for 365 days; configurable per scope) modeled on `rattle/moq_archive`'s proven retention pruner so pruning never deletes the latest active horizon or blocks still referenced by an active reader.
- **Proofs & verification:**
  - Prove `#![never_panics]`, sorted-order preservation across K-way merge, retention safety (pruner only returns blocks strictly older than horizon and never drops active-reader leases), event preservation across same-millisecond bursts, and rollup monoid associativity/commutativity + conservation (`sum` of `1m` counter increases equals raw increase across aligned intervals, including across late-data delta rollup merges).
  - Differential test K-way merge + monoid rollup output against brute-force full-scan aggregation on randomized multi-block histories with restarts (including emitter restarts minting a fresh `run_id` and resetting `seq` to 1 without dropping post-restart events), out-of-order late flushes, same-ms event bursts, and duplicate retries.

## Required

- [Immutable columnar block codec and per-block bitmap postings (metrics_block)](/quest/m2/block-codec-and-index.md) - merges and writes immutable blocks

## Related

- [Cold object-store tier, micro-block recovery, and 3-tier range stitching (metrics_store)](/quest/m2/object-store-cold-tier.md) - executes compaction and retention plans against disk and object storage

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

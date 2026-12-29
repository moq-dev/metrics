# m2: Tier 2 local LSM columnar blocks, automatic rollups, and Tier 3 object storage

## Goal

Build the durable, high-cardinality-safe storage engine in proven Rattle: immutable columnar blocks with per-block dictionaries and bitmap postings (`metrics_block`), LSM compaction with monoid-only `1m`/`1h` rollups (`metrics_compact`), and write-once cold object storage + micro-block crash recovery + seamless 3-tier history-to-live range stitching (`metrics_store`).

## Required

- [m1](/quest/m1/README.md) - flushes from `metrics_ring` and stitches queries into `metrics_live`

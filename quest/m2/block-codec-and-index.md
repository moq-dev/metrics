# [M] Immutable columnar block codec and per-block bitmap postings (metrics_block)

## Goal

Ship `rattle/metrics_block`: the proven Rattle encoder and reader for immutable Tier 2/Tier 3 columnar metric and event blocks sorted by `(scope_prefix, metric_id, series_key, timestamp)`, using per-block string dictionaries, compact roaring/bitmap label postings (zero global in-RAM inverted index), and double-delta / scaled-int / Gorilla XOR + `zstd` block compression with proven round-trip safety and zero-panic hostile-input decoding.

Non-goals: multi-block compaction scheduling (`/quest/m2/compaction-and-rollups.md`) or filesystem/S3 I/O (`/quest/m2/object-store-cold-tier.md`).

## Plan

- **Immutable block layout (`rattle/metrics_block/src/format.rt`):**
  - **Sort order:** rows/chunks strictly ordered by `(scope_prefix, metric_name, series_key, ts_ms)` so any scope-prefix or single-metric scan is a contiguous range read with sparse granule offsets (combining ClickHouse `MergeTree` primary locality with VictoriaMetrics block compactness).
  - **Per-block string dictionary + sparse index:** scope segments, metric names, label keys, and label values are dictionary-encoded per block (bounded dict size; zero global inverted index in RAM).
  - **Per-block label postings:** compact sorted bitmaps/roaring runs mapping `(label_key_id, label_val_id) -> local_series_ids` inside the block footer so `WHERE region='us-iad' AND protocol='moq'` skips non-matching chunks without decoding payloads.
  - **Columnar chunk codecs + `zstd` framing:**
    - Timestamps: double-delta varint (`ts[i] - 2*ts[i-1] + ts[i-2]`).
    - Integer counters (`CounterInt`): zig-zag delta + varint (exact 64-bit bytes/packets with `Option<start_ms>` and `EndOfSeries` side-channel).
    - Floats (`GaugeFloat` / `CounterFloat`): Gorilla XOR bit-packing (with optional configurable decimal rounding mode for noisy floats) over `FiniteF64`.
    - `ExpHistogram`: delta-encoded sparse bucket runs per chunk (preserving `zero_threshold` and optional `min`/`max`).
    - Structured `Event`s: columnar `(emitter_id, seq, ts_ms)` + dictionary-encoded kind/labels + payload segment in the same block.
    - Block payloads compress with **`zstd`** (matching the settled plan in `/quest/README.md`, with a versioned codec tag in the block header and an audited small `zstd` FFI seam).
  - **Block footer + checksum:** versioned magic, codec tag, min/max timestamps, resolution (`raw`, `1m`, `1h`), rollup generation, scope range, byte offsets, and integrity checksum (CRC32C/SHA-256) so partial/corrupted blocks fail loud.
- **Proofs & verification:**
  - Prove `#![never_panics]`, bounds safety, termination on arbitrary corrupted bytes, and write/read round-trip theorems (`decode(encode(series_chunks)) == Ok(series_chunks)`, modeled on `rattle/moq_archive`).
  - Benchmark compression ratio (bytes/sample) and scan throughput against synthetic 1s fleet & high-cardinality per-broadcast workloads (target <= 2 bytes/sample for steady counters/gauges).

## Required

- [Proven Rattle data model and binary columnar wire codec (metrics_wire)](/quest/m0/data-model-and-wire.md) - defines canonical types and encodings
- [Proven base-2 exponential histograms and quantile sketches (metrics_sketch)](/quest/m0/histogram-and-sketches.md) - defines histogram chunk encoding

## Related

- [LSM compaction, retention pruning, and automatic 1m/1h rollups (metrics_compact)](/quest/m2/compaction-and-rollups.md) - merges blocks produced by this codec
- [Cold object-store tier, WAL recovery, and 3-tier range stitching (metrics_store)](/quest/m2/object-store-cold-tier.md) - persists and reads these blocks on disk and S3/B2/R2

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

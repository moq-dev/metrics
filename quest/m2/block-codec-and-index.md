# [M] Immutable columnar block codec and per-block bitmap postings (metrics_block)

## Goal

Ship `rattle/metrics_block`: the proven Rattle encoder and reader for immutable Tier 2/Tier 3 columnar metric and event blocks sorted by `(scope_prefix, metric_id, series_key, timestamp)`, using per-block string dictionaries, compact roaring/bitmap label postings (zero global in-RAM inverted index), and double-delta / scaled-int / Gorilla XOR + `zstd` block compression with proven round-trip safety and zero-panic hostile-input decoding.

Non-goals: multi-block compaction scheduling (`/quest/m2/compaction-and-rollups.md`) or filesystem/S3 I/O (`/quest/m2/object-store-cold-tier.md`).

## Plan

- **Immutable block layout (`rattle/metrics_block/src/format.rt`):**
  - **Sort order:** rows/chunks strictly ordered by `(scope_prefix, metric_name, series_key, ts_ms)` using `core::slice::sort::sort_stably` so any scope-prefix or single-metric scan is a contiguous range read with sparse granule offsets (combining ClickHouse `MergeTree` primary locality with VictoriaMetrics block compactness).
  - **Per-block string dictionary + sparse index:** scope segments, metric names, label keys, and label values are dictionary-encoded per block (bounded dict size; zero global inverted index in RAM) with **`core::marker::Brand`**-branded `DictId`s so cross-block dictionary index confusion is unrepresentable and index bounds stay proven without defensive checks.
  - **Per-block label postings:** compact sorted bitmaps/roaring runs (zero-initialized via `Vec::try_resize(len, 0)` or `snek`'s proven `slab_store` zeroed-buffer pattern until `kixel-ai/rattle#3`'s `Vec::try_zeroed` lands in a `snek` pin, and intersected with `Simd` + `bit_deposit`/`bit_extract` where profitable) mapping `(label_key_id, label_val_id) -> local_series_ids` inside the block footer so `WHERE region='us-iad' AND protocol='moq'` skips non-matching chunks without decoding payloads.
  - **Columnar chunk codecs + `zstd` framing (reusing `metrics_core` and `metrics_sketch::ExpHistogram` directly, without importing `metrics_wire`):**
    - Timestamps: signed `wrapping_sub` double-delta zigzag varint (`ts[i] - 2*ts[i-1] + ts[i-2]`) via `metrics_core::varint` with `chunk_at_mut`/`copy_run` bulk helpers and `core::hint::prefetch` on sequential granule reads.
    - Integer counters (`CounterInt`): zig-zag delta + varint (exact 64-bit bytes/packets with `Option<start_ms>` and `EndOfSeries` side-channel).
    - Floats (`GaugeFloat` / `CounterFloat`): Gorilla XOR bit-packing (branchless bit-stream packing via **`funnel_shl`/`funnel_shr`**, with optional configurable decimal rounding mode for noisy floats) over `metrics_core::Finite`.
    - `ExpHistogram`: delta-encoded sparse `BucketRun`s directly from `metrics_sketch::ExpHistogram` (preserving `zero_threshold` and optional `min`/`max`).
    - Structured `Event`s: columnar `(emitter_id, seq, ts_ms)` + dictionary-encoded kind/labels + payload segment in the same block.
    - Block payloads compress with **`zstd`** (matching the settled plan in `/quest/README.md`, with a versioned codec tag in the block header and an audited small `zstd` FFI seam).
  - **Block footer + hardware-accelerated native checksums:** versioned magic, codec tag, min/max timestamps, resolution (`raw`, `1m`, `1h`), `replaces: Vec<BlockHash>` (hashes of input rollup blocks atomically superseded by a compacted rollup block, empty for raw/initial blocks), scope range, byte offsets, and integrity checksums implemented in pure verified Rattle via **`carryless_mul`/`widening_carryless_mul`** (CRC32C) and **`core::simd::sha256::{rounds, schedule}`** (`BlockHash`, zero foreign crypto FFI) so partial/corrupted blocks fail loud and crash-interrupted Tier 3 rollup compactions never double-count.
- **Proofs & verification:**
  - Prove `#![never_panics]`, bounds safety, termination on arbitrary corrupted bytes, granular `specs/Allows.antt` (`fallible_allocations` on decode/encode, `no_more` on checksum/posting-intersect/header-parse helpers), and write/read round-trip theorems (`decode(encode(series_chunks)) == Ok(series_chunks)`, modeled on `rattle/moq_archive`) using `impl Model`, `native.Bool.eq_of_all_below` table proofs, `bytes`/`joining`/`signed` stdlib rulesets, `PREFIX-default_tactic`, and `#[cold]` on malformed-input paths.
  - Benchmark compression ratio (bytes/sample) and scan throughput against synthetic 1s fleet & high-cardinality per-broadcast workloads (target <= 2 bytes/sample for steady counters/gauges).

## Required

- [Bump snek pin to Rattle Wave-1 intrinsics and native mir2llvm snek js](/quest/m0/bump-snek-pin-and-wasm32-cutover.md) - unlocks `carryless_mul`, `core::simd::sha256`, `funnel_shl`/`funnel_shr`, `bit_deposit`/`bit_extract`, and `core::hint::prefetch`

## Related

- [LSM compaction, retention pruning, and automatic 1m/1h rollups (metrics_compact)](/quest/m2/compaction-and-rollups.md) - merges blocks produced by this codec
- [Tier 2 micro-block durability and Tier 3 cold object-store (metrics_store)](/quest/m2/object-store-cold-tier.md) - persists and reads these blocks on disk and S3/B2/R2
- [Unified 3-tier range query reader and live handoff (metrics_store)](/quest/m2/three-tier-range-reader.md) - scans these blocks and label postings during range queries
- [kixel-ai/rattle#91](https://github.com/kixel-ai/rattle/issues/91) - `std::vec::Gap` re-export for optional zero-alloc in-place bitmap run coalescing once available
- [kixel-ai/snek#661](https://github.com/kixel-ai/snek/issues/661) - `arena::Arena` stdlib exposure for bounded per-decode scratch arenas once available

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

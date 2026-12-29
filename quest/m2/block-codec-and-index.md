# [M] Immutable columnar block codec and per-block bitmap postings (metrics_block)

## Goal

Ship `rattle/metrics_block`: the proven Rattle encoder and reader for immutable Tier 2/Tier 3 columnar metric and event blocks sorted by `(scope_prefix, overflow_class, metric_name, series_key, ts_ms)`, using per-block string dictionaries, compact roaring/bitmap label postings (zero global in-RAM inverted index), and double-delta / scaled-int / Gorilla XOR + `zstd` block compression with proven round-trip safety and zero-panic hostile-input decoding.

Non-goals: multi-block compaction scheduling (`/quest/m2/compaction-and-rollups.md`) or filesystem/S3 I/O (`/quest/m2/object-store-cold-tier.md`).

## Plan

- **Immutable block layout (`rattle/metrics_block/src/format.rt`):**
  - **Sort order:** rows/chunks strictly ordered by `(scope_prefix, overflow_class, metric_name, series_key, ts_ms)` using `core::slice::sort::sort_stably` so any scope-prefix or single-class metric scan is a contiguous range read with sparse granule offsets (combining ClickHouse `MergeTree` primary locality with VictoriaMetrics block compactness).
  - **Per-block string dictionary + sparse index:** scope segments, metric names, label keys, and label values are dictionary-encoded per block (bounded dict size; zero global inverted index in RAM) with **`core::marker::Brand`**-branded `DictId`s so cross-block dictionary index confusion is unrepresentable and index bounds stay proven without defensive checks. Each series header encodes `overflow_class: Exact | OverflowDetail | OverflowCatchAll` and each series label value encodes a distinct `is_folded` sentinel tag (separate from dictionary string IDs) so flushed overflow series preserve exact `Exact`/`Direct`/`Recursive`/`Overflow` selector behavior and out-of-band folded labels without colliding with literal `"__other__"` strings.
  - **Per-block label postings:** compact sorted bitmaps/roaring runs (zero-initialized via `Vec::try_resize(len, 0)` or `snek`'s proven `slab_store` zeroed-buffer pattern until `kixel-ai/rattle#3`'s `Vec::try_zeroed` lands in a `snek` pin, and intersected with `Simd` + `bit_deposit`/`bit_extract` where profitable) mapping `(label_key_id, label_val_id) -> local_series_ids` inside the block footer so `WHERE region='us-iad' AND protocol='moq'` skips non-matching chunks without decoding payloads.
  - **Columnar chunk codecs + `zstd` framing (reusing `metrics_core` and `metrics_sketch::ExpHistogram` directly, without importing `metrics_wire`):**
    - Typed series headers (`SeriesKind`: `Delta`/`Cumulative` counters & histograms vs temporality-free `Gauge`s) so block chunks are strictly homogeneous with no dummy temporality on gauges and `NonNegativeFinite` on float counters.
    - Timestamps: signed `wrapping_sub` double-delta zigzag varint (`ts[i] - 2*ts[i-1] + ts[i-2]`) via `metrics_core::varint` with `chunk_at_mut`/`copy_run` bulk helpers and `core::hint::prefetch` on sequential granule reads.
    - Counters (`CounterInt` / `CounterFloat`): zig-zag delta/varint or Gorilla XOR over `NonNegativeFinite` uniformly storing verified additive increases (whether flushed from `HotRing` or pre-differenced by `ingest_historical`), alongside per-point `Option<start_ms>`, `EndOfSeries` side-channel, and chunk-level latest cumulative snapshot metadata `(last_value, last_start_ms, last_ts_ms)` for startup baseline seeding, historical diffing, and rollups.
    - Gauges (`GaugeInt` / `GaugeFloat`): zig-zag delta/varint or Gorilla XOR bit-packing via `funnel_shl`/`funnel_shr` (with optional configurable decimal rounding mode for noisy floats) over `metrics_core::Finite`.
    - `ExpHistogram`: delta-encoded sparse `BucketRun`s directly from `metrics_sketch::ExpHistogram` (preserving `Scale`, `NonNegativeFinite` `zero_threshold`, and validated `Option<Bounds>`). Store interval increases. For cumulative histograms also store the full latest snapshot `(last_value: ExpHistogram, last_start_ms, last_ts_ms)` separately for baseline recovery and historical differencing.
    - Structured `Event`s: columnar `(emitter_id, run_id, seq, ts_ms)` + dictionary-encoded kind/labels + sorted unique control-free payload fields in the same block.
    - Block payloads compress with **`zstd`** (matching the settled plan in `/quest/README.md`, with a versioned codec tag in the block header and an audited small `zstd` FFI seam).
  - **Block footer + checksum:** versioned magic, codec tag, half-open `TimeRange` bounds (`min_ts_ms`/`max_ts_ms`), `cursor_spans: Vec<CursorSpan { ring_epoch: u128, min_cursor: u64, max_cursor: u64 }>` (preserving exact non-contiguous per-epoch cursor intervals across compactions without collapsing gaps into one hull; empty for `ingest_historical` blocks), `import_batch_hashes: Vec<[u8; 32]>` (sorted deduplicated set of `ingest_historical` batch digests carried across compactions alongside `cursor_spans`), resolution (`raw`, `1m`, `1h`), a compact sorted per-scope-prefix quality table `Vec<(scope_prefix_id, DataQuality)>` (preventing one tenant's overflow or shedding from marking another tenant's history degraded), `replaces: Vec<BlockHash>` (hashes of input rollup blocks atomically superseded by a compacted rollup block, empty for raw/initial blocks), scope range, byte offsets, and integrity checksums implemented in pure verified Rattle via **`carryless_mul`/`widening_carryless_mul`** (CRC32C) and **`core::simd::sha256::{rounds, schedule}`** (`BlockHash`, zero foreign crypto FFI) so partial/corrupted blocks fail loud and crash-interrupted Tier 3 rollup compactions never double-count.
- **Proofs & verification:**
  - Prove `#![never_panics]`, bounds safety, termination on arbitrary corrupted bytes, granular `specs/Allows.antt` (`fallible_allocations` on decode/encode, `no_more` on checksum/posting-intersect/header-parse helpers), and write/read round-trip theorems (`decode(encode(series_chunks)) == Ok(series_chunks)`, modeled on `rattle/moq_archive`) using `impl Model`, `native.Bool.eq_of_all_below` table proofs, `bytes`/`joining`/`signed` stdlib rulesets, `PREFIX-default_tactic`, and `#[cold]` on malformed-input paths.
  - Benchmark compression ratio (bytes/sample) and scan throughput against synthetic 1s fleet & high-cardinality per-broadcast workloads (target <= 2 bytes/sample for steady counters/gauges).

## Required

- [Add typed auth, range, and quality primitives to metrics_core](/quest/m0/core-auth-and-range-primitives.md) - supplies `Scope`, `Finite`, `NonNegativeFinite`, `TimeRange`, `DataQuality`, and canonical varints/zigzag
- [Make metrics_sketch fail-closed with typed errors, bounds, and extrema checks](/quest/m0/sketch-fail-closed-errors-and-bounds.md) - supplies hardened sparse `ExpHistogram` with `Scale`, `BucketLimit`, and validated `Bounds`

## Related

- [Enforce typed series groups, non-negative counters, and strict schema in metrics_wire](/quest/m0/wire-typed-series-and-strict-schema.md) - aligns wire `SeriesKind` and event schemas with Tier 2 block chunks
- [LSM compaction, retention pruning, and automatic 1m/1h rollups (metrics_compact)](/quest/m2/compaction-and-rollups.md) - merges blocks produced by this codec
- [Tier 2 micro-block durability and Tier 3 cold object-store (metrics_store)](/quest/m2/object-store-cold-tier.md) - persists and reads these blocks on disk and S3/B2/R2
- [Unified 3-tier range query reader and live handoff (metrics_store)](/quest/m2/three-tier-range-reader.md) - scans these blocks and label postings during range queries
- [kixel-ai/rattle#91](https://github.com/kixel-ai/rattle/issues/91) - `std::vec::Gap` re-export for optional zero-alloc in-place bitmap run coalescing once available
- [kixel-ai/snek#661](https://github.com/kixel-ai/snek/issues/661) - `arena::Arena` stdlib exposure for bounded per-decode scratch arenas once available

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

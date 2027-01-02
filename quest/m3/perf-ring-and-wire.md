# [M] Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead

## Goal

Bring Tier-1 `metrics_ring` memory density and ingest throughput plus `metrics_wire` v4 codec speed near hardware limits by fixing the root layout and algorithmic bottlenecks instead of compensating with larger rings or tiny batch caps:
- Cut Tier-1 RAM from the measured **116.3 B/sample** (`just soak`: 1,330 MiB for 12M samples) to **≤ 24 B/sample** (≥ 4.8× reduction).
- Cut `HotRing::ingest` single-core CPU cost from the measured **531 ns/sample** (`just bench-live` on 5.5 GHz x86-64, ~2,900 cycles/sample) to **≤ 120 ns/sample** (≥ 4.4× speedup), with zero steady-state heap allocations per batch.
- Eliminate all `O(N²)` paths, 4× redundant validation, and stale `POINT_BYTES = 160` accounting in `metrics_wire`, and add trusted internal copy/merge fast paths in `metrics_sketch` and a 1-byte varint fast path in `metrics_core`.

Non-goals: weakening `metrics_ring` formal conservation, grant containment, or OOM-rollback proofs, relaxing wire frame byte ceilings (`MAX_FRAME_BYTES = 1 MiB`, `MAX_DECODED_BYTES = 2 MiB`), or changing wire v4 on-the-wire encoding.

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite; `Orchestrator:`, byte-budgeted limits over static crutches):
- ✅ **Replace tagged 64 B `Ring<Point>` doubling buffers with typed chunked/columnar storage per `StreamKind`:** Every `Series` already fixes its `StreamKind`; storing a 64 B `Option<Point>` (39–47 B of redundant `PointValue` nested enum tags, unused `start_ms: Option<u64>`, and padding) inside a power-of-2 doubling `Vec<Option<Point>>` (2,048 slots for 1,200 points = 517.6 MiB empty in soak) accounts for 94% of Tier-1 RAM. Storing homogeneous fixed-size segments/typed rings without `Option<T>` wrappers and moving `start_ms` changes to a sparse side list cuts RAM 5×–6× and L2/L3 cache traffic proportionally (rejected: keeping `Ring<Point>` and raising `--ring-bytes`; compressing Tier 1 on every append before fixing the uncompressed layout).
- ✅ **Replace static crutches (`MAX_BATCH_SAMPLES = 1024` stack coupling, `BATCH_WINDOW = 128`, `max_deltas = 4096` nuclear drop, `RECLAIM_SCAN = 64`) with byte-bounded and O(1) structures:** Keep `MAX_FRAME_BYTES = 1 MiB` and `MAX_DECODED_BYTES = 2 MiB` intact as genuine hostile-peer DoS bounds while decoupling ring scratch and dedup/delta capacity from artificial small constants (rejected: keeping small constants that force 10k-sample ticks into 10 batches and trigger full-view rebuilds).

- **1. Fast varint & trusted histogram internals (`rattle/metrics_core`, `rattle/metrics_sketch`):**
  - Add a 1-byte `< 128` fast path to `metrics_core::varint::{get_varint, put_varint}` (`rattle/metrics_core/src/varint.rt:20-81`) and avoid calling `out.try_reserve(10)` on every individual varint.
  - In `rattle/metrics_sketch/src/exp.rt`, add internal trusted clone/merge helpers that preserve the `ghost valid` invariant directly instead of re-running untrusted `ExpHistogram::from_runs` / `validate()` on already-valid histograms (`adapter.rt:23-29, 61-88`), and pre-reserve output `Vec<BucketRun>` capacity in `join()` (`exp.rt:512-592`).
- **2. Eliminate `O(N²)` & 4× validation in `metrics_wire` (`rattle/metrics_wire/src/`):**
  - Track `sample_count` incrementally on `Batch` instead of summing all `SeriesGroup` lengths on every `push_sample` (`batch.rt:66-85, 115-119`), and replace sorted `Vec::try_insert` `O(G²)` shifts in `Batch::push_sample` and `codec::get_groups` (`codec.rt:612-629`) with O(1) hash indexing or sort-once construction.
  - Validate each dictionary string once during `get_dictionary` (`codec.rt:665-678`) and remove the 3 duplicate validations in `get_labels` / `Labels::new` / `group.validate` (`codec.rt:469-507`); share dictionary strings/indices or avoid redundant clones during decode.
  - Pre-size output buffers in `Batch::encode` (`codec.rt:680-694`), replace byte-by-byte `put_bytes` (`codec.rt:128`) with `try_extend_from_copies`, eliminate triple trie descents in `Dictionary::collect` + `put_index`, and replace uniform `POINT_BYTES = 160` (`codec.rt:19`) with per-kind exact byte accounting.
- **3. Typed compact Tier-1 ring storage (`rattle/metrics_ring/src/`):**
  - Replace `Ring<Point>` (`ring.rt:8-13`, `series.rt:96-112, 159`) with typed per-`StreamKind` circular/segmented buffers (e.g., fixed-size chunks of 64–128 points or exact-capacity segments) storing raw `u64`/`i64`/`f64` values with no `Option<T>` wrapper, compact cursor storage (e.g. chunk base cursor + delta or packed parallel column), compact kind bits only where needed (zero overhead for uniform Delta/Gauge streams), and a sparse change list for `start_ms` (zero bytes on steady cumulative samples, gauges, and deltas).
  - Move `last_histogram: Option<ExpHistogram>` (112 B) and `histograms: Ring<Option<ExpHistogram>>` (40 B) out of `Series` (`series.rt:155-160`) into a histogram-only side arena indexed by series slot, shrinking non-histogram `Series` by 152 B and eliminating wasted `State` padding (`series.rt:127-141`).
  - Grow `Slab` (`slab.rt:193-203`) lazily instead of reserving all `max_series` slots (80 MiB at 100k cap) upfront, and size hash bucket arrays to powers of two so `head()` uses `& (cap - 1)` instead of 64-bit `% capacity` modulo (`slab.rt:154-156`, `symbol.rt:154`).
  - Preserve unflushed-point retention under capacity pressure (coordinating with `#141` / PR `#147`).
- **4. Fast steady-state `HotRing::ingest` & crutch removal (`rattle/metrics_ring/src/`):**
  - Avoid `link_groups` double SipHash-1-3 (`table.rt:115-134, 399`) on the common fast path: when `Source`'s verified metadata keys appear in no peer label of the batch (so verified stamping cannot make two non-adjacent wire groups share one series identity), exploit `Batch::group_index` sort order to merge sibling groups in a single linear pass with zero extra hashing; fall back to the stamped hash lookup only when a verified key overrides a peer label.
  - Eliminate double emitter lookup (`knows` + `welcome`, `table.rt:242, 363`), skip `tombstones.first(tag)` whenever `series.state.last.is_some()` (`table.rt:544-553`), and replace `RECLAIM_SCAN = 64` (`place.rt:19`) with an O(1) intrusive ended-series list so ended series are always reclaimed before dropping active cardinality.
  - Eliminate the per-batch 448 KiB heap `Journal` (`Vec<Op>`, 224 B/Op) and per-sample 176 B `Stats` copy (`table.rt:365, 421, 505`) on the steady-state fast path: reuse a ring-owned compact scratch journal across batches and pre-check capacity/budget so steady-state appends into existing series execute zero heap allocations and minimal undo recording while keeping full proven `Backpressure` atomicity.
  - Replace hardcoded `BATCH_WINDOW = 128` across **both** `rattle/metrics_ring/src/emitter.rt:4` and `rattle/metrics_store/src/dedup.rt:7,14` (updating `rattle/metrics_store/README.md` and bumping the persisted checkpoint format version for the wider dedup bitmap) with a wider multi-word dedup window (e.g., ≥ 1,024 batches/run so 100 batches/s has ≥ 10 s retry tolerance), size `max_deltas` to absorb multi-batch ticks without nuclear `clear()` + full-view rebuilds (`delta.rt:38-45`), include the ring point slot/index in `IngestDelta::Point` for `metrics_live` to avoid binary searches, and decouple `HotRing`'s merge scratch from `MAX_BATCH_SAMPLES = 1024` (`table.rt:397-398`).
- **5. Verification & physics hillclimb:**
  - Freeze a repeatable microbenchmark harness covering `metrics_wire` encode/decode, `HotRing::ingest` (counters, gauges, histograms, cumulative + delta), and Tier-1 resident bytes/sample (`tests/ring.rs` counting allocator + `just bench-live` + `just soak`).
  - Run ≥ 5 alternating A/B trials via `quest gate` per change, reporting median and range, and revert any step that does not deliver a measured win.
  - Preserve every `metrics_ring` / `metrics_wire` / `metrics_sketch` formal proof (`#![never_panics]`, `#![total]`, `no_more` + `fallible_allocations`, conservation, grant containment, OOM refusal, wasm32 parity). Regenerate and publish MIR across all affected crates; pass `nix develop --command just ci`.

## Related

- [Eliminate O(V) fan-out, histogram churn, and wheel pile-up in metrics_live](/quest/m3/perf-live-views.md) - consumes the ring point handle in `IngestDelta::Point` and `metrics_sketch` trusted merge helpers
- [Fix metrics_store hot-path bugs, direct ring reads, batch query eval, and recovery seeding](/quest/m3/perf-store-engine-and-query-path.md) - reads the new compact Tier-1 ring directly without per-query `BlockBuilder` serialization
- [metrics_ring: capacity pressure can evict acknowledged unflushed points](https://github.com/moq-dev/metrics/issues/141) - ensure the new typed ring buffer preserves the unflushed-point retention invariant

## Hosts

- linux - Rattle proving, MIR regeneration, and x86-64/ARM64 benchmark hillclimbing require Linux

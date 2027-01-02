# [M] Accelerate metrics_block digests, zstd reuse, flat arenas, and multi-posting selection

## Goal

Remove every format-neutral CPU and allocation bottleneck in `rattle/metrics_block` and its `zstd` bindings — runnable immediately in parallel with `MB04` ranged reads (PR `#136`) with zero on-disk format bump:
- Raise pure-Rattle `crc32c` throughput (used on WAL records, checkpoints, and flush bundles) from the measured **768 MB/s** (`just bench-block` on 5.5 GHz x86-64, 2–4% of hardware) to **≥ 4,000 MB/s** (≥ 5× speedup via slice-by-8 / CLMUL folding).
- Raise pure-Rattle `sha256` throughput (the hot block and per-page digest under `MB04`) from **323 MB/s** to **≥ 420 MB/s** portable MIR (≥ 30% speedup by removing the per-call 128 B heap allocation, 25% wasted schedule rounds `12..15`, and redundant 64 B block copies — unlocking **≥ 1,500 MB/s** on native x86-64 once `kixel-ai/snek#869` lands).
- Reuse thread-local `ZSTD_CCtx` / `ZSTD_DCtx` contexts and eliminate redundant worst-case zero-fills in `rattle/metrics_block/ffi/zstd.rs` and `rattle/metrics_server/native_ffi/seam.c`.
- Cut 40,000-series `Index::open` latency from **4.3 ms** to **≤ 0.8 ms** (≥ 5× speedup) via flat string/label arenas and single-pass validation, and raise single-core scan throughput from **68–83 M samples/s** to **≥ 180 M samples/s** (≥ 2.2× speedup).

Non-goals: changing the `MB03`/`MB04` binary block format (tracked separately in [Upgrade blocks to MB05 with compressed delta footers and selective chunk decoding](/quest/m3/perf-block-mb05-footer-and-selective-decode.md) after PR `#136` lands) or retiring `libzstd` FFI (tracked in [Replace libzstd Rust and C FFI with pure-Rattle RFC 8878 Zstandard](/quest/m5/pure-rattle-zstd.md)).

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite; `Orchestrator:`, split format-neutral codec/digest/arena wins from the `MB05` format bump so work starts immediately without conflicting with PR `#136`):
- ✅ **Ship format-neutral digest, zstd, arena, and selection speedups now without waiting for `MB04`/`MB05`:** CRC32C, SHA-256, zstd `CCtx`/`DCtx` reuse, flat in-memory `Index` arenas, `BlockBuilder` cleanup, and multi-posting intersection require zero wire-format changes and immediately accelerate `metrics_block`, `metrics_compact`, `metrics_store`, and `metrics_server` (rejected: blocking all block performance work behind PR `#136` and `MB05`).
- ✅ **Implement proven slice-by-8 / CLMUL CRC-32C in pure Rattle (`digest.rt`) rather than adding C FFI:** Preserves `metrics_block`'s zero-crypto-FFI proof guarantee while jumping 5×+ immediately via slice-by-8 (and unlocking 15–30 GB/s once `kixel-ai/snek` lowers `u64::widening_carryless_mul` to `pclmulqdq`/`pmull`).

- **1. Fast proven `crc32c` and zero-alloc `sha256` (`rattle/metrics_block/src/digest.rt`):**
  - Replace the 1-byte serial Sarwate loop (`digest.rt:28-48`) with a proven **slice-by-8** (8 × 256-entry `u32` tables, 8 KiB in L1d, processing 8 bytes per iteration with independent table lookups) — or proven 64-byte CLMUL folding via `u64::widening_carryless_mul` if A/B benchmarks on current `snek` show it faster — keeping the exact `ensures { result ≡ specs.crc32c data.now }` formal proof. Preserve MB04 page authentication by SHA-256.
  - Optimize `sha256` (`digest.rt:51-105`): replace the heap-allocated 128 B `Vec<u8>` in `padding()` (`digest.rt:94-105`) with a stack `[u8; 128]` + length, skip `sha256::schedule` + `window` shift on groups `12..15` (`digest.rt:65-66`, 25% of message-schedule work), and load 16 `u32` words directly from the input slice without copying each 64 B block twice (targeting ≥ 420 MB/s portable MIR and ≥ 1,500 MB/s with `kixel-ai/snek#869`).
  - Then settle who owns `sha256` ([#164](https://github.com/moq-dev/metrics/issues/164)) by an A/B in `just bench-block` of whole-block `verify`: the optimized local copy against the proven `rattle/sha256` of `kixel-ai/snek`, as `[external.sha256]` at the rev in `flake.lock` (`dcf2993c369e`). That crate hashes a borrowed slice without the heap and can't fail, but its rounds are scalar and don't use `core::simd::sha256`.
  - Take the crate only if it reaches ≥ 420 MB/s on the portable path and its rounds go through `core::simd::sha256` at the rev pinned by then. `bench-block` compiles without CPU features, so a scalar crate could win there and still cost the ≥ 1,500 MB/s of [kixel-ai/snek#869](https://github.com/kixel-ai/snek/issues/869). Then delete the local SHA-256 code, specs and proofs (CRC-32C stays), move `specs/{Digest,Block,Allows}.antt`, `proofs/{Digest,Invariants}.antt` and `lemmas/Blocks.antt` to its names, and check that fetching MIR and testing offline work with this first `[external.*]` dependency.
  - Otherwise keep the local copy, record the numbers in the PR, and file the gap on `kixel-ai/snek` with this implementation as the proposed fix. Either result closes #164.
- **2. Context-reused `zstd` without redundant zero-fill (`rattle/metrics_block/ffi/zstd.rs`, `rattle/metrics_server/native_ffi/seam.c`, `rattle/metrics_server/src/zstd.rt`):**
  - Reuse thread-local `ZSTD_CCtx` and `ZSTD_DCtx` (`ZSTD_compressCCtx` / `ZSTD_decompressDCtx`) in both `seam.c:343-351` and `ffi/zstd.rs:42-70` (eliminating per-page ~1–4 MB `CCtx` and ~128 KB `DCtx` allocations/frees inside libzstd).
  - Eliminate `to.resize(room, 0u8)` / `zeros(bound)` / `zeros(raw_len)` pre-zeroing (`ffi/zstd.rs:28`, `metrics_server/src/zstd.rt:11, 20`) where safe (writing into uninitialized capacity or passing exact output length after compression, and shrinking oversized capacity if retained).
- **3. Flat in-memory `Index` arenas & single-pass `Index::open` (`rattle/metrics_block/src/{index,model,wire}.rt`):**
  - Replace 5,000+ individual `String` heap allocations (`Dictionary`: `Vec<String>`) and 40,000+ individual `Vec<LabelId>` heap allocations (`Header.key.labels`) with one flat UTF-8 byte buffer + `Vec<u32>` offsets for strings and one flat `Vec<LabelId>` + `(start, len)` spans for header labels (dropping 45,000+ heap allocs on 40k-series `Index::open` to ~6!).
  - Fuse the 5 separate validation and directory passes in `Index::open` / `valid_index_parts` (`index.rt:104-171, 372-386`) into a single streaming pass over headers, and pre-reserve vector capacities bounded by remaining input byte ratios (eliminating the `MAX_RESERVED = 4096` 4× reallocation copies in `wire.rt:115-128` while staying OOM/zip-bomb safe).
  - Optimize `wire.rt` varint/word helpers (`read_varint`, `put_word`/`get_word`, `columns.rt:171-180`) using 1-byte varint fast paths and `u32::from_le_bytes`/`to_le_bytes`.
- **4. Multi-posting / scope intersection & `BlockBuilder` cleanup (`rattle/metrics_block/src/{select,build,scaled}.rt`):**
  - In `select.rt:177-228`: intersect multiple label postings via sorted-run merge, clamp posting walks to the `index.scoped(...)` chunk range, binary-search by `(scope, class, metric)` when `labels` is empty, and avoid allocating a 5 KB `Selection` bitset on immediate misses (`select.rt:30-34`).
  - In `build.rt:87-109, 205-213`: eliminate the scratch serialization only while preserving footer validation and the upper bound used by `Draft::footer_bound`, use in-place insertion sort for small per-series label lists (eliminating 40k heap `Slots` allocations), and pre-reserve output buffers in `Index::seal` (`block.rt:108`).
  - In `scaled.rt:63-91`: determine the minimal lossless decimal precision (`0..=9`) in a single zero-alloc scan over the floats before allocating one exact-sized `Vec<i64>` (eliminating up to 10 trial `Vec` allocations and `Values::positives`'s 3× vector copies).
- **5. Verification & physics hillclimb:**
  - Freeze `just bench-block` as the benchmark harness (adding a multi-label + scope `select` row and a `build` throughput row).
  - Run ≥ 5 alternating A/B trials via `quest gate` per change, reporting median and range, and revert non-wins.
  - Preserve every `metrics_block` formal proof (including `crc32c`, `sha256` wherever it then lives, `Sealed`, `valid_index`, `Columns`, `Chunk`, heap-limit fuzzing, OOM refusal sweeps, and wasm32 parity). Regenerate and publish MIR across all affected crates; pass `nix develop --command just ci`.

## Closes

- [metrics_block: use snek's proven sha256 crate instead of its own copy](https://github.com/moq-dev/metrics/issues/164)

## Related

- [Upgrade blocks to MB05 with compressed delta footers and selective chunk decoding](/quest/m3/perf-block-mb05-footer-and-selective-decode.md) - builds the `MB05` format bump on top of these flat arenas and fast digests
- [Replace libzstd Rust and C FFI with pure-Rattle RFC 8878 Zstandard](/quest/m5/pure-rattle-zstd.md) - must preserve reusable compression/decompression context ergonomics when retiring `libzstd`
- [Let hosted mir2llvm executables use CPU features (SHA-NI, ARMv8 SHA-2) and link [foreign] code](https://github.com/kixel-ai/snek/issues/869) - unlocks hardware SHA-NI for `digest.rt`'s `core::simd::sha256`

## Hosts

- linux - Rattle proving, MIR regeneration, and benchmark hillclimbing require Linux
- x86_64 - verifies `metrics_server` `seam.c` thread-local zstd context reuse

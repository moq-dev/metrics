# [M] Ranged footer and page reads for metrics_store

## Goal

Enable tail-only footer reads and bounded ranged page fetches across `metrics_block`, `metrics_store`'s sans-IO `Engine`/`Compactor`/`BlockCache`, `metrics_store_linux`'s `LockedBlockCache`, and the `ObjectStore`/`StoreDriver` test harness with cryptographically authenticated footer and page integrity, unblocking cold-cache Tier 3 S3 reads in `moq-metrics`.

Non-goals: implementing the S3 HTTP/TLS client itself (tracked in [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md)), or investing heavily in the Rust `LocalFs` implementation (which [Port metrics_store Linux local disk and LocalFs I/O to Rattle std::fs::logged](/quest/m4/store-linux-logged-fs.md) ports into `rattle/metrics_store_linux` before retiring the Rust file path).

## Plan

Decided 2026-12-31 (orchestrator, `/quest-import`):
- ✅ **Upgrade pre-1.0 block format to `MB04` with 2-level SHA-256 authentication (and tune `page_items`):** Store a 32-byte per-page SHA-256 (`Page.hash: BlockHash`) in the footer (replacing the 4-byte `Page.checksum: u32`), drop the redundant 4-byte `Trailer.checksum` (`TRAILER_BYTES` becomes 40: `footer_len` + `hash` + `MAGIC`), and define `Trailer.hash` (and `<hash>.blk`) as `SHA-256(MAGIC || footer || footer_len)`. Tail-only footer reads then cryptographically authenticate against `<hash>.blk`, and ranged page reads authenticate each page against `page.hash` without downloading unread pages. Because `+28 bytes/page` is ~0.1% only for >=28 KiB pages (~1.4–2.2% for 1,024-sample pages, and >20% at the current `StoreConfig`/`CompactConfig` `page_items: 64` default), measure overhead at the store's settings and raise `page_items` alongside `MB04` so per-page hashes stay a small fraction of footer and block size (alternatives: keeping `MB03` with CRC-32C-only ranged integrity, which cannot authenticate an isolated footer against the whole-block key hash; footer-only caching without ranged reads; folding into `#108`/PR `#101`).
- ✅ **Keep Rust `LocalFs` ranged support minimal while preserving the lasting `LocalFs` contract for `m4`:** Implement the typed sans-IO tail/page contract in `rattle/metrics_store`, matching methods on `LockedBlockCache` in `rattle/metrics_store_linux`, and bounded suffix/byte-range HTTP handling in `rattle/metrics_store/native_ffi/` for `tests/metrics_store.rs` and `tests/sim.rs`. Keep Rust `LocalFs` ranged reads minimal (since `/quest/m4/store-linux-logged-fs.md` retires the Rust `LocalFs` file path by porting it to `rattle/metrics_store_linux`), and update `/quest/m4/store-linux-logged-fs.md` (or `rattle/metrics_store_linux` directly if already landed) so the ported Linux backend inherits ranged-read support and differential short-file/past-EOF tests (alternatives: building a full POSIX `pread` / platform-specific Rust `LocalFs` layer; building the production S3 HTTP/TLS client inside `metrics_store/native_ffi`).

- **1. Upgrade `rattle/metrics_block` to pre-1.0 `MB04` 2-level SHA-256 format:**
  - Bump `MAGIC` from `MB03` to `MB04` in `rattle/metrics_block/src/block.rt:12-28`, replace `Page.checksum: u32` with `Page.hash: BlockHash` (`rattle/metrics_block/src/model.rt:447-454`), drop the redundant `Trailer.checksum: u32` (`TRAILER_BYTES` becomes 40), and define `Trailer.hash` (which also names `<hash>.blk`) as `SHA-256(MAGIC || footer || footer_len)` (`block.rt:99-156`).
  - Update `Page::holds` (`block.rt:59-63`) to check `stored.len() as u64 == self.stored_len as u64 && BlockHash::of(stored)? == self.hash` while preserving panic-freedom and `Allows.antt`.
  - Ensure tail-only footer opening verifies `SHA-256(MAGIC || footer || footer_len) == trailer.hash` and checks `end_from(MAGIC_BYTES, &index.pages) + footer.len() + TRAILER_BYTES == total`, and provide a way to reopen an already-authenticated footer (or cache the decoded `Index`) so repeated compaction planning steps do not re-run pure-Rattle SHA-256 over every listed footer.
  - Ensure whole-block `verify(block)` (`block.rt:172-183`) checks leading and trailing `MAGIC`, `Trailer.hash`, footer structure/total length, and every page's `Page::holds`, so whole-block verification catches any corruption anywhere in the file.
  - Update `rattle/metrics_block/specs/Block.antt:15-76` (`Sealed`, `intact`, `holds`, `footer_of`, `opened`), proofs, `rattle/metrics_block/README.md:11-26` (reading steps and `MB04` format table), its Limits section, and its `<!-- proven -->` table, plus `rattle/metrics_store/README.md:117` (which currently documents whole-block reads and cites issue `#98`).
  - Regenerate and publish MIR across `metrics_block` and all affected downstream crates (`snek prove --write --affected metrics_block` — covering `metrics_block`, `metrics_compact`, `metrics_store`, `metrics_store_linux`, `metrics_serve`, `metrics_sdk`, and any server crates on `main`, re-emitting `js/metrics/generated/` if `metrics_sdk` changes).

- **2. Add ranged-ready sans-IO APIs, compaction deletion safety, and symmetric footer caps in `rattle/metrics_store` and `rattle/metrics_store_linux`:**
  - Add tail-opening methods in `rattle/metrics_store/src/{reader,engine,compact}.rt`:
    - `Engine::add_block_tail(id, tail, total_bytes)` (`engine.rt:568-576`, `reader.rt:145-160,177-184`), verifying that `Trailer.hash` matches the `<hash>.blk` key hash parsed by `cold::read_key` (`cold.rt:97-111`) and opening via `Index::open(tail, total_bytes)` without needing page bytes.
    - `Compactor::add_tail(key, tail, total_bytes)` (`compact.rt:30-36,40-43,68-74`), authenticating the footer against the key hash once and storing the authenticated footer/index so `Compactor::{plan, stranded, expired}` (`compact.rt:41,79,99,146,154`) do not re-hash every footer with SHA-256 on every step.
  - **Compaction deletion safety:** Never let `Compactor::expired` return blocks superseded by a replacing or covering block whose pages have not been verified. Track per-block full-page verification state in `Compactor` (blocks just published by the current compaction run are verified in full; pre-existing covering/replacing blocks added via `add_tail` must have all of their pages verified before `expired` trusts their `replaces`/provenance to delete older source blocks), so a damaged page in a previously crashed replacement block never causes permanent deletion of intact inputs.
  - Return typed page descriptors (`PageSpan { offset, stored_len, raw_len, hash }`) from `Engine::wants_page*` (`reader.rt:301-305`, `engine.rt:574-576`) and `Compactor::wants` (`compact.rt:111-115`), plus a batch/contiguous-span query or iterator so hosts can coalesce adjacent wanted pages into bounded multi-page ranged GETs (and choose a whole-object GET when most/all of a block is wanted) without re-fetching or re-opening footers.
  - **Symmetric `max_footer_bytes` cap:** Define one shared `max_footer_bytes` cap (either a crate-level constant or a shared field/default reused by both `StoreConfig` and `CompactConfig`, bounded consistently with `CompactConfig::max_bytes`) and enforce it on **both** readers (before issuing any second tail fetch, rejecting hostile `footer_len` up to `u32::MAX`) and writers (splitting flushes and splitting or skipping an oversized merge in compaction without stalling subsequent rollups/retention deletes) so the store never seals a block its own readers refuse to open or wedges a tenant's compaction loop.
  - Raise `StoreConfig`/`CompactConfig` default `page_items` (`engine.rt:68`, `compact.rt:33`; currently 64 samples per `build.rt:388`) to a benchmark-grounded value alongside `MB04` so per-page SHA-256 hashes do not bloat footers or create excessive tiny pages.
  - Extend `BlockCache` (`cold.rt:257-314`, building on `/quest/m2/store-durability-and-cache-hardening.md`) to cache decoded footers/indexes and/or individual verified pages under the same strict memory budget, and add the matching wrapper methods and `snek.toml` exports to `LockedBlockCache` (`rattle/metrics_store_linux/src/cache.rt:6-20`).

- **3. Add minimal ranged-read seam and coalescing in `rattle/metrics_store/native_ffi`:**
  - Add bounded byte-range and suffix-range support to `ObjectStore` (`native_ffi/object_store.rs:34-43`), `LocalFs` (`object_store.rs:169-179`, minimal `Seek`/bounded read with defined short-file and past-EOF handling), and `ObjectTransport` / `HttpObjectStore` (`object_store.rs:233-266`) returning `RangeResponse { bytes, total_len, etag }`.
  - Handle HTTP `206 Partial Content` (strict `Content-Range` parsing and checked integer arithmetic), `200 OK` whole-object fallback (servers ignoring `Range` or small blocks `<= initial_tail_probe` returned in 1 RTT), `416 Range Not Satisfiable`, short/malformed responses, and `ETag`/`total_len` consistency across footer-to-page fetches (failing closed on mismatch).
  - Update `StoreDriver::{find_history, read_history, compact}` (`native_ffi/driver.rs:565-624,766-819`) to:
    - Fetch footers via a bounded suffix probe (1 RTT for small blocks, 2 RTTs only when `footer_len + TRAILER_BYTES > probe` and within `max_footer_bytes`).
    - Coalesce adjacent/nearby wanted `PageSpan`s into bounded multi-page ranged GETs for wide history reads and use whole-object GETs when most or all of a block is wanted (including compaction merges and full-page verification of pre-existing replacement blocks), reserving single-page GETs for sparse selective reads. Verify every page slice against `PageSpan.hash` before decompression.
  - Preserve all `#95` invariants: `ReaderLeases` cleanup on retry/cancellation, interrupted-compaction handling, `DataQuality` flags, OOM refusal sweeps, and wasm32 parity.
  - If `/quest/m4/store-linux-logged-fs.md` is still open when implementing, add ranged-read contract and Phase 1 differential tests (including short-file and past-EOF behavior) to its `LocalFs` section; if already landed, extend `rattle/metrics_store_linux`'s `LocalFs` backend directly.

- **4. Verification and measurement:**
  - Update `tests/metrics_store/range.rs:1854-1900` (`a_reader_refuses_what_is_not_its_store`, which currently flips bytes `0`, `len/2`, and `len-1`) to test both whole-block 1-RTT verification and partial-read rejection of corrupted trailers, footers, and fetched pages.
  - Add a compaction-deletion-safety regression test where a previously published replacement block has a valid footer but a corrupted page, verifying `compact` refuses to delete intact source blocks.
  - Add unit, HTTP (`200`, `206`, `416`, truncated/oversized range, `ETag`/`total_len` mismatch), range-coalescing vs. whole-GET threshold, hostile `footer_len > max_footer_bytes` (plus write-side cap enforcement), and `tests/sim` fault-injection tests covering ranged footer and page reads.
  - Benchmark cold-cache full GET vs. ranged suffix + coalesced/single-page GETs over merged raw blocks (request count, bytes transferred, footer overhead across candidate `page_items` settings, and latency) to ground both `page_items` and the default tail probe size (e.g., 64 KiB).
  - Pass `nix develop --command just ci` across all affected crates (Rust and wasm32) and publish updated MIR via `nix develop --command snek upload`.

## Required

- [Fix metrics_compact planner/retention/rollup bugs and metrics_block validation, rounding, and O(P^2) page-scan bugs](/quest/m2/block-and-compact-correctness-hardening.md) - touches `metrics_block/src/{block,index,page}.rt` and makes `Index::extent` O(1)
- [Fix metrics_store clock/admit bugs, O(N) dedup DoS, BlockCache eviction, and native_ffi edges](/quest/m2/store-durability-and-cache-hardening.md) - refactors `BlockCache` and hardens `native_ffi/object_store.rs`

## Related

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - Tier 3 S3 reads in `moq-metrics` consume this ranged-read API
- [Port metrics_store Linux local disk and LocalFs I/O to Rattle std::fs::logged](/quest/m4/store-linux-logged-fs.md) - ports `LocalFs` and `NativeLogStore` to `rattle/metrics_store_linux` before retiring the Rust file path, so keep Rust `LocalFs` ranged support minimal and carry the ranged contract into the port

## Closes

- [metrics_store: read block footers and single pages with ranged GETs](https://github.com/moq-dev/metrics/issues/98)

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux

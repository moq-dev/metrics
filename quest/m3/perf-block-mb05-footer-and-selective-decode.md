# [S] Upgrade blocks to MB05 with compressed delta footers and selective chunk decoding

## Goal

Ship one clean pre-1.0 block format upgrade (`MB04` → `MB05`) after `MB04` ranged reads land and before Tier 3 S3 writes immutable objects, eliminating the two remaining on-disk format drags on cold ranged reads and high-cardinality blocks:
- Shrink the 40,000-series footer from **22.3% of the block (1.04 MB uncompressed)** to **≤ 4% (~150–180 KB)** — cutting cold ranged-GET footer transfer by ≥ 6× and `Index::open` to **≤ 0.5 ms** (≥ 8.5× faster than the 4.3 ms baseline).
- Add a compact per-page chunk offset table so selective queries decode **only matched chunks** instead of decoding and heap-allocating every chunk in a 65k-sample granule (≥ 10× speedup on selective single-series reads).

Non-goals: keeping permanent `MB04` write or read compatibility (clean pre-1.0 break per `VISION.md`; because [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md) requires this quest, `MB04` is never written to immutable Tier 3 S3), or changing `metrics_block`'s cryptographic authentication bar.

## Plan

Decided 2027-01-02 (`Orchestrator:`, `/quest-plan` advice on `MB05` sequencing & safety):
- ✅ **Bundle delta timestamps, delta posting starts, authenticated zstd-compressed footers, and per-page chunk offset tables into one `MB05` bump after PR `#136` (`MB04`) and ahead of Tier 3 S3:** Today each of 40,000 headers repeats two 6-byte absolute Unix timestamps (`first_ms`, `last_ms`, wasting ~480 KB = 46% of the footer before compression), the footer is never compressed (22.3% of the block), and `Index::chunks` decodes every chunk in a page even when 1 series matches. Landing all four in a single pre-1.0 bump before `m3/server-tier3-s3.md` avoids permanent S3 format debt (rejected: keeping uncompressed `MB04` footers forever; landing four separate format bumps).
- ✅ **Clean pre-1.0 `MB05` break enforced ahead of Tier 3 S3 (`server-tier3-s3.md` `## Required`):** Because `server-tier3-s3.md` requires this quest, no immutable `MB04` objects are ever written to S3, so `metrics_block` does not carry a permanent dual `MB04`/`MB05` reader or startup rewrite layer (rejected: leaving `MB05` only in `## Related` where S3 could accumulate `MB04` objects; keeping a permanent `MB04` compat reader pre-1.0).

- ✅ **Carry the write order over and drop its `MB04` fallbacks:** `MB05` keeps the write span of raw blocks and the `written` column of gauge rollups from [the write order quest](/quest/m3/store-write-order.md), both mandatory. Delete the tags without them and the ranking of old blocks that only they need. That quest is required first, so that no object in Tier 3 lacks an order.
- ✅ **Authenticate compressed footer bytes BEFORE decompressing and enforce a strict `raw_len <= max_footer_bytes` ceiling:** A hostile or corrupt trailer must never trigger decompression before cryptographic verification against `<hash>.blk` (`Trailer.hash`), nor allocate past the symmetric `max_footer_bytes` cap.
- **1. Compact delta-encoded + zstd-compressed `MB05` footer (`rattle/metrics_block/src/{block,index,model}.rt`):**
  - Bump `MAGIC` from `MB04` to `MB05` and extend `Trailer` with `stored_footer_len: u32` and `raw_footer_len: u32` (alongside `hash: BlockHash` and `MAGIC`), defining `Trailer.hash = SHA-256(MAGIC || stored_footer || stored_footer_len || raw_footer_len)` so tail-only ranged reads authenticate the compressed footer bytes against `<hash>.blk` **before** decompressing.
  - Delta-encode header `first_ms` relative to `meta.range.start_ms` and `last_ms` relative to `first_ms` (saving ~10 bytes/header before compression), and delta-encode posting `Run.start` relative to the previous run's end.
  - Compress the footer with zstd when `Codec::Zstd` is selected (storing raw bytes when `Codec::Raw` or when compression does not shrink the footer), enforcing `raw_footer_len <= max_footer_bytes` before allocation and rejecting any frame whose decompressed size does not match `raw_footer_len`.
- **2. Per-page chunk offset table & selective chunk decode (`rattle/metrics_block/src/{page,chunk,block}.rt`):**
  - Prefix each chunk granule page with a compact varint/delta table of chunk byte offsets (`u32` offsets for the page's chunks).
  - Add `Index::chunk(page, chunk_in_page, raw_page)` and `Index::selected_chunks(page, selection, raw_page)` so range readers and PromQL scans decode and allocate ONLY the chunks selected by `Index::select` instead of decoding every chunk in the granule.
- **3. Update proofs, `metrics_store` tail/page readers, & benchmarks:**
  - Update `rattle/metrics_block/specs/{Block,Format,Index}.antt`, proofs, `rattle/metrics_block/README.md`, and `rattle/metrics_store`'s tail-read/compaction/cache paths to authenticate-then-decompress `MB05` footers and use `selected_chunks` on selective reads.
  - Add a selective-read benchmark row to `just bench-block` (reading 1 of 1,000 series from a 65k-sample granule) and verify ≥ 5 alternating A/B trials via `quest gate` against the targets above.
  - Include adversarial tests for forged `raw_footer_len > max_footer_bytes`, corrupt compressed footers (rejected by hash before zstd runs), and forged chunk offset tables, plus OOM refusal sweeps and wasm32 parity. Regenerate and publish MIR across all affected crates; pass `nix develop --command just ci`.

## Required

- [Accelerate metrics_block digests, zstd reuse, flat arenas, and multi-posting selection](/quest/m3/perf-block-codec-and-digests.md) - provides the flat `Index` arenas and thread-local zstd context reuse that `MB05` builds on
- [Order gauge writes by a durable write ordinal through flush, restart, merge and rollup](/quest/m3/store-write-order.md) - extends `MB04` with the fields that `MB05` makes mandatory, before Tier 3 keeps immutable objects

## Related

- [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md) - requires this quest so Tier 3 S3 writes `MB05` exclusively from day one

## Hosts

- linux - Rattle proving, MIR regeneration, and benchmark verification require Linux

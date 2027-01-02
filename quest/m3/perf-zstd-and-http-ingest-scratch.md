# [S] Eliminate per-page and per-request zstd and SHA-256 buffer churn

## Goal

Eliminate avoidable high-frequency heap allocation, `mmap`/`munmap`, and full-frame zero-fill/copy overhead on the `metrics_server` HTTP ingest worker and `metrics_block::ZstdEncoder` flush/compaction path:

- Reuse a worker-owned decode buffer in `metrics_server::zstd::decompress_bounded` instead of allocating and zero-filling a fresh 1 MiB (or 8 MiB for Remote Write 2.0) `Vec<u8>` on every zstd HTTP ingest request.
- Hash `(prefix, principal_id, emitter, frame)` incrementally in `metrics_server_core::http::ingest_request_id` instead of allocating and copying up to 1 MiB of `frame` into a temporary `Vec<u8>` on every HTTP ingest.
- Reuse an output workspace `out: Vec<u8>` inside `metrics_block::zstd::ZstdEncoder` and return an exact-sized `Vec<u8>` copy so `Press::stored` no longer retains `> 100%` of raw uncompressed block bytes in spare capacity and multi-page flushes stop `mmap`/zero-filling `encode_bound(raw.len())` on every page.

Non-goals: eliminating the one-time high-water zero-fill via uninitialized slices (deferred until a proven upstream API exists, per [Finish flat block arenas and portable digest and scan throughput](/quest/m3/perf-block-codec-and-digests.md)) or fixing `snek_zstd::decode::Decoder::block`'s per-block 128 KiB stack zero-fill upstream ([kixel-ai/snek#1081](https://github.com/kixel-ai/snek/issues/1081)).

## Plan

- **1. Worker-owned decode scratch for `metrics_server::zstd::decompress_bounded` (`rattle/metrics_server/src/{zstd,jobs,serve}.rt`):**
  - `decompress_bounded` (`zstd.rt:26-36`) calls `zeros(max_bytes)` on every zstd HTTP request (`1 MiB` on `/v1/ingest`, `8 MiB` on `/api/v1/write`), crossing the allocator's `mmap` threshold and causing 256–2,048 page faults + `munmap` per request on the single ingest worker.
  - Pass a worker-owned reusable `&mut Vec<u8>` scratch buffer (grown on demand up to `max_bytes`, preserving the proven `length raw <= max_bytes` postcondition and OOM immutability) into `decompress_bounded` and pass the decoded `&[u8]` slice (or exact-sized copy only where owned storage is required) into `prepare_ingest`.
- **2. Streaming / framed SHA-256 in `http::ingest_request_id` (`rattle/metrics_server_core/src/http.rt:379-393`):**
  - `ingest_request_id` currently allocates a `Vec<u8>`, copies the header fields plus the entire `frame` (up to 1 MiB), and hashes that single slice.
  - Add a framed/streaming SHA-256 helper on `metrics_block::BlockHash` (or reuse `sha256_framed` if landed by PR `#199`) that hashes the header prefix and `frame` slice in place without copying `frame` onto the heap. Preserve the exact digest bytes so retry deduplication keys are unchanged.
- **3. Reusable output workspace in `metrics_block::zstd::ZstdEncoder` (`rattle/metrics_block/src/zstd.rt:10-30`):**
  - Add `out: Vec<u8>` alongside `scratch: Vec<u8>` on `ZstdEncoder`, growing `self.out` on demand only when `encode_bound(raw.len()) > self.out.len()` (preserving OOM immutability if either resize or exact result allocation fails), encoding into `&mut self.out`, and returning an exact-sized `Vec<u8>` (`try_reserve_exact(len)` + `try_extend_from_copies(&self.out[..len])`).
  - Verify `Press::stored` peak retained capacity drops to tight compressed bytes and measure before/after with ≥ 5 alternating gated A/B runs on `just bench-block` and HTTPS zstd ingest (keeping only measured wins).
- **4. Verification:**
  - Preserve OOM-refusal sweeps (`tests/common/alloc.rs`) on `ZstdEncoder::compress` and `http::prepare_ingest`, regenerate affected MIR (`snek prove --write --affected metrics_block`), upload missing packages (`snek upload`), and pass `nix develop --command just ci`.

## Related

- [Enforce 1s revocation on in-flight uploads and fix compaction race, health faults, and Linux directory portability](/quest/m3/server-revocation-and-compaction-lifecycle.md) - also touches the `/v1/ingest` upload path
- [Finish flat block arenas and portable digest and scan throughput](/quest/m3/perf-block-codec-and-digests.md) - covers `metrics_block` digests and upstream uninitialized-slice tracking
- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - 8 MiB zstd Remote Write 2.0 requests benefit directly from worker-owned decode scratch
- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - multi-core ingest pipeline

## Hosts

- linux - Rattle proving, MIR regeneration, and native server/block benchmarks run on Linux
- x86_64 - native `moq-metrics` executable targets x86-64 Linux

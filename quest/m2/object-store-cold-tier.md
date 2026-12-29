# [M] Tier 2 micro-block durability and Tier 3 cold object-store (metrics_store)

## Goal

Ship the durable storage half of `rattle/metrics_store` (`src/durable.rt`, `src/cold.rt`, and native Linux disk I/O and a small audited S3/B2 adapter): pair frequent sealed Tier 2 micro-blocks (replacing a custom WAL format, with an optional raw length-prefixed `metrics_wire` v3 frame append log only when <10s single-node crash recovery is enabled) with startup cumulative baseline seeding, direct-to-Tier-2 `ingest_historical` backfill, and Tier 3 per-scope immutable object-store blocks (`<tenant_scope>/<res>/<start_ms>-<end_ms>-<block_hash>.blk` on S3/B2/R2) with a bounded local LRU disk/RAM cache — running in parallel with `metrics_live` (`/quest/m1/incremental-views.md`).

Non-goals: unified 3-tier range query evaluation and live tail handoff (`/quest/m2/three-tier-range-reader.md`), MoQ track serving (`/quest/m3/moq-query-tracks-core.md`), HTTP API routing (`/quest/m3/native-server-and-http.md`), or a bespoke WAL binary format separate from `metrics_block` / `metrics_wire`.

## Plan

- **Micro-block durability, ACK semantics, & crash-safe startup (`rattle/metrics_store/src/durable.rt`):**
  - Flush sealed immutable Tier 2 micro-blocks directly from `metrics_ring` on a short cadence (default 10–30s) using verified native **`std::os::linux` + `std::fs::logged`** (atomic `renameat`, `fsync`/`fdatasync`, directory `fsync`, and vectored `writev`/`readv`, eliminating disk-durability FFI from `native_ffi`), with **`do { ... } finally { ... }`** guaranteeing temp-file unlink, fd close, and reader-lease release on every early `?` return. Persist the applied `(emitter_id, run_id, batch_id)` dedup watermark checkpoint alongside each flush so restarted collectors never re-apply already-flushed retries.
  - **Explicit ACK / zero-loss durability modes:**
    - *Durable ACK mode (required for single-node zero-loss Delta `PUBLISH` promises):* append raw length-prefixed, CRC32C-checksummed (`carryless_mul`) `metrics_wire` v3 frames (reusing `metrics_wire::Batch::decode`, zero bespoke WAL binary format) and `fsync` via `std::os::linux` before returning batch ACK, unlinking each segment once its micro-block and dedup checkpoint are atomically persisted; fail loud on corrupted frames past a valid tail truncation boundary.
    - *Micro-block-only HA mode:* omit the per-batch frame log when dual-push active/active HA is deployed and operators accept a bounded single-node `SIGKILL` loss of up to one unsealed 10–30s flush window (covered by the surviving HA peer).
  - **Zero-fake-spike startup seeding (strictly BEFORE frame-log replay):** on startup, first restore the persisted `(emitter_id, run_id, batch_id)` dedup watermark checkpoint, seed `HotRing`'s active cumulative `(last_val, start_ms)` state from the newest Tier 2 micro-blocks, and set `HotRing::forgotten_ms` to the recovery watermark timestamp — and **only then** replay any unlinked frame-log segments on top so pre-existing cumulative counters with known `start_ms` never record their entire lifetime value as a fake increase on deploy or crash recovery, and newer frame-log samples are never overwritten by older micro-block baselines.
  - **Direct-to-Tier-2 historical ingest (`ingest_historical`):** route authenticated out-of-window batches (`ts_ms < now_ms - ring.window_ms`, e.g. `/api/v1/import/prometheus` backfill or long-spooled `moq-metrics-agent` replays) straight into deduplicated Tier 2 immutable blocks and late delta-rollup emission rather than dropping them as `late_dropped` in `metrics_ring`. For cumulative series, compute historical increases strictly against neighboring stored snapshots (skipping intervals already covered by a later stored snapshot) and advance `HotRing`'s `(last_val, start_ms)` baseline whenever the historical samples are newer than the ring's current baseline so the next in-window sample does not double-count the replayed interval.
- **Tier 3 cold object-store layout (`rattle/metrics_store/src/cold.rt`):**
  - Partition blocks strictly by top-level tenant/scope bucket (`<tenant_scope>/<res>/<start_ms_19d>-<end_ms_19d>-<block_hash>.blk`, zero-padded 19-digit millisecond prefixes matching `moq-archive` so sorted object listings answer time-range discovery without a separate metadata DB, and deleting a tenant/scope removes only its own prefix with zero shared-block scrubbing).
  - Abstract the storage backend (`S3` / `B2` / `LocalFs` / `MockStore`) behind a panic-free `dyn ObjectStore` trait using **`spec defaults`** + **`CallsNeverPanic`/`CallsEnd`**, maintain a bounded local LRU disk/RAM cache guarded by a leveled **`RwLock<T, Leveled>`** storing immutable blocks as single-allocation **`ArcTail<BlockHeader, u8>`** handles with lock-free **`KeyedOnce<BlockHash, DecodedIndex>`** for key-preserving lazy index decoding (avoiding unleveled `#[partial]` `KeyedMutex`), and honor conditional create (`If-None-Match: *`) where supported.
- **Proofs & verification:**
  - Prove `#![never_panics]` on the sans-IO micro-block recovery coordinator, optional frame-log tail scanner, and cold key/listing index.
  - Integration-test kill-9 crash recovery (both durable frame-log ACK mode — verifying zero lost/double-counted Delta batches and zero fake cumulative spikes on restart — and micro-block-only HA mode), `ingest_historical` out-of-window backfill including a 1-hour cumulative agent spool replay transitioning back into live `metrics_ring` samples with zero double-counting, S3/B2 mock object-store round-trips, and per-scope prefix deletion.

## Required

- [Reshape metrics_ring with pooled overflow, string interning, unified histograms, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - supplies `HotRing::set_forgotten_ms`, `seed_cumulative_baseline`, `seal`/`mark_flushed`, and `metrics_wire` v3 ingest
- [LSM compaction, retention pruning, and automatic 1m/1h rollups (metrics_compact)](/quest/m2/compaction-and-rollups.md) - produces compacted Tier 2/Tier 3 blocks and rollups

## Related

- [Unified 3-tier range query reader and live handoff (metrics_store)](/quest/m2/three-tier-range-reader.md) - adds range query reading, `replaces` filtering, and live handoff onto `metrics_store`

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

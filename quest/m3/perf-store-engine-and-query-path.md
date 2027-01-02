# [M] Fix metrics_store hot-path bugs, direct ring reads and recovery seeding

## Goal

Eliminate the core CPU, memory, and I/O multiplication bugs inside `rattle/metrics_store`, `rattle/metrics_server_core`, and `rattle/metrics_serve` — unblocked immediately ahead of server threading/sharding:
- Cut store-engine ingest CPU overhead (excluding disk sync) by **≥ 5×** by fixing the `note_full()` pathology (497k wasted `find_series` + binary searches per 5 s), double `admit()`, triple `has_any_history()`, and 30,000 `BlockHash` `BTreeMap` lookups per tick.
- Eliminate per-query `Sealing::draft()` (`BlockBuilder` serialization of up to 50k unflushed samples under lock on every query) by reading matching ring series directly.
- Finish the **≥ 10×** cut of range query evaluation + JSON latency. [#188](https://github.com/moq-dev/metrics/pull/188) reached 18.3× for a global sum, 6.9× for a sum by 512 regions, and 1.7× and 1.5× for a grouped and a global max.
- Cut startup recovery time from **1.6 s** to **≤ 200 ms** (≥ 8× speedup) on the normal un-evicted path by trusting `Coverage` in `newest.checkpoint()` when `forgotten_ms == 0` instead of decompressing 36 `.flush` files (~5,760 zstd decompressions + 180k redundant baseline seeds) and scanning the WAL in 1 pass instead of 3.
- Share decoded block `Index`es via zero-copy `Arc<Index>` inside `BlockCache` (eliminating `Index::copy()` deep-cloning under the global cache mutex on every query; retiring local-disk whole-block byte caching follows in [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) on top of `MB04` ranged reads).

Non-goals: multi-threaded server flush/WAL decoupling and tenant sharding (tracked in [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md)).

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite; `Orchestrator:`, `/quest-plan` advice on zero-copy `Arc<Index>` sharing):
- ✅ **Share decoded `Index`es via `Arc<Index>` inside `BlockCache` now, and retire local-disk whole-block byte caching once `MB04` ranged reads land:** Today `BlockCache` deep-clones `Index::copy()` under the global cache mutex on every cached block of every query (`metrics_server/src/store.rt:280-285`). Returning `Arc<Index>` requires zero block-format changes and lands immediately on `MB03`, while retiring whole-block local-disk byte caching in favor of Linux page cache + `pread` + authenticated standalone footers runs cleanly in `m3/perf-server-pipeline-and-sharding.md` using [MB04 tail and page authentication](/rattle/metrics_store/README.md#reading-an-immutable-object) (rejected: weakening `MB03` tail integrity or blocking this entire quest behind `MB04`).

- **1. Fix ingest-path bugs and `Coverage` lookup overhead (`rattle/metrics_store/src/{engine,coverage,identity}.rt`, `rattle/metrics_server/src/store.rt`):**
  - Fix `note_full()` (`metrics_store/src/engine.rt:355-367`): track the maximum unflushed point count of any single series (or check per-series length directly during `take()`) instead of comparing aggregate `taken.samples` (500,000 across 10k series) against per-series `max_points_per_series - MAX_BATCH_ITEMS` (3,072), eliminating ~497,000 wasted `find_series()` + `first_after()` calls per 5 s flush.
  - Eliminate double `admit()` (`metrics_server/src/store.rt:607, 614`) and triple `import.has_any_history()` (`metrics_store/src/engine.rt:214-235, 265`): check admission once (re-checking only if a flush actually ran) and reuse the per-batch history flag.
  - Index `Coverage` spans (`coverage.rt:58-73`, `table.rt:27`) by a side slot table aligned with `SeriesKey::index()` (alongside `Identities`), turning 4× `BTreeMap<BlockHash, usize>` lookups per cumulative series (30,000 256-bit `BlockHash` tree lookups per 10k-sample tick!) into O(1) array indexing.
  - Batch `readers.absorb()` (`engine.rt:258, 275`) once per envelope/tick instead of 11 times per 10-batch tick when `max_deltas` accommodates the tick.
- **2. Direct zero-copy ring reads for queries (`rattle/metrics_store/src/{engine,reader,flush}.rt`):**
  - Delete the per-query `HotRing::seal()` + `Sealing::draft()` `BlockBuilder` path (`metrics_store/src/engine.rt:554-584`, `flush.rt:33-65`): capture the cut cursor and matching live ring series slices directly into the query snapshot (zero `BlockBuilder`, zero temporary `Index`, zero raw page encoding on every query).
  - Carry the pending `Refused` entries and their time ranges into that snapshot, even for tenants without a prefix. Preserve narrower marks while the tenant prefix survives. Check unflushed reads against `tests/metrics_store/refused.rs`.
- **3. Finish range evaluation (`rattle/metrics_server_core/src/{columns,evaluate,text}.rt`)**:
  - ✅ `min` and `max` now fold over ordered columns, preserving admission and staleness semantics. Five gated A/B pairs on an AMD Ryzen 9 9950X measured grouped max at a 25.32 ms median versus 60.25 ms for replay, with 18.01–138.89 ms and 44.40–96.17 ms ranges under concurrent load. Global max measured 13.67 ms versus 43.99 ms medians.
  - Grouped answers remain unmet. Rendering and cleanup take 6.5 ms for 122,880 points, with 6.17–7.70 ms across five gated A/B pairs, against the 5.8 ms target. The 48-byte one-shot sizing experiment was reverted after it showed no reliable gain and over-reserved admission-charged memory. The full grouped-sum response remains 15.1 ms at the median and 6.9× against the cff53048 baseline, below the 10× goal. Profile and cut the per-point rendering and cleanup work.
  - `top-k`, histograms, distinct and event counts remain replay paths. Five gated A/B pairs measured grouped top-k at 32.7 ms median (31.6–36.0 ms), count-distinct at 11.5 ms (10.9–12.4 ms), histogram quantile at 64.9 ms (46.2–126.1 ms), and event count at 105.6 ms end to end (97.9–134.0 ms). Fold each over ordered columns or measure and document why it does not pay while preserving the live ordering and keyed-set contracts.
- **4. Fast recovery seeding & single-pass WAL replay (`rattle/metrics_store/src/{engine,durable}.rt`, `rattle/metrics_server/src/store.rt`):**
  - Trust `Coverage` restored from `newest.checkpoint()` whenever `forgotten_ms == 0` (nothing was evicted from `Coverage` — the normal operating path), skipping `.flush` file block verification, decompression, and 180,000 redundant `seed_cumulative_baseline` calls (`store.rt:490-493, 537-573`). When `forgotten_ms > 0` (`Coverage::forget_oldest` evicted older streams, `coverage.rt:82`), keep seeding from every `.flush` file still inside the window so evicted older streams never lose their last stored baseline and silently drop increases; add a multi-flush `Coverage` eviction recovery regression test covering streams present only in older `.flush` files.
  - Collapse the 3× full-WAL CRC32C passes in `read_log()` + `recover()` (`store.rt:498-505, 583, 590-593`) into a single scan-and-index pass (1× CRC32C total).
- **5. Zero-copy `Arc<Index>` sharing in `BlockCache` (`rattle/metrics_store/src/{cold,reader}.rt`):**
  - Refactor `BlockCache` to store and return shared `Arc<Index>` handles so `add_cached` never deep-clones `Index::copy()` under the global cache mutex on every query (compatible with `MB03` today and directly reused by `MB04` footer-only local caching in `m3/perf-server-pipeline-and-sharding.md`).
- **6. Verification & physics hillclimb:**
  - Freeze repeatable microbenchmarks for store `take()` and crash recovery (36 flushes + 5 s WAL, both `forgotten_ms == 0` and multi-flush eviction), gating every change with ≥ 5 alternating A/B trials via `quest gate` and reverting non-wins. Any Rust benchmark harness added here is tracked for native-Rattle porting in [Rewrite benchmarks in native Rattle](/quest/m5/native-rattle-benchmarks.md).
  - Preserve all `metrics_store`, `metrics_server_core`, and `metrics_serve` crash/HA simulations, cumulative restart-spike regressions, OOM refusal sweeps, and wasm32 parity; regenerate and publish MIR and pass `nix develop --command just ci`.

## Related

- [Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead](/quest/m3/perf-ring-and-wire.md) - makes direct ring snapshots even smaller and faster
- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - builds multi-core off-lock server execution directly on top of these engine fixes

## Hosts

- linux - Rattle proving, MIR regeneration, and benchmark verification require Linux

# moq-dev/metrics

A MoQ-native live and historical metrics and structured-events engine, written in [Rattle](https://github.com/kixel-ai/rattle) via [snek](https://github.com/kixel-ai/rattle2).

## Why

Traditional observability splits **live telemetry** and **historical TSDBs** into two separate systems:
- Classic TSDBs (Prometheus, VictoriaMetrics) poll every 5–15 seconds and keep global label inverted indexes that explode under high-cardinality dimensions like per-broadcast paths, sessions, or endpoints.
- Batch columnar engines (InfluxDB 3, ClickHouse, GreptimeDB) handle high cardinality well, but flush in batch windows rather than streaming sub-second incremental updates.
- Bespoke live stats protocols (`moq-stats` and downstream custom aggregators) hardcode media structs, lack durable history, and cannot carry arbitrary user metrics.

`moq-dev/metrics` unifies all three over Media over QUIC:
- **Push-in (`kixel-net` `PUBLISH`):** Emitters push compact binary columnar batches (`Counter`, `Gauge`, `ExponentialHistogram`, and structured `Event`s) with zero route-table overhead, relay-verified `Metadata` (node/region/scope), and built-in backpressure (`PUBLISH_UPDATE` `Max Delay` / priority). Supports direct point-to-point pushes (so fleet alerting survives relay outages) as well as multi-hop relay fan-in, plus Prometheus Remote Write 2.0, OTLP/HTTP, and local `/metrics` scrape adapters.
- **3-Tier Streaming-First Engine:**
  1. **Tier 1 (Live RAM):** Bounded per-series hot rings + incremental materialized views (O(1) folds for invertible aggregates like `sum`/`count`, ordered indexes for `topk`/`min`/`max`, and merged exponential histograms), with proven per-prefix cardinality ceilings (exact overflow folding for Delta streams and fail-loud shedding with diagnostic counters for uncapped cumulative series so OOM is impossible).
  2. **Tier 2 (Warm local LSM):** Immutable columnar blocks sorted by `(scope_prefix, metric_id, series_key, timestamp)` with per-block dictionaries and roaring label postings (no global RAM inverted index), double-delta/Gorilla/scaled-int/zstd compression, and automatic `1m`/`1h` rollups.
  3. **Tier 3 (Cold object storage):** Write-once time-keyed blocks (`<scope>/<res>/<start>-<end>.blk`) on S3/B2/R2.
- **Pull-out (`Service::Moq` timed tracks):** Canonical queries (excluding time range) map deterministically to self-describing cached timed MoQ tracks (`Timescale::MILLI`). Subscribing to `Time(now - 24h .. ∞)` replays compacted Tier 3/2 blocks faster than real time and transitions seamlessly into Tier 1's 1-second live tail on the same track — fanned out by relays at O(1) cost to the engine, scoped directly by MoQ path permissions.
- **Rattle-first, single core:** The entire engine lives in proven native `.rt` crates compiled to a static x86-64 Linux server binary (with minimal audited FFI seams only where Rattle lacks OS/TLS/HTTP/S3 syscalls) and exported via `mir2rs` and `snek js` (`mir2llvm -> wasm32`) so Rust servers and browser dashboards share one proven core.

## Status

The [smoke crate](rattle/metrics_smoke/README.md) exercises Rattle proofs and generated Rust and WebAssembly.
See [CONTRIBUTING.md](CONTRIBUTING.md) to run it and [VISION.md](VISION.md) and [the quest plan](quest/README.md) for the engine design.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

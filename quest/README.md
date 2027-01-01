# moq-dev/metrics questline

## Goal

Build `moq-dev/metrics`: a standalone, generic, extensible MoQ-native live and historical metrics and structured-events engine in Rattle (`snek`) that replaces `moq-stats`, custom live dashboard aggregators, and external TSDB stacks while letting end users push and query their own custom telemetry over MoQ timed tracks.

## Plan

### Settled architecture decisions

- ✅ **Scope & repository:** Standalone public repository `moq-dev/metrics` covering live + durable metrics (`Counter`, `Gauge`, `ExponentialHistogram`) and structured `Event`s / outcomes under authorized MoQ path prefixes (`scope`), with billing/invoicing out of scope (rejected: live-only fabric; private/downstream staging; full-text log search in v1).
- ✅ **One Rattle core, native Linux server, zero-divergence SDKs:** Core codecs, histograms, hot rings, query/PromQL/alert engines, ingest parsers, and storage/compaction live in proven `.rt` crates via `snek`, targeting a static x86-64 Linux server binary with minimal audited `native_ffi` seams (shrinking toward native `std::os::linux` / `std::fs::logged` / `std::net::dns`), plus Rust (`mir2rs`) and flat-columnar browser WASM (`metrics_sdk` / `@moq/metrics` via `snek js`) SDKs (rejected: permanent Rust core or Rust server shell; per-field opaque WASM getters).
- ✅ **3-tier streaming-first storage (no bespoke WAL):**
  - **Tier 1 (Live RAM):** Disjoint exact/overflow slabs with size-classed string interning, exact per-prefix Delta overflow folding (with emitter `current - last_acked` diffing and `(emitter_id, batch_id)` dedup), fail-loud shedding with per-scope `DataQuality` for uncapped cumulative series, and incremental materialized views (`metrics_live`).
  - **Tier 2 (Warm local LSM):** Immutable 10–30s columnar micro-blocks sorted by `(scope_prefix, overflow_class, metric_name, series_key, ts_ms)` with per-block dictionaries, bitmap postings, pure-Rattle CRC-32C/SHA-256, `zstd` pages, optional length-prefixed `metrics_wire` v4 frame append log (`DurableFrameLog`) or explicit `HaMicroBlockOnly { ha_confirmed: true }`, and commutative-monoid `1m`/`1h` rollups tracked via footer `replaces` hashes (rejected: bespoke WAL format; `generation: u64` full raw rebuilds; global RAM inverted index).
  - **Tier 3 (Cold object storage):** Write-once per-scope `<scope>/<res>/<start>-<end>-<hash>.blk` objects on S3/B2/R2 stitched seamlessly with Tier 2 and Tier 1 into `metrics_live` on one `Service::Moq` timed track.
- ✅ **Ingest, edge compatibility & query surface:** `kixel-net` `PUBLISH` (`Service::MoqPush`, relayed or direct P2P) is primary native ingest; Prometheus Remote Write 2.0, timestamped text import, OTLP/HTTP (normalizing numbers to float and translating explicit-bucket histograms at the parse edge), and `/metrics` scraping stay quarantined in edge adapters without weakening strict native wire/ring/block typing. Queries use stateless canonical tracks (`<scope>/.metrics/q/...`) + authenticated HTTP/JSON API + edge PromQL and sans-IO HA alerting (rejected: stateful hash-registered tracks; widening native int counters to float; SQL in v1).
- ✅ **Decoupled DAG & vertical-slice ordering:** Use exact quest-level `## Required` edges instead of milestone barriers. Build `metrics_server` (HTTP/JSON + PRW2/OTLP/text adapters), `metrics_serve`, and `@moq/metrics` (without browser push) immediately without blocking on `moq-dev/moq#14679`; build `kixel-push-ingest`, `moq-metrics-agent`, `moq-query-tracks` server mount, and browser push once `#14679` lands. In `m2`, land `ring-and-live-correctness-hardening` and `block-and-compact-correctness-hardening` ahead of `store-durability-and-cache-hardening` and regenerate downstream `metrics_store` MIR after each to avoid `mir/sources.sha256` collisions.
- ✅ **Verification & proof bar:** Enforce structural proof policy and repo hygiene mechanically in `tests/crates.mjs`, share OOM-refusal/mutation/parity harnesses in `tests/common/`, and back `m2`/`m3` sans-IO durability with deterministic crash/HA simulation (`tests/sim`). Defer multi-thousand-line internal conservation/PCM proof towers (such as `metrics_store` PCM reader-lease proofs and the deferred wire v4 codec inverse proof) until schemas stabilize in `m4` so theorem proving does not block the `m2`→`m3` server vertical slice.

### Milestones

- **`m0` (complete)** — Toolchain/CI/merge queue (`snek`, split Nix check shell, diff-scoped `just ci`), `metrics_core`, `metrics_sketch` (proven bucket mapping and quantile bounds), and typed `metrics_wire` v4 codec.
- **`m1` (complete)** — Mechanical `tests/crates.mjs` gate, `metrics_core` `CoreError`/contracts/`SeededState`, `metrics_ring` v2, `metrics_query` v3, `metrics_live` incremental views, and `tests/common/` OOM/mutation/parity harness.
- **`m2`** — Durable columnar blocks (`metrics_block`), LSM compaction/rollups (`metrics_compact`), micro-block durability + cold object storage + 3-tier history-to-live range reader (`metrics_store`), plus remaining core correctness hardening and deterministic crash/HA simulator (`tests/sim`).
- **`m3`** — Native x86-64 Linux `moq-metrics` server + HTTP/JSON API, edge ingest parsers (`metrics_prom`, `metrics_otlp`) and route mounting, sans-IO `metrics_serve` query tracks, `moq-metrics-agent` scraper, and `kixel-net` `PUBLISH` + `Service::Moq` track mounting.
- **`m4`** — PromQL (`metrics_promql`) and HA alerting (`metrics_alert`) server mount & CLI, native Linux `std::fs::logged` store port, post-integration `metrics_store` PCM reader-lease proofs, browser WASM (`@moq/metrics`) and Rust (`moq-metrics-client`) SDKs, and `moq-relay` integration replacing `moq-stats`.

### Cross-repo coordination

- [moq-dev/moq#14679](https://github.com/moq-dev/moq/issues/14679) — porting `kixel-00-wip` link control and `Service::MoqPush` (`PUBLISH` + relay `Metadata`) to native Rattle in `moq-dev/moq` (gates `m3/kixel-push-ingest.md` and `m3/moq-query-tracks.md` relay soak).
- [moq-dev/moq#14674](https://github.com/moq-dev/moq/issues/14674) — `moq-relay` integration and `moq-stats` retirement (closed until `m4/moq-relay-integration.md` ships; reopen or refile when ready).
- [kixel-ai/rattle#90](https://github.com/kixel-ai/rattle/issues/90) — `proofs/ForTests.antt`, `tools/stack-depth`, and `antt report` support for proof-latency profiling and stack-ceiling verification.
- [kixel-ai/rattle#91](https://github.com/kixel-ai/rattle/issues/91) — re-exporting `alloc::Gap` from `std` (`std::vec::Gap`) for verified zero-alloc in-place compaction.
- [kixel-ai/rattle#109](https://github.com/kixel-ai/rattle/issues/109) & [kixel-ai/rattle#142](https://github.com/kixel-ai/rattle/issues/142) — OOM-safe `BTreeMap` removal and `no_more` stackless iterators.

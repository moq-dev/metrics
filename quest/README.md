# moq-dev/metrics questline

## Goal

Build `moq-dev/metrics`: a standalone, generic, extensible MoQ-native live and historical metrics and structured-events engine in Rattle (`snek`) that replaces `moq-stats`, custom live dashboard aggregators, and external TSDB stacks while letting end users push and query their own custom telemetry over MoQ timed tracks.

## Plan

### Settled architecture decisions

Decided 2026-12-27 (maintainer, `/quest-plan`):
- ✅ **Scope:** Unified MoQ-native metrics engine (ingest + durable storage + live/historical query) replacing `moq-stats`, downstream custom live aggregators, and eventually VictoriaMetrics, while letting end users push and query custom metrics under their authorized MoQ path prefixes (rejected: live-only streaming fabric without durable storage; full-text log search from day 1).
- ✅ **Repository:** Standalone public repository `moq-dev/metrics` (rejected: `kixel-ai` org repo; private repo; staging inside a downstream repo).
- ✅ **Language & runtime:** Full Rattle core + native x86-64 Linux server binary via `snek` (`kixel-ai/rattle2`), keeping only small audited FFI seams for OS/TLS/UDP/HTTP/S3 where Rattle lacks syscalls, pulling `kixel-00-wip` `PUBLISH` into Rattle as a forcing function, and exporting Rust (`mir2rs`) and browser WASM (`snek js` / `mir2llvm -> wasm32`) SDKs from the same `.rt` source (rejected: pure Rust core permanently; Rust-first then migrate later; Rust server shell before native Rattle).
- ✅ **Storage & live architecture:** 3-Tier Streaming-First engine — Tier 1 in-memory hot rings + incremental materialized views (O(1) invertible folds + ordered indexes for `topk`/`min`/`max` → cached MoQ timed tracks) with proven per-prefix cardinality ceilings (exact per-prefix Delta overflow folding at every MoQ path depth + emitter `current - last_acked` diffing and `(emitter_id, batch_id)` dedup so load shedding never drops Delta traffic, and fail-loud shedding with diagnostic counters for uncapped Cumulative external scrapes); Tier 2 local LSM columnar/TSDB blocks (sorted `(scope, metric, series, ts)`, per-block dictionaries + bitmap postings, double-delta/Gorilla/scaled-int + `zstd`, prompt `1m`/`1h` rollups); Tier 3 per-scope-partitioned immutable object-store blocks (`<scope>/<res>/<start>-<end>.blk` on S3/B2/R2), stitched seamlessly onto one `Service::Moq` timed track (rejected: 2-tier local only; direct object-store flush without local LSM; classic global inverted-index TSDB; Arrow + Parquet + DataFusion; dual `moq.root.*` + `moq.*` relay schemas).
- ✅ **Ingest & temporality:** `kixel-net` `PUBLISH` (`Service::MoqPush`) as primary native ingest (supporting direct P2P with cert-derived identity for infrastructure alerting isolated from media relays, as well as relayed fan-in) + Prometheus Remote Write 2.0, `/api/v1/import/prometheus` timestamped text import, OTLP/HTTP, and local + authenticated remote HTTPS `/metrics` scrape adapters with a bounded on-disk agent replay queue; `Delta` with emitter `current - last_acked` diffing for MoQ prefix-tree emitters (single `moq.*` family) and `Cumulative { start_ms: Option<u64> }` for external scrape/OTLP sources + explicit `EndOfSeries` markers (rejected: `PUBLISH`-only without ecosystem adapters; deferring text import / remote HTTPS scrapes / disk queue past `m3`; `Service::Moq` pull announcements).
- ✅ **Query surface:** Canonical structured query AST (excluding time range) + concise pipeline/SQL text syntax encoded statelessly into cached MoQ timed track names (`Time(A..B)` historical backfill + 1s live tail) + authenticated HTTP/JSON endpoint for CLI and agents, plus an optional PromQL compatibility evaluation layer and typed alert evaluator for smooth TSDB migrations (rejected: stateful hash-registered tracks; `PUBLISH`-only without HTTP query API; PromQL-only native; SQL-only without MoQ live tracks).
- ✅ **Signal scope:** Typed metrics (`Counter`, `Gauge`, `ExponentialHistogram`) + structured `Event`s / outcomes (replacing `moq-stats` outcomes and leaving a clean path for structured logs later), keeping billing/invoicing strictly out of scope (rejected: metrics only without outcomes; full-text log search in v1).

### Milestones

- **`m0`** — Repository bootstrap (`snek`/Rattle toolchain, CI, merge queue), canonical data model & binary columnar wire codec (`metrics_wire`), and proven base-2 exponential histograms (`metrics_sketch`).
- **`m1`** — Tier 1 live streaming engine: bounded hot rings with proven per-prefix cardinality ceilings (`metrics_ring`), canonical query AST & parser (`metrics_query`), and incremental materialized views (`metrics_live`).
- **`m2`** — Tier 2 & Tier 3 durable storage: immutable columnar block codec & per-block bitmap postings (`metrics_block`), LSM compaction & automatic `1m`/`1h` rollups (`metrics_compact`), and cold object-store tier + WAL + seamless 3-tier range stitching (`metrics_store`).
- **`m3`** — MoQ transport & native Rattle server: `kixel-net` `PUBLISH` ingest listener/emitter (`kixel-00-wip`), `Service::Moq` live+historical timed query tracks, native x86-64 Linux server binary + HTTP/JSON API, and Prometheus Remote Write 2.0 / OTLP / local scrape adapters.
- **`m4`** — Zero-divergence Rust (`mir2rs`) & browser WASM (`snek js`) SDKs, `moq-relay` emitter integration replacing `moq-stats`, and PromQL read compatibility + typed alerting rules.

### Cross-repo coordination

- [moq-dev/moq#14679](https://github.com/moq-dev/moq/issues/14679) — porting `kixel-00-wip` link control and `Service::MoqPush` (`PUBLISH` + relay `Metadata`) to native Rattle (moved from closed `kixel-ai/rattle2#594`).
- [moq-dev/moq#13046](https://github.com/moq-dev/moq/issues/13046) — `kixel-00-wip` wire stabilization and default-on (`kixel-push-metadata` landed in [moq-dev/moq#14390](https://github.com/moq-dev/moq/pull/14390), `kixel-push-track-end` in [moq-dev/moq#14482](https://github.com/moq-dev/moq/pull/14482); `moq-relay` integration [moq-dev/moq#14674](https://github.com/moq-dev/moq/issues/14674) was closed as unready until `m4/moq-relay-integration.md` ships).

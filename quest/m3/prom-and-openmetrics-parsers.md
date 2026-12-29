# [M] Proven OpenMetrics text and Prometheus Remote Write 2.0 parsers (metrics_prom)

## Goal

Ship `rattle/metrics_prom`: a pure, zero-I/O proven Rattle crate decoding OpenMetrics / Prometheus exposition text and Prometheus Remote Write 2.0 protobuf payloads directly into canonical `metrics_wire` v4 batches, enforcing caller scope grants and reserved `moq.*` metric namespace rules so both `moq-metrics` HTTP ingest and `moq-metrics-agent` share one proven parser without waiting on `metrics_server`.

Non-goals: OTLP/HTTP protobuf/JSON decoding (`/quest/m3/otlp-parser.md`), HTTP server routing or zstd/snappy transport decompression (`/quest/m3/ingest-adapters.md`), or the companion scraper binary (`/quest/m3/metrics-agent-scraper.md`).

## Plan

- **Scope intersection & reserved-prefix enforcement (`rattle/metrics_prom/src/auth.rt`):**
  - Validate each derived scope and metric against the authenticated `Grant` and `PrincipalRole`. Reject the whole request on a scope or reserved namespace violation (`moq.*`, leading `.self`). Use the strict wire v4 builders for labels and typed `SeriesKind` groups. Gauges have no temporality. Require `NonNegativeFinite` float counters. Preserve scoped `DataQuality` separately from per-reason drop counts.
- **OpenMetrics / Prometheus text exposition parser (`rattle/metrics_prom/src/text.rt`):**
  - Use `core::slice::words::find_byte` only for single-hit searches such as the end of a line. Scan intra-line delimiters with byte loops to avoid the roughly 17× slowdown on delimiter-dense input documented in snek's `rattle/GUIDE.md`. Use the stdlib `Decimal` round-trip lemmas and `bytes`/`joining` rulesets.
  - Handle `# TYPE`, OpenMetrics 1.0 `<name>_created` samples (folded into the matching counter's `Cumulative { start_ms: Some(t) }` rather than stored as separate series), plain Prometheus counters lacking `_created` (`Cumulative { start_ms: None }` so agent restarts establish a zero-spike baseline), gauges, classic histograms, and explicit sample timestamps for past-bucket imports (carried intact so `metrics_store`'s `ingest_historical` can route out-of-window batches directly to Tier 2).
- **Prometheus Remote Write 2.0 protobuf decoder (`rattle/metrics_prom/src/prw2.rt`):**
  - Decode PRW 2.0 protobuf wire frames using bounded cursors built on `metrics_core::varint`: preserve Native Histograms directly into sparse `metrics_sketch::ExpHistogram` and created timestamps into `Cumulative { start_ms }`; translate Prometheus's `STALE_NAN` bit pattern (`0x7ff0000000000002`) into `EndOfSeries` (use `SeriesKind::UntypedEndOfSeries` when metadata is absent), and drop other raw `NaN`/`±Inf` samples and negative counters **per-sample** with an explicit `metrics.invalid_value_dropped` counter rather than aborting valid samples in the same batch.
- **Proofs & verification:**
  - Prove `#![never_panics]`, `#![total]`, OOM-abort freedom under `specs/Allows.antt` (`fallible_allocations` for output buffers and `no_more` for cursor reads), and bounded decode memory on hostile text and protobuf payloads in Rattle.
  - Test against real `vmagent` PRW 2.0 captures and Prometheus / OpenMetrics text fixtures, explicitly verifying cross-tenant scope rejection, reserved `moq.*` refusal from non-relay principals, unknown-start counters emitting `start_ms: None`, `_created` folding, `STALE_NAN` → `EndOfSeries`, per-sample non-stale `NaN`/`±Inf` and negative-counter drop counting, and past-timestamped sample preservation.

## Required

- [Typed series and strict schema](/quest/m0/wire-typed-series-and-strict-schema.md) - supplies wire v4 groups, validated labels and non-zero `RunId`
- [Typed auth, range, and quality primitives](/quest/m0/core-auth-and-range-primitives.md) - supplies `Grant`, `PrincipalRole`, `NonNegativeFinite` and `DataQuality`

## Related

- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - exposes these decoders on `/api/v1/write` and `/api/v1/import/prometheus`
- [Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m3/metrics-agent-scraper.md) - reuses `metrics_prom`'s OpenMetrics text parser when scraping `/metrics`
- [Proven OTLP/HTTP metrics protobuf and JSON parser (metrics_otlp)](/quest/m3/otlp-parser.md) - sibling pure ingest parser crate

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

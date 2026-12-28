# [M] Prometheus Remote Write 2.0, OTLP/HTTP, and local scrape ingest adapters

## Goal

Provide drop-in ecosystem ingestion so existing hosts, exporters (`node_exporter`, `/metrics`), and OTel-instrumented apps can feed `moq-dev/metrics` without code changes:
1. A server-side HTTP ingest adapter accepting **Prometheus Remote Write 2.0** (including Native Histograms + zstd/snappy) and **OTLP/HTTP** metrics (Delta + Cumulative + ExponentialHistograms), translating directly into canonical `metrics_wire` batches.
2. A lightweight companion local scraper/shipper (`moq-metrics-agent`, replacing `vmagent`) that scrapes local loopback Prometheus `/metrics` endpoints and pushes them to a collector over `kixel-net` `PUBLISH` (direct P2P or relayed).

Non-goals: journald full-text log shipping or scraping remote hosts over inbound firewalls (push-only over `kixel-net` `PUBLISH` keeps host firewalls default-drop).

## Plan

- **Proven parser cores in Rattle (`rattle/metrics_adapters/`):**
  - OpenMetrics / Prometheus text exposition parser (`# TYPE`, counters, gauges, classic histograms converted cleanly, timestamps) with strict cardinality/line bounds and `#![never_panics]`.
  - Prometheus Remote Write 2.0 protobuf decoder (preserving Native Histograms directly into `metrics_sketch::ExpHistogram` and explicit created/start timestamps into `Cumulative { start_ms }`).
  - OTLP/HTTP metrics protobuf/JSON decoder preserving `Sum` (Delta + Cumulative), `Gauge`, `ExponentialHistogram`, and resource/scope attributes mapped into canonical `Scope` + `Labels`.
- **Companion local shipper (`moq-metrics-agent`):**
  - Scrapes configured loopback targets on a configurable interval (e.g. 1s or 15s), parses exposition text in Rattle, and pushes compact `metrics_wire` batches via `kixel-net` `PUBLISH` with mTLS identity and bounded local disk/memory retry buffer.
- **Verification:**
  - Prove `#![never_panics]` and bounded decode memory on hostile text/protobuf payloads in Rattle.
  - Interop-test against real `prometheus-node-exporter`, `vmagent` remote-write output, and OpenTelemetry SDK OTLP/HTTP exporters, verifying exact counter, gauge, and exponential histogram fidelity end-to-end.

## Required

- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - transport used by `moq-metrics-agent`
- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts the optional PRW2 / OTLP HTTP endpoints

## Related

- [PromQL read compatibility and typed alerting rules](/quest/m4/promql-compat-and-alerts.md) - completes drop-in VictoriaMetrics/Prometheus replacement

## Hosts

- linux - Rattle proving and native agent binary build run on Linux

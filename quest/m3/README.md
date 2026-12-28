# m3: MoQ transport (kixel-net PUBLISH + timed query tracks), native server, and ingest adapters

## Goal

Wire the proven 3-tier engine to MoQ and the network: ingest via `kixel-net` `PUBLISH` (`Service::MoqPush`) with relay-verified `Metadata`, serve canonical live+historical queries over `Service::Moq` timed tracks, ship the native x86-64 Linux Rattle server binary + HTTP/JSON API, and provide Prometheus Remote Write 2.0, OTLP/HTTP, and local `/metrics` scrape bridges.

## Required

- [m2](/quest/m2/README.md) - depends on the 3-tier engine (`metrics_store`)

# m3: MoQ transport (kixel-net PUBLISH + timed query tracks), native server, unified store driver, and HTTP ingest

## Goal

Wire the proven 3-tier engine to MoQ and the network in the production `moq-metrics` x86-64 Linux server, and push every hot path near hardware limits while removing crutches (fixed thread counts, local whole-block double-buffering, global lock stalls, and `O(S²)` caps): unify `metrics_store` and Linux persistence into one Rattle driver with `MB04`/`MB05` ranged reads and Tier 3 S3 (`tier3-prefix`), ship `moq-auth` JWTs, tenant deletion, and live TLS cert reload, expose native HTTPS `POST /v1/ingest` plus Prometheus Remote Write 2.0 / text / OTLP HTTP bridges, mount `kixel-net` `PUBLISH` (`Service::MoqPush`) and `Service::Moq` timed query tracks, and execute the `perf-*` hardware-limit optimization suite across Tier 1, live views, blocks, compaction, PromQL, edge parsers, and multi-core tenant-sharded server execution.

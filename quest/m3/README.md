# m3: MoQ transport (kixel-net PUBLISH + timed query tracks), native server, unified store driver, and HTTP ingest

## Goal

Wire the proven 3-tier engine to MoQ and the network in the production `moq-metrics` x86-64 Linux server: unify `metrics_store` and Linux persistence into one Rattle driver with `MB04` ranged reads and Tier 3 S3 (`tier3-prefix`), ship `moq-auth` JWTs, tenant deletion, and live TLS cert reload, expose native HTTPS `POST /v1/ingest` plus Prometheus Remote Write 2.0 / text / OTLP HTTP bridges, and mount `kixel-net` `PUBLISH` (`Service::MoqPush`) and `Service::Moq` timed query tracks.

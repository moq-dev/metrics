# [S] Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI

## Goal

Mount `rattle/metrics_promql` and `rattle/metrics_alert` onto `moq-metrics`: expose authenticated Prometheus-compatible HTTP read/metadata endpoints (`/api/v1/query`, `/api/v1/query_range`, `/api/v1/series`, `/api/v1/labels`, `/api/v1/label/<name>/values`) for Grafana shadow validation and migrations, drive the continuous alert evaluation loop with active/standby HA failover and audited HTTP/SMTP webhook delivery, and ship the deterministic `moq-metrics alert-test` CLI replay subcommand.

Non-goals: writing the pure PromQL parser/NFA/evaluator (`/quest/m4/promql-evaluator-core.md`) or the pure alert evaluator/notification state machine (`/quest/m4/alert-engine-core.md`).

## Plan

- **PromQL HTTP endpoints (`rattle/metrics_server/`):**
  - Mount authenticated `/api/v1/query`, `/api/v1/query_range`, `/api/v1/series`, `/api/v1/labels`, and `/api/v1/label/<name>/values` JSON routes on `moq-metrics`, enforcing each caller's granted `ScopeSelector`, executing lowered `metrics_query` v3 leaf selectors against `metrics_store`, and evaluating expressions through `rattle/metrics_promql`.
- **Live alert loop, HA failover, webhook FFI, & `alert-test` CLI (`rattle/metrics_server/`):**
  - Drive `rattle/metrics_alert::Evaluator` on `moq-metrics`'s timer loop for both canonical `metrics_query` pipelines and `metrics_promql` rules, wiring active/standby primary-heartbeat promotion and audited HTTP/SMTP notification transport (Discord, email/SMTP, PagerDuty/incident.io, templated JSON webhooks) plus dead-man heartbeat dispatch.
  - Add the `moq-metrics alert-test` CLI subcommand evaluating rule configs deterministically against fixture series with a simulated clock via `metrics_alert` + `metrics_promql`.
- **Verification:**
  - Integration-test the compiled `moq-metrics` binary with a templated Grafana dashboard using `/api/v1/label/<name>/values`, dual-push HA single-delivery alerting (verifying non-deduping webhooks such as Discord never double-page on primary/standby failover), and deterministic `moq-metrics alert-test` replay fixtures.

## Required

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts the PromQL HTTP endpoints and alert evaluator loop
- [Proven PromQL parser, bounded NFA regex matcher, and vector evaluator (metrics_promql)](/quest/m4/promql-evaluator-core.md) - supplies the proven PromQL parser, NFA regex matcher, and evaluator
- [Proven sans-IO alert evaluator and notification state machine (metrics_alert)](/quest/m4/alert-engine-core.md) - supplies the proven sans-IO alert evaluator and notification state machine

## Related

- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - ingests existing Prometheus/VictoriaMetrics metrics into the same store

## Hosts

- linux - native Rattle server binary and integration tests run on Linux
- x86_64 - native executable backend targets x86-64 Linux

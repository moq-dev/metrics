# [M] PromQL read compatibility and typed alerting rules

## Goal

Add a proven Rattle PromQL read-subset frontend (`/api/v1/query` and `/api/v1/query_range` Prometheus HTTP API compatibility) and an integrated typed alerting rule engine (supporting `for` durations, maintenance-hold suppression, heartbeat dead-man webhooks, and generic Discord/Webhook dispatch) so Prometheus/VictoriaMetrics/Grafana deployments can migrate alerting and dashboards onto `moq-dev/metrics` with zero external alertmanager or Grafana dependency.

Non-goals: 100% obscure PromQL/MetricsQL parity beyond standard operational primitives (`rate`, `increase`, `irate`, `sum`/`avg`/`min`/`max`/`count`/`topk`, `histogram_quantile`, `max_over_time`/`avg_over_time`/`min_over_time`, `absent`, binary vector matching `on()`/`ignoring()`/`group_left()`/`unless`/`or`, scalar arithmetic).

## Plan

- **PromQL subset compiler (`rattle/metrics_promql/`):**
  - Parse operational PromQL expressions in Rattle (`#![never_panics]`, bounded AST) and lower them onto `metrics_query` + `metrics_store` range evaluation (with native `ExpHistogram` support for `histogram_quantile`).
  - Expose Prometheus-compatible `/api/v1/query`, `/api/v1/query_range`, `/api/v1/series`, and `/api/v1/labels` JSON endpoints on `moq-metrics` so existing Grafana dashboards work during shadow validation before switching to native MoQ live UIs.
- **Typed alert evaluator (`rattle/metrics_alert/`):**
  - Declarative rule config (supporting both canonical pipeline queries and PromQL expressions), continuous incremental or periodic evaluation with `for` pending→firing transitions, explicit resolve-on-healthy-value semantics, maintenance-hold suppression hooks, and a built-in heartbeat emitter so external dead-man monitors detect evaluator stalls.
  - Generic webhook dispatcher (Discord, PagerDuty/incident.io/generic JSON templates, bounded payload size, backoff via shared retry rules) + synthetic replay test harness (`moq-metrics alert-test`) evaluating rules deterministically against fixture series with a simulated clock.
- **Verification:**
  - Prove `#![never_panics]` on the PromQL parser and alert state machine (`Pending` / `Firing` / `Resolved` / `Held` transitions).
  - Differential-test PromQL evaluation results against VictoriaMetrics/Prometheus reference vectors across synthetic counters, resets, staleness gaps, histograms, and `on() group_left()` joins, and verify deterministic alert replay tests.

## Required

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts the PromQL HTTP endpoints and alert evaluator loop

## Related

- [Prometheus Remote Write 2.0, OTLP/HTTP, and local scrape ingest adapters](/quest/m3/ingest-adapters.md) - ingests existing Prometheus/VictoriaMetrics metrics into the same store

## Hosts

- linux - Rattle proving runs on Linux

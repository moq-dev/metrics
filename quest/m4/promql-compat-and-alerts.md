# [M] PromQL read compatibility and typed alerting rules

## Goal

Add a proven Rattle PromQL read-subset frontend (`/api/v1/query` and `/api/v1/query_range` Prometheus HTTP API compatibility) and an integrated typed alerting rule engine (supporting `for` durations, maintenance-hold suppression, heartbeat dead-man webhooks, and generic Discord/Webhook dispatch) so Prometheus/VictoriaMetrics/Grafana deployments can migrate alerting and dashboards onto `moq-dev/metrics` with zero external alertmanager or Grafana dependency.

Non-goals: 100% obscure PromQL/MetricsQL parity beyond standard operational primitives (`rate`, `increase`, `irate`, `sum`/`avg`/`min`/`max`/`count`/`topk`, `histogram_quantile`, `max_over_time`/`avg_over_time`/`min_over_time`, `absent`, binary vector matching `on()`/`ignoring()`/`group_left()`/`unless`/`or`, scalar arithmetic).

## Plan

- **PromQL expression evaluation layer (`rattle/metrics_promql/`):**
  - Parse operational PromQL expressions in Rattle (`#![never_panics]`, bounded AST) into a dedicated `metrics_promql` plan layer sitting **above** `metrics_query` v2 leaf selectors and `metrics_store` range scans — keeping `m1`'s canonical single-pipeline track AST small and hash-stable while owning full regex label matchers (`=~`, `!~`, bounded linear-time NFA), binary vector operators, `on()`/`ignoring()`/`group_left()`/`unless`/`or`, scalar arithmetic, `irate`, `absent`, `*_over_time`, and native `ExpHistogram` `histogram_quantile`.
  - Because `metrics_promql` runs on the native Linux server (not `wasm32`), use Rattle's proved 0.5-ULP **`f64::*_nearest` / `*_almost_nearest`** elementary functions (`ln_nearest`, `exp_nearest`, `log2_nearest`, `log10_nearest`, `powf_almost_nearest`) for PromQL math functions so results are bit-identical across x86-64/ARM64/Rust, and use `CallsEnd`/`CallsNeverPanic` on PromQL operator dispatch tables.
  - Expose authenticated Prometheus-compatible `/api/v1/query`, `/api/v1/query_range`, `/api/v1/series`, `/api/v1/labels`, and `/api/v1/label/<name>/values` JSON endpoints (each enforcing the caller's scope grant) on `moq-metrics` so existing Grafana dashboards (including `label_values()` template variables) work during shadow validation before switching to native MoQ live UIs.
- **Typed alert evaluator (`rattle/metrics_alert/`):**
  - Declarative rule config (supporting both canonical pipeline queries and PromQL expressions), continuous incremental or periodic evaluation with `for` pending→firing transitions, explicit resolve-on-healthy-value semantics, maintenance-hold suppression hooks, alert grouping/repeat intervals, and a built-in heartbeat emitter so external dead-man monitors detect evaluator stalls.
  - **HA deduplication:** in a dual-push active/active HA pair, either designate a single alerting-enabled node (with standby promotion on primary heartbeat loss) or emit a deterministic `(rule_id, fingerprint, starts_at)` deduplication key to receivers that support it, so non-deduping webhooks (such as Discord) never double-page per incident.
  - Generic notification router supporting Discord, email/SMTP, PagerDuty/incident.io, and templated JSON webhooks (bounded payload size, backoff via shared retry rules) + synthetic replay test harness (`moq-metrics alert-test`) evaluating rules deterministically against fixture series with a simulated clock.
- **Verification:**
  - Prove `#![never_panics]` on the PromQL parser/evaluator and alert state machine (`Pending` / `Firing` / `Resolved` / `Held` transitions).
  - Differential-test PromQL evaluation results against VictoriaMetrics/Prometheus reference vectors across synthetic counters, resets, staleness gaps, histograms, and `on() group_left()` joins; verify a templated Grafana dashboard using `/api/v1/label/<name>/values`, HA single-delivery alerting, and deterministic alert replay tests.

## Required

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts the PromQL HTTP endpoints and alert evaluator loop

## Related

- [Server-side Prometheus Remote Write 2.0, text import, and OTLP/HTTP ingest adapters](/quest/m3/ingest-adapters.md) - ingests existing Prometheus/VictoriaMetrics metrics into the same store

## Hosts

- linux - Rattle proving runs on Linux

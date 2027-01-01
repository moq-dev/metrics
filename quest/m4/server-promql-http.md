# [M] Mount PromQL HTTP read and metadata endpoints on moq-metrics

## Goal

Mount `rattle/metrics_promql` onto `moq-metrics` to expose authenticated Prometheus-compatible HTTP read and metadata endpoints (`/api/v1/query`, `/api/v1/query_range`, `/api/v1/series`, `/api/v1/labels`, `/api/v1/label/<name>/values`) for Grafana shadow validation and VictoriaMetrics/Prometheus migrations.

Non-goals: writing the pure PromQL parser/NFA/evaluator (`rattle/metrics_promql`), mounting the live alert evaluation loop or webhook/SMTP delivery (tracked in [Mount live alert loop, HA webhook/SMTP delivery, and alert-test CLI on moq-metrics](/quest/m4/server-alerting-and-cli.md)), or weakening native canonical query semantics.

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Split PromQL HTTP endpoints from alerting/webhooks/CLI:** PromQL read and metadata endpoints require zero outbound network or Landlock egress changes and can ship as soon as server hardening and `metrics_promql` cleanup land, whereas live alert delivery depends on the outbound TLS + Landlock egress seam from Tier 3 S3 (rejected: keeping PromQL HTTP, live alerting, webhook/SMTP FFI, and `alert-test` CLI bundled in one mis-sized `[S]` quest).

- **PromQL HTTP endpoints (`rattle/metrics_server/`, route/request parsing in `rattle/metrics_server_core/`):**
  - Parse/authorize the PromQL HTTP routes (`/api/v1/query`, `/api/v1/query_range`, `/api/v1/series`, `/api/v1/labels`, `/api/v1/label/<name>/values`, `GET`/`POST`, requiring `Action::Query` / `subscribe`) in `metrics_server_core`, while keeping `rattle/metrics_promql` evaluation and `metrics_store::scan_raw_series` wiring strictly in native-only `rattle/metrics_server/` (never reachable from `metrics_server_core`'s wasm32-translated exports, since `metrics_promql` is native-only per `quest.toml:205`).
  - Expose a reusable store-backed PromQL evaluator helper inside `rattle/metrics_server/` (reused by `m4/server-alerting-and-cli.md` for alert rules), enforcing each caller's granted `ScopeSelector` and `PrincipalRole` before any store scan, bounding work/memory ceilings and aggregate response-buffer budgets, and serializing Prometheus-compatible JSON envelopes (`status`, `data`, `warnings` surfacing `DataQuality` degradation honestly).
  - Execute queries off the `epoll` accept/read hot loop (matching `m3/server-hardening-and-landlock-compat.md`) so heavy PromQL range panels never stall live peers.
- **Verification:**
  - Integration-test the compiled `moq-metrics` binary against a templated Grafana dashboard workflow exercising `/api/v1/labels`, `/api/v1/label/<name>/values`, `/api/v1/series`, `/api/v1/query`, and `/api/v1/query_range`, verifying cross-tenant scope isolation (`403`/empty), classic and native histogram `histogram_quantile` panels, and `DataQuality` warnings on degraded scopes.
  - Regenerate and publish MIR for `metrics_server_core` and `metrics_server`; pass `nix develop --command just ci` on x86-64 Linux.

## Required

- [Strip email wire framing from metrics_alert, fix HA double-page, and fix OTLP/PRW2/PromQL regressions](/quest/m3/adapters-promql-and-alert-cleanup.md) - settles `metrics_promql` classic-histogram work-budget and `+INF` fixes before mounting
- [Fix metrics_server NTP clock-jump wedge, Landlock <6.12 fallback, lock/buffer bounds, and sleep tests](/quest/m3/server-hardening-and-landlock-compat.md) - settles non-blocking query execution, lock leveling, and aggregate response-buffer bounds

## Related

- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - ingests existing Prometheus/OTel metrics queried by these endpoints
- [Mount live alert loop, HA webhook/SMTP delivery, and alert-test CLI on moq-metrics](/quest/m4/server-alerting-and-cli.md) - shares `metrics_promql` for alert rule evaluation

## Hosts

- linux - native Rattle server binary and integration tests run on Linux
- x86_64 - native executable backend targets x86-64 Linux

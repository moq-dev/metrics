# [M] Fix PromQL HTTP correctness, Grafana compatibility, pushdown, and honest output budgets

## Goal

Make the HTTPS Prometheus read API shipped in `#143` (`rattle/metrics_server/src/{promql,prom_json}.rt`, `rattle/metrics_server_core/src/{prom,http,engine}.rt`, `rattle/metrics_promql/src/eval.rt`) correct and compatible with real Grafana and Prometheus clients, while removing its false 422 rejections and hidden heap-amplification hole so its test suite becomes the oracle for [Replace O(S^2) PromQL index and per-step cloning with columnar sliding-window evaluation](/quest/m3/perf-promql-evaluator.md).

Non-goals: rewriting `metrics_promql`'s `Index` to O(1) hashing, replacing flat range `Vector`s with columnar `Matrix`, or implementing incremental sliding windows (all owned by [Replace O(S^2) PromQL index and per-step cloning with columnar sliding-window evaluation](/quest/m3/perf-promql-evaluator.md)), or changing multi-tenant server admission fairness ([Add per-tenant query admission fairness, unified .self role checks, and monotonic block pins](/quest/m3/server-tenant-isolation-and-pin-safety.md)).

## Plan

Decided 2027-01-02 (`Orchestrator:`, `/quest-plan` advice from `claude-opus-5-6` on PromQL HTTP correctness vs `#148` perf rewrite):
- ✅ **Land PromQL correctness & Grafana compatibility in `m3` ahead of `m3/perf-promql-evaluator.md`:** Deleting `convert()`'s blunt `steps * input_series` pre-check while enforcing byte-bounded output limits at result append + charging label *bytes* (not just count) in `sample()` fixes both false 422s on aggregated multi-step panels within the current 65,536 raw-point scan ceiling and the hidden ~390 MiB–6 GB label-copying hole immediately, and gives `m3/perf-promql-evaluator.md` an exact compatibility oracle when it lifts the 65,536 raw-point ceiling alongside columnar `Matrix` output (rejected: bundling correctness with server tenant-isolation fixes; deleting `steps *` without charging label bytes in `sample()`; putting this in `m4` where `m3/perf-promql-evaluator.md` cannot require it).
- ✅ **Count a native `DeltaCounter`'s first increase whenever its interval start is known and inside the window, for any sample count:** Preserve Prometheus's standard two-sample rule for cumulative counters, while for native `DeltaCounter` series whose first sample carries a known interval start inside the window, count that first increase and start the rate span at that interval start across 1, 2, or N samples (preventing `increase()`/`rate()` from dropping when a second sample arrives).

- **1. Replace `convert()`'s blunt `steps *` pre-check with honest byte-bounded output & work accounting (`rattle/metrics_server/src/promql.rt`, `rattle/metrics_promql/src/eval.rt`):**
  - Delete both `steps * count <= MAX_OUTPUT` and `width * steps` pre-checks for range queries in `promql.rt:104-121` (which currently reject aggregated multi-step `sum(rate(...))` queries like 100 series × 1,441 steps even when the raw scan reads well under `MAX_POINTS = 65,536`). Keep the existing input ceilings (`MAX_SERIES`, `MAX_POINTS = 65,536` — lifted later by `m3/perf-promql-evaluator.md` — and each series' label bytes counted once).
  - Charge label **bytes** (not just label count, matching `index.rt`'s `bulk` accounting) in `metrics_promql/src/eval.rt`'s `sample()` work budget so max-width labels (`64 × 384 B`) cannot allocate gigabytes of copies under `MAX_WORK`.
  - Enforce explicit output sample-count and byte ceilings where `evaluate_range` appends results (giving `m3/perf-promql-evaluator.md` one clean seam to preserve when switching to columnar `Matrix`).
- **2. Fix native histogram serialization, overflow classification, coexisting `SeriesKind`s, and `DeltaCounter` intervals (`rattle/metrics_server/src/{promql,prom_json}.rt`, `rattle/metrics_server_core/src/http.rt`, `rattle/metrics_promql/src/eval.rt`):**
  - In `prom_json.rt:108-127`, clamp/serialize valid max-exponent `ExpHistogram` upper bucket edges (`edge(offset + 1, scale)` overflowing to `+Inf`) as `"+Inf"` (and `"-Inf"` on the negative side) instead of failing with `QueryError::Overflow` (HTTP 400).
  - Map `QueryError::Overflow` explicitly to HTTP `422` (`errorType: "execution"`) in `metrics_server_core/src/http.rt:163-173` instead of falling through to `400` (`bad_data`).
  - Handle coexisting native `SeriesKind`s with identical `(scope, metric, labels)` (e.g., `GaugeInt` + `GaugeFloat` or `CounterInt`/`CounterFloat`/`Delta`/`Cumulative` transitioning within a range) cleanly during `promql.rt:67-84` / `eval.rt:277` instead of failing with HTTP 400 `Invalid`.
  - In `metrics_promql/src/eval.rt:332-340`, count the first native `DeltaCounter` increase whenever its interval start is known and inside `[window]` (starting the span at that interval start, for 1, 2, or N samples so adding a second sample never drops the first increase), while preserving Prometheus's two-sample rule for cumulative counters.
- **3. Grafana & Prometheus HTTP API compatibility + pushdown (`rattle/metrics_server_core/src/{prom,http,engine}.rt`, `rattle/metrics_server/src/promql.rt`):**
  - Support standard Prometheus query parameters in `prom.rt:183-209`: implement `lookback_delta` (passing it to `evaluate_instant`/`evaluate_range`), enforce `timeout` (bounded by server request ceiling), and accept `stats` cleanly instead of returning HTTP 400.
  - Extend `prom.rt:75-80` (`duration`) to parse compound Prometheus durations (`1m30s`, `1h30m`, `1y`) and rounded sub-millisecond decimal steps (`step=14.9999`) emitted by Grafana's dynamic step calculator.
  - Mount `/api/v1/metadata` (returning scoped metric metadata within the authenticated grant) for Grafana's metric explorer/autocomplete.
  - Push `Prefix`, `In`, `Glob`, and `moq_scope` scope-narrowing predicates down into `RawScan` in `promql.rt:43-47` so selective regex/scope queries do not scan unrelated series, prematurely trip `MAX_SERIES`, or emit false `OVERFLOW_EXCLUDED` warnings.
  - Fix metadata queries with `end < raw_from_ms` and omitted `start` (`metrics_server_core/src/engine.rt:247`) to return `422 resolution_unavailable` instead of `400 invalid_query`.
  - Close the unauthenticated route-existence oracle (`metrics_server_core/src/http.rt:139-143`): pick the Prometheus vs native JSON error envelope purely from the `/api/v1/` path prefix before route lookup, whether or not the route exists.
  - Ensure scalar-only queries (`leaves.is_empty()`, e.g. `query=1`) check live `is_steady()` consistently with leaf queries, and align `totals.queries` accounting on closed clocks (`store.rt:228` vs `store.rt:245`).
- **4. Verification:**
  - Add integration and unit tests covering: aggregated multi-step `sum(rate(...))` range queries whose `steps * input_series > 65,536` while staying within `MAX_POINTS = 65,536` raw input points (e.g., 100 series × 1,441 steps); hostile max-label range query bounded tightly by work/output byte limits; max-exponent `ExpHistogram` JSON serialization (`+Inf` edge) and `422 execution` on arithmetic overflow; Grafana params (`timeout`, `lookback_delta`, `stats`, `1m30s`, `step=14.9999`) and `/api/v1/metadata`; `Prefix`/`In`/`Glob`/`moq_scope` pushdown without false `OVERFLOW_EXCLUDED`; coexisting `GaugeInt`/`GaugeFloat` and `CounterInt`/`CounterFloat` series; native `DeltaCounter` `increase()`/`rate()` across the 1-to-2-sample transition vs cumulative two-sample rule; metadata `end < raw_from_ms` returning 422; and identical unauthenticated 401 envelopes for `/api/v1/query` vs `/api/v1/nonexistent`.
  - Regenerate and publish MIR across `metrics_promql`, `metrics_server_core`, and `metrics_server`; pass `nix develop --command just ci` (including x86-64 `test-server` and `promtool test rules`).

## Related

- [Add per-tenant query admission fairness, unified .self role checks, and monotonic block pins](/quest/m3/server-tenant-isolation-and-pin-safety.md) - touches `metrics_server` query dispatch and auth
- [Mount live alert loop, HA webhook/SMTP delivery, and alert-test CLI on moq-metrics](/quest/m4/server-alerting-and-cli.md) - reuses `promql::Reader::evaluate`

## Hosts

- linux - Rattle proving, `promtool`, and native server integration tests require Linux
- x86_64 - native `moq-metrics` executable backend targets x86-64 Linux

# [S] Support classic bucket vectors in metrics_promql histogram_quantile

## Goal

Extend `Function::Quantile` in `rattle/metrics_promql` (`src/vector.rt`) so `histogram_quantile(q, ...)` evaluates classic Prometheus/OTLP `_bucket{le}` numeric vectors in addition to native `ExpHistogram` rows, enabling `histogram_quantile(0.99, sum by (le) (rate(<name>_bucket[5m])))` for both `metrics_prom` classic histograms and `metrics_otlp` explicit-bucket histograms.

Non-goals: changing native `ExpHistogram` quantile estimation (`rattle/metrics_sketch`), adding classic histograms to `metrics_query` v3 or `metrics_live`, or altering `metrics_wire` framing.

## Plan

- **Classic bucket grouping & interpolation (`rattle/metrics_promql/src/vector.rt`):**
  - When `Function::Quantile(q)` receives numeric samples (`Value::Number`), partition numeric rows from native `Value::Histogram` rows (which keep their existing `histogram::quantile` path).
  - For numeric rows:
    - Parse the `le` label as a finite binary64 bound or `+Inf` (rows missing `le` or with an unparseable `le` are skipped and mark `TYPE_MISMATCH_SKIPPED` if usable rows exist).
    - Group valid bucket rows by `(origin, all labels except "le")` using the existing bounded `Index`, stripping `__name__` and `le` from each output sample.
    - Sort each group's buckets by ascending `le` bound (`+Inf` last), coalescing equal parsed `le` bounds (e.g. `le="1"` and `le="1.0"` from different exporters) by summing their counts before the monotonic clamp, and charge every row, label copy, and comparison against the shared `work` budget.
    - Match Prometheus's `bucketQuantile` semantics: require at least 2 buckets with `+Inf` as the top bucket, enforce cumulative monotonicity (clamping decreasing bucket counts forward as Prometheus does), drop zero-total-count (idle) groups silently with **no quality flag** (matching native `ExpHistogram` rows so idle routes never degrade active routes or trip `metrics_alert`), drop non-finite arithmetic overflow results with `DataQuality::OVERFLOW_EXCLUDED` (matching `metrics_promql`'s existing arithmetic overflow handling), and linearly interpolate within the containing bucket (including negative lower bounds, `q == 0`, and `q == 1`).
    - Propagate unioned `DataQuality` per output group and preserve existing mixed-kind `TYPE_MISMATCH_SKIPPED` / `TypeMismatch` semantics.
- **Proofs & verification:**
  - Preserve `#![never_panics]`, `#![total]`, and function-level `("", no_more)` / `fallible_allocations` in `rattle/metrics_promql/specs/Allows.antt` (keeping bound parsing and interpolation `no_more`).
  - Add classic-histogram `histogram_quantile` vectors (including `sum by (le) (rate(...))`, coalesced `le="1"` + `le="1.0"` bounds, one idle + one busy group asserting `DataQuality::EXACT`, negative bounds, non-monotonic bucket clamping, missing `+Inf`, empty buckets, and mixed native+classic inputs) to `tests/metrics_promql.yml` verified by pinned `promtool test rules`, plus Rust OOM-injection and work-budget tests in `tests/metrics_promql.rs`.
  - Update `rattle/metrics_promql/README.md`, regenerate and publish MIR (`nix develop --command quest gate snek prove --write --affected metrics_promql`, `quest gate snek upload`), and pass `nix develop --command just ci --all`.

## Related

- [Translate OTLP explicit-bucket Histograms into classic counter series (metrics_otlp)](/quest/m4/otlp-explicit-histograms.md) - produces classic `_bucket{le}` counter series consumed by `histogram_quantile`
- [Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI](/quest/m4/promql-compat-and-alerts.md) - exposes `metrics_promql` over HTTP

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux

# [M] Proven PromQL parser, bounded NFA regex matcher, and vector evaluator (metrics_promql)

## Goal

Ship `rattle/metrics_promql`: a pure, zero-I/O proven Rattle PromQL read-subset parser, bounded linear-time NFA regex matcher (`=~`, `!~`), AST-to-`metrics_query` v3 leaf-selector lowerer, and instant/range vector evaluator sitting cleanly above `metrics_query` v3 so PromQL semantics prove and differential-test against Prometheus/VictoriaMetrics vectors in parallel with `m1`/`m2`/`m3`.

Non-goals: 100% obscure PromQL/MetricsQL parity beyond standard operational primitives, mounting `/api/v1/*` HTTP endpoints on `moq-metrics` (`/quest/m4/promql-compat-and-alerts.md`), or adding regex matchers to Tier-1 `metrics_query` canonical tracks.

## Plan

- **PromQL parser & bounded AST (`rattle/metrics_promql/src/parse.rt`):**
  - Parse operational PromQL expressions in Rattle (`#![never_panics]`, bounded token/AST depth and node budgets): instant/range vector selectors, `rate`, `increase`, `irate`, `sum`/`avg`/`min`/`max`/`count`/`topk`, `histogram_quantile`, `max_over_time`/`avg_over_time`/`min_over_time`, `absent`, binary vector matching (`on()`/`ignoring()`/`group_left()`/`unless`/`or`), and scalar arithmetic.
- **Bounded linear-time NFA regex matcher (`rattle/metrics_promql/src/regex.rt`):**
  - Implement a zero-backtracking linear-time NFA matcher for PromQL `=~` and `!~` label matchers with hard caps on compiled NFA states and match steps so hostile regexes fail loud instead of hanging or OOMing, keeping `metrics_query` v3 canonical tracks small and regex-free.
- **Leaf lowering & pure sans-IO vector evaluator (`rattle/metrics_promql/src/eval.rt`):**
  - Lower vector selectors into `metrics_query` v3 leaf selectors intersected with the caller's `ScopeSelector` grant (pushing exact/prefix/glob/in predicates down into `metrics_query` / `metrics_store` and applying `=~`/`!~` regex filters in `metrics_promql`).
  - Evaluate instant and range queries purely over supplied series slices (counters with `Option<start_ms>` reset handling, gauges, staleness gaps, and native sparse `metrics_sketch::ExpHistogram` for `histogram_quantile`).
  - Because `metrics_promql` runs on the native Linux server (not `wasm32`), use Rattle's proved 0.5-ULP **`f64::*_nearest` / `*_almost_nearest`** elementary functions (`ln_nearest`, `exp_nearest`, `log2_nearest`, `log10_nearest`, `powf_almost_nearest`) for PromQL math functions so results are bit-identical across x86-64/ARM64/Rust, and use `CallsEnd`/`CallsNeverPanic` on PromQL operator dispatch tables.
- **Proofs & verification:**
  - Prove `#![never_panics]`, OOM-abort freedom under `specs/Allows.antt` with `fallible_allocations`, and bounded AST/NFA resource ceilings in Rattle.
  - Differential-test `metrics_promql` evaluation outputs against VictoriaMetrics/Prometheus reference vectors across synthetic counters, resets, staleness gaps, exponential histograms, regex matchers, and `on() group_left()` joins.


Decided 2026-12-28 (afk, `/quest-afk` anti-misuse contract):
- ✅ Require query v3 `AuthorizedPlan` and `Grant`-authorized `scan_raw_series`. Propagate `DataQuality`, mark mixed-kind skips as `TYPE_MISMATCH_SKIPPED`, and fail with `TypeMismatch` when no usable kind remains.

## Required
- [Fail-closed query v3 and typed auth](/quest/m1/query-fail-closed-and-typed-auth.md) - supplies `AuthorizedPlan` and query v3
- [Typed auth, range, and quality primitives](/quest/m0/core-auth-and-range-primitives.md) - supplies `Grant`, `DataQuality`, and `TYPE_MISMATCH_SKIPPED`

## Related

- [Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI](/quest/m4/promql-compat-and-alerts.md) - exposes `metrics_promql` on `/api/v1/query`, `/api/v1/query_range`, and metadata endpoints
- [Proven sans-IO alert evaluator and notification state machine (metrics_alert)](/quest/m4/alert-engine-core.md) - consumes evaluated PromQL results in alert rules

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

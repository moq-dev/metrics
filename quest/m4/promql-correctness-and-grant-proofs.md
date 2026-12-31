# [S] Fix metrics_promql overflow/type-mismatch, parser, and join bugs, and prove Grant confinement

## Goal

Fix the verified PromQL evaluation, parser, vector-matching, and duplicate-kind bugs in `rattle/metrics_promql` and add Tier-A MIR `ensures` postconditions proving `Grant` isolation across the crate's entry points before mounting PromQL HTTP routes on `moq-metrics` (`/quest/m4/promql-compat-and-alerts.md`).

Non-goals: adding new PromQL functions/subqueries, changing `counter()`'s Prometheus-matching threshold-before-zero-clamp extrapolation (`eval.rt:266-271`), or mounting HTTP endpoints (`/quest/m4/promql-compat-and-alerts.md`).

## Plan

- **Evaluation correctness fixes (`rattle/metrics_promql/src/{eval,vector}.rt`):**
  - **Fix `TypeMismatch` on all-overflow numeric results (`vector.rt:591-612`, `eval.rt:646-660`):** track an explicit `usable: bool` flag (set `true` on numeric overflow such as `1 / 0`, matching `vector::apply:513`) in both `vector::binary` and `evaluate_range` so `1 / x` over a gauge `0.0` plus a skipped histogram returns `Ok(empty, OVERFLOW_EXCLUDED | TYPE_MISMATCH_SKIPPED)` instead of `Err(QueryError::TypeMismatch)`.
  - **Fix duplicate-kind tracking in `scan_raw_series` (`eval.rt:218-221`):** store an accumulated `kinds_mask: u8` per series key instead of comparing only against the first series's `kinds` (preventing `[Counter, Gauge, Gauge]` from bypassing duplicate-Gauge rejection), and remove the throwaway `AuthorizedPlan` allocation (`eval.rt:191-194`) by calling `selector.matches_scope` directly after `grant.allows(path)`.
  - **Fix deterministic `sum()`, cache work-budget propagation, and `classic_quantile` edge cases:**
    - Make `aggregate` `sum()` over mixed `Number` + `Histogram` groups (`vector.rt:421-466`) input-order-independent.
    - Propagate `Err(QueryError::Limit)` immediately inside `merge_cached` (`eval.rt:312-319`) instead of swallowing work exhaustion and re-scanning the window.
    - Set `DataQuality::OVERFLOW_EXCLUDED` on `classic_quantile` (`vector.rt:407`) when `q == 0` with an empty first positive bucket (matching `0/0 = NaN` behavior), guard negative bucket counts (`previous < 0.0`), and accept Prometheus `"Inf"`/`"+inf"` bounds alongside `"+Inf"`.
- **Parser & vector-matching fixes (`rattle/metrics_promql/src/parse.rt`, `vector.rt:544-552`):**
  - **Handle unary `+` properly (`parse.rt:386`):** stop silently dropping unary `+`; push it onto `pending` (enforcing `MAX_AST_DEPTH = 32` and rejecting `Shape::Range` like `+requests[5m]` and `rate(+requests[5m])`).
  - **Fix `on`/`ignoring` + `group_left` validation (`parse.rt:196-204`):** require `explicit` (`on` or `ignoring`) before `group_left` and reject `__name__` and non-peer label keys in `group_left(...)` at parse time (instead of failing at runtime inside `join_labels`), while keeping `ignoring(...) group_left(...)` behavior aligned with pinned `promtool`.
  - **Fix selector limit error (`parse.rt:217-244`):** return `QueryError::Limit` (not `Invalid`) when `{__name__="up", <32 matchers>}` exceeds `MAX_PREDICATES`.
- **Tier-A `Grant` confinement proofs & verification (`rattle/metrics_promql/`):**
  - Add MIR `ensures` postconditions proving `Grant` isolation on `scan_raw_series`, `lower_selector`, `evaluate_instant`, `evaluate_range`, and `Access::prefix` (matching `metrics_query` and `AGENTS.md` Tier-A bar), and document them in `rattle/metrics_promql/README.md`'s `<!-- proven -->` table.
  - Add targeted Rust tests in `tests/metrics_promql.rs` (and `promtool`-verified vectors in `tests/metrics_promql.yml` where applicable) for every bug above.
  - Regenerate and upload MIR for `metrics_promql`; pass `nix develop --command just ci`.

## Related

- [Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI](/quest/m4/promql-compat-and-alerts.md) - mounts `metrics_promql` on `/api/v1/query*`

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux

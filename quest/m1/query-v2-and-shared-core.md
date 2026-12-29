# [M] Revise metrics_query to AST/track v2 on metrics_core and drop Tier-1 regex

## Goal

Upgrade `rattle/metrics_query` to AST and canonical track format v2 before `metrics_live` and `metrics_serve` lock track URLs: share `metrics_core` scope/text/varint primitives, separate metric pipelines (with orthogonal `aggregate` + `topk`) from raw structured event streams, replace Tier-1 `Regex` with bounded `In`/`Prefix`/`Glob` plus a proven `Plan::matches_labels` evaluator, omit duplicated scope prefixes from `<b64url>` track suffixes, fix parser whitespace/duration ergonomics, and borrow `&Plan` on canonicalization entry points.

Non-goals: full PromQL expression parsing or regex matching (owned by `/quest/m4/promql-compat-and-alerts.md`).

## Plan

- **Shared primitives (`metrics_core`):**
  - Depend on `metrics_core`, deleting duplicated `valid_scope`, `has_wildcard`, `boundary_prefix`, `valid_text`, and varint codecs from `metrics_query` (eliminating per-call `Vec` allocation in `valid_scope` and escape-handling drift).
- **Query AST v2 (`rattle/metrics_query/src/ast.rt`):**
  - Split `Plan` cleanly by signal kind:
    - `QueryKind::Metrics { name: Option<String>, rate: RateOp, aggregate: AggregateOp, group_by: Vec<GroupKey>, topk: Option<TopKSpec> }` — making `topk(k, order_by)` orthogonal to `sum`/`avg`/`min`/`max`/`count`/`count_distinct`/`quantile`, and distinguishing omitted metric name (`None`) from a literal name.
    - `QueryKind::Events { kind: Option<String>, rollup: Option<EventRollup> }` — supporting raw filtered structured event streams as well as optional per-step rollups without masquerading as `Sum`.
  - Replace `PredicateOp::Regex` in Tier-1 canonical tracks with `Equal`, `NotEqual`, `Prefix`, `Glob`, and bounded `In(Vec<String>)` (sorted, deduplicated, hard-capped value set); ship a proven `#![never_panics]` `#![total]` `Plan::matches_labels` evaluator inside `metrics_query` so `metrics_live`, `metrics_block`, and `metrics_store` share one predicate matcher.
- **Tokenizer & grammar ergonomics (`rattle/metrics_query/src/parse.rt`):**
  - Replace exact-space substring checks (`" == "`, `" by "`) with a small bounded tokenizer accepting flexible whitespace around operators, parens, and keywords (`where region=='eu'`, `sum  by (region)`), supporting `events('scope')` alongside `metrics('scope')`, and parsing `ms`, `s`, `m`, `h`, and `d` durations.
- **Track format v2 & borrowed handle API (`canonical.rt`, `decode.rt`):**
  - Bump canonical plan version byte to `2`.
  - In `track_name()` (`<scope>/.metrics/q/<base64url>`), encode the plan payload **without** repeating `scope.prefix` (reconstructing `scope.prefix` from `<scope>` on `decode_track`), shrinking deep-scope track names and eliminating outer/inner scope mismatches.
  - Change `encode_plan`, `hash_plan`, and `name_plan` to take `&Plan` (matching `matches_plan`) so Rust and WASM callers reuse one parsed handle without re-parsing.
- **Proofs & verification:**
  - Keep `#![never_panics]`, `#![total]`, `specs/Allows.antt`, `Plan::authorize` / `matches_plan` scope-containment proofs, and canonical round-trip proof.
  - Update `tests/metrics_query.rs`, `tests/metrics_query.mjs`, `tests/metrics_query_vectors.txt`, and `rattle/metrics_query/README.md`, covering composed `rate(10s) | sum by (country) | topk(10, value)`, raw `events('...') | where kind == 'moq.session.failed'`, `In` / `Glob` matching, `ms`/`d` durations, and flexible whitespace across Rust, WasmGC, and LLVM wasm32.

## Required

- [Extract metrics_core and unify ExpHistogram into one bit-exact sparse core](/quest/m0/core-and-sparse-histogram.md) - supplies shared `Scope`, `ScopeSelector`, `valid_text`, and canonical varints

## Related

- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - executes v2 `Plan`s and `Plan::matches_labels`
- [Serve canonical live+historical queries over Service::Moq timed tracks](/quest/m3/moq-query-tracks.md) - serves v2 `<scope>/.metrics/q/<b64url>` tracks
- [PromQL read compatibility and typed alerting rules](/quest/m4/promql-compat-and-alerts.md) - owns full regex label matching (`=~`, `!~`) above `metrics_query`

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

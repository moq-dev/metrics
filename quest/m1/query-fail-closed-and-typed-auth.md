# [M] Enforce fail-closed query grammar, typed AuthorizedPlan, and anti-DoS limits (metrics_query v3)

## Goal

Upgrade `rattle/metrics_query` to AST and canonical track format v3 (after PR #25 lands v2) so real-world labels `name` and `kind` never collide with metric/event selection, omitting a metric name or aggregate never silently sums unrelated metrics, ungrouped `topk` and contradictory/cache-fragmenting predicates fail at parse time, `every 1ms` live-tick DoS is rejected, `prefix(depth)` is unambiguously relative to the queried scope, authorization is enforced at compile time via `AuthorizedPlan`, and unseeded 64-bit FNV-1a plan hashes are eliminated before `metrics_live` and `metrics_serve` lock track URLs.

Non-goals: implementing PromQL syntax or NFA regex matching (`/quest/m4/promql-compat-and-alerts.md`), or executing queries against `metrics_ring` (`/quest/m1/incremental-views.md`).

## Plan

Decided 2026-12-28 (afk, /quest-afk):
- ✅ **Move metric name and event kind into the source selector (`metrics('<scope>', '<name>')` / `events('<scope>'[, '<kind>'])`) and require explicit metric name + aggregate:** Today v2 reserves `where name == '...'` and `where kind == '...'` and rejects label predicates with those keys — breaking standard Prometheus/K8s/systemd metrics (`node_systemd_unit_state{name="sshd.service"}`, `container_memory_bytes{name="web"}`) while silently defaulting `metrics('cdn/**')` to `name: None | raw | sum` (adding bytes, sessions, and latency together!). Making `<metric_name>` required in `metrics('<scope>', '<name>')` and requiring an explicit aggregate stage eliminates both bugs and frees `where name == '...'` / `where kind == '...'` for real labels (alternatives: add `@name` / `__name__` magic syntax inside `where`; keep `name: None` and forbid label `name`).
- ✅ **Split `Plan` from `AuthorizedPlan` (requiring `&metrics_core::Grant`) and delete unseeded FNV-1a `hash_plan()`:** Today `Plan::new` returns the same `Plan` type as `parse`/`decode_track` without checking any grant, `matches_plan(plan, grant, scope, overflow)` takes two swappable `&str` arguments, and `canonical_hash()` exposes unseeded 64-bit FNV-1a (trivial collisions / hash-flooding risk if keyed by downstream view caches). Making `AuthorizedPlan` constructible only via `&Grant` (using `metrics_core::ScopeSelector` directly, now proven by Issue #27) and deleting unseeded FNV-1a `hash_plan()` (having live-view tables key on `canonical_bytes` with `SeededState` SipHash-1-3) makes unauthorized execution and FNV-1a collision attacks impossible (alternatives: keep runtime-only `authorize(&str)` checks; keep FNV-1a with a doc warning).
- ✅ **Reject ungrouped `topk`, contradictory/redundant predicates, `every < 100ms` DoS steps, and absolute `prefix(depth)`:** Allowing `every 1ms` (introduced by `ms` duration parsing in v2) lets untrusted subscribers force 1,000 MoQ ticks/sec per track; absolute `prefix(depth)` lets tenants group above their grant and breaks portable dashboards; ungrouped `topk` silently ranks 1 scalar row; and `k in ('a')` fragments relay track caches against `k == 'a'`. Making all four parse/AST errors, defaulting omitted `stale` to `max(30s, every)` so `every 1m`/`every 90s` remain valid while rejecting explicit `stale < every`, and exporting one shared `SignalOperatorMatrix` (`HistogramQuantile` + `Increase` only for `ExpHistogram`; `Rate`/`Increase` for `Counter`; `Raw`/`Delta` for `Gauge`) fails closed at parse and attach time (alternatives: clamp `every_ms` silently in `metrics_live`; leave `prefix(depth)` absolute; allow `Rate` on histograms).
- ✅ **Remove deprecated `metrics_core::boundary_prefix(&str, &str)` once `metrics_query` switches to `Grant`:** Keeps the core crate free of swappable `(&str, &str)` auth functions once no caller needs it (alternatives: leave `boundary_prefix` public forever).

- **Grammar & AST v3 (`rattle/metrics_query/src/ast.rt`, `parse.rt`):**
  - Source selectors:
    - `metrics('<scope>', '<metric_name>')` — `<metric_name>` is **required** (non-empty `valid_text` up to `MAX_NAME_BYTES`).
    - `events('<scope>')` or `events('<scope>', '<event_kind>')` — `<event_kind>` remains optional since raw event streams across kinds are valid.
    - Remove `"name"` and `"kind"` from reserved `where` keys so `where name == '...'` and `where kind == '...'` filter ordinary labels cleanly.
  - Metric aggregation & operator typing:
    - Require an explicit aggregation stage on every `metrics(...)` pipeline (delete `aggregate.unwrap_or(AggregateOp::Sum)`).
    - Rename `AggregateOp::Quantile` to `AggregateOp::HistogramQuantile { milli: u32 }` (for merged `ExpHistogram` sketches; syntax `histogram_quantile(0.99)`), preventing confusion between merged histogram quantiles and scalar cross-series quantiles.
    - Rename `OrderBy::Name` to `OrderBy::Key` (syntax `topk(10, value)` or `topk(10, key)`) and **reject `topk` when `group_by.is_empty()`**.
    - Export a shared proven `SignalOperatorMatrix::check(signal: SignalKind, rate: RateOp, aggregate: &AggregateOp) -> Result<(), QueryError>` (`QueryError::TypeMismatch`) consumed by `metrics_live` and `metrics_store`:
      - `Counter` (Delta or Cumulative): requires `Rate` or `Increase` (`Raw` and `Delta` fail with `TypeMismatch`); forbids `HistogramQuantile`.
      - `Gauge`: requires `Raw` or `Delta` (`Rate` and `Increase` fail with `TypeMismatch`); forbids `HistogramQuantile`.
      - `ExpHistogram`: requires `Increase` (interval bucket merge); allows `HistogramQuantile`, `Count`, and `Sum` (observation sum), rejecting `Avg`/`Min`/`Max`/`CountDistinct` and `Raw`/`Rate`/`Delta`.
  - Predicate canonicality & contradiction rejection:
    - Reject contradictory predicates on the same key (`Equal(a)` + `Equal(b)` for `a != b`; `Equal(a)` + `NotEqual(a)`).
    - Reject duplicate values inside `in(...)` (`QueryError::NonCanonical`) and reject 1-element `in('a')` (`QueryError::NonCanonical`, requiring `== 'a'` so equivalent tracks never split relay fan-out).
    - Preserve overflow-safe missing-key semantics (`matches_labels` requires the key to be present, even for `!=`, so catch-all overflow series with dropped labels never silently match `!=` filters).
  - Anti-DoS window ceilings & relative `prefix(depth)`:
    - Enforce `MIN_EVERY_MS = 100`, `MIN_RATE_WINDOW_MS = 1_000`, and `staleness_ms >= every_ms` (keeping `MAX_WINDOW_MS = 7d`). When `stale` is omitted in pipeline text, default `staleness_ms` to `DEFAULT_STALENESS_MS.max(every_ms)` so queries like `every 1m` or `every 90s` succeed without requiring an explicit `stale` clause, while any explicit `stale < every` fails with `QueryError::Invalid`.
    - Define `GroupKey::Prefix { relative_depth: u8 }` strictly **relative to `scope.prefix`** (`relative_depth >= 1` and `scope_depth + relative_depth <= MAX_SCOPE_PARTS`), making above-grant prefix grouping unrepresentable.
- **Compile-time `AuthorizedPlan` & removal of unseeded FNV-1a (`ast.rt`, `canonical.rt`, `decode.rt`):**
  - Delete the duplicated local `ScopeSelector` in `metrics_query` and use `metrics_core::ScopeSelector` directly (unblocked by Issue #27 in `/quest/m0/core-auth-and-range-primitives.md`).
  - Split `Plan` (syntax/canonical AST) from `AuthorizedPlan` (constructible only via `Plan::authorize(self, grant: &Grant) -> Result<AuthorizedPlan, QueryError>`, `parse_authorized(input, grant: &Grant)`, `decode_plan(bytes, grant: &Grant)`, or `decode_track(track, grant: &Grant)`). Update `matches_scope(&self, scope: &Scope, overflow: bool) -> bool` on `AuthorizedPlan` to take typed `&Scope` instead of raw `(&str, &str)` strings. Note: canonical v3 MoQ track plans always address a concrete non-empty `ScopeSelector`; root-level all-scopes totals and root overflow remain accessible only to `Grant::Root` / `PrincipalRole::System` via `metrics_ring::delta_total(None, ..)`, `metrics_store::scan_raw_series(grant, None, ..)`, and `.self/` self-metrics.
  - Bump canonical binary version byte from `2` to `3`, keeping `scope.prefix` omitted from `<scope>/.metrics/q/<b64url>` suffixes (now proven unambiguous because `metrics_core::Scope` forbids `.metrics`).
  - Delete `canonical_hash` / `hash_plan` (unseeded 64-bit FNV-1a) from `metrics_query` and `rattle/metrics_query/snek.toml`. Downstream view tables (`metrics_live`, `metrics_serve`) key on `canonical_bytes()` with `SeededState` SipHash-1-3.
  - Remove the deprecated `pub fn boundary_prefix` export from `metrics_core` (keeping `at_boundary` private inside `metrics_core/src/scope.rt`) once `metrics_query` no longer calls it.
- **Proofs & verification:**
  - Prove `#![never_panics]`, `#![total]`, `specs/Allows.antt`, `Grant` containment on `AuthorizedPlan::matches_scope`, `SignalOperatorMatrix` totality, and `canonical_round_trip`.
  - Regenerate MIR hashes with `quest gate snek prove --write --affected metrics_core` and `metrics_query`, update `rattle/metrics_query/README.md`, `tests/metrics_query_vectors.txt`, `tests/metrics_query.rs`, and `tests/metrics_query.mjs` across Rust, WasmGC, and LLVM wasm32.

## Required

- [Add typed auth, range, and quality primitives to metrics_core](/quest/m0/core-auth-and-range-primitives.md) - supplies `Grant`, `.metrics`-forbidding `Scope`, and proven `ScopeSelector::prefix` (Issue #27)

## Related

- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - accepts only `AuthorizedPlan` and enforces `SignalOperatorMatrix`
- [Serve canonical live+historical queries over Service::Moq timed tracks](/quest/m3/moq-query-tracks.md) - routes v3 `<scope>/.metrics/q/<b64url>` tracks via `AuthorizedPlan`

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

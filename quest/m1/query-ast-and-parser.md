# [M] Canonical query AST, pipeline/SQL parser, and track-name canonicalizer (metrics_query)

## Goal

Ship `rattle/metrics_query`: a proven, zero-panic Rattle core defining the canonical structured query AST, a concise pipeline/SQL text parser, strict scope-bound authorization checks, and deterministic canonicalization into a MoQ track identifier so any two subscribers running the same logical query share one cached MoQ track across relays.

Non-goals: PromQL compatibility frontend (`/quest/m4/promql-compat-and-alerts.md`) or query execution (`/quest/m1/incremental-views.md` and `/quest/m2/object-store-cold-tier.md`).

## Plan

- **Canonical query AST (`rattle/metrics_query/src/ast.rt`):**
  - `ScopeSelector`: exact prefix (`cdn/p1/live/cam`), direct children (`cdn/p1/*`), recursive subtree (`cdn/p1/**`), or explicit overflow inspection (`overflow(prefix)` targeting only the reserved `overflow: true` series). Both `*` and `**` wildcard selectors **include** matching `overflow: true` series in aggregates so parent sums stay exact when Delta overflow triggers, while never colliding with pushed paths (`*`/`**` are rejected in `Scope`). Every selector is intersected with the caller's granted MoQ path prefix so a query can never escape its authorized scope.
  - `MetricFilter`: metric name + label predicates (`=`, `!=`, prefix, bounded regex/glob) + optional event kind filter.
  - `RateOp`: `raw`, `rate(window)`, `increase(window)`, `delta(window)` (reset-aware via `Option<start_ms>` and `EndOfSeries`).
  - `AggregateOp`: `sum`, `avg`, `min`, `max`, `count`, `count_distinct(label)`, `quantile(q)` (on `ExpHistogram`), `topk(k, order_by)`, grouped `by (label | prefix(depth))`.
  - `WindowSpec`: step interval (`every 1s`, `10s`, `1m`, `1h`) and staleness timeout (configurable per query, replacing hardcoded per-view decay timers). **Time range (`Time(start..end)`) is strictly excluded from the canonical query AST** and carried only by the MoQ subscription (or HTTP query parameter) so two viewers opening "last 24h" one second apart share the exact same canonical MoQ track.
- **Concise pipeline syntax (`rattle/metrics_query/src/parse.rt`):**
  - Support a clean, agent-friendly pipeline syntax (e.g. `metrics('cdn/p1/**') | where name == 'egress_bytes' | rate(10s) | sum by (region, protocol) | every 1s`) alongside a compact binary AST encoding for programmatic SDKs.
  - Enforce hard AST depth, predicate count, `topk` ceiling, and group-by key limits at parse time so hostile queries cannot explode planner or live-view memory.
- **Stateless self-describing track naming (`rattle/metrics_query/src/canonical.rt`):**
  - Normalize predicate ordering, group-by key ordering, and default options into a canonical compact binary encoding and base64url-encode it directly into the MoQ track name (`<scope>/.metrics/q/<canonical-b64url>`, capped at <= 1,024 bytes) — zero server-side query registration state, works identically across restarts and HA nodes, and deduplicates equivalent queries onto one relay-cached track.
- **Proofs & verification:**
  - Prove `#![never_panics]`, parser termination on arbitrary untrusted UTF-8/byte inputs, scope-containment invariant (a query parsed under grant `G` never matches a scope outside `G`), and idempotence (`canonicalize(canonicalize(q)) == canonicalize(q)`).
  - Verify all common relay/dashboard views (`totals`, `regions`, `protocols`, `country`, `top/<key>`, `broadcast/<rel>`, `group/<prefix>`, `sessions`, `outcomes`) express cleanly in the AST with no special-case media types.

## Required

- [Proven Rattle data model and binary columnar wire codec (metrics_wire)](/quest/m0/data-model-and-wire.md) - reuses `Scope` and `Labels` validation

## Related

- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - executes compiled query plans incrementally
- [PromQL read compatibility and typed alerting rules](/quest/m4/promql-compat-and-alerts.md) - builds its PromQL expression layer above `metrics_query` leaf selectors and range scans

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

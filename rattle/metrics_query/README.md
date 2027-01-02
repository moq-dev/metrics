# Canonical query plans and MoQ tracks

`metrics_query` parses bounded metric pipelines and structured event streams, authorizes a scope with a typed `metrics_core::Grant`, and produces a stateless v3 track name. Time ranges travel on the MoQ subscription so different ranges reuse the same live track.

```text
metrics('cdn/p1/**', 'egress_bytes') | rate(10s) | sum by (country) | topk(10, value)
events('cdn/p1', 'moq.session.failed') | where region == 'eu'
events('cdn/p1/*') | count by (region) | every 1s
```

## Pipelines

Start with `metrics('<scope>', '<metric_name>')` or `events('<scope>'[, '<event_kind>'])`. Metric names are required in the source selector. Event kinds remain optional. Label keys `name` and `kind` are ordinary labels in `where` predicates. Separate stages with `|`. Unicode whitespace may surround operators, parentheses, commas and keywords. Single quotes enclose literal text. Write `''` for a literal quote.

- Scopes select an exact path (`a/b`), direct children (`a/b/*`), a subtree including its root (`a/b/**`) or only overflow at a path (`overflow(a/b)`). Text that starts with `overflow(` and ends with `)` is always an overflow selector. Anything else is read as a path, such as `overflow(a`. Use the structured AST for a path that is literally `overflow(a)`. Grouping with `prefix(depth)` is relative to the queried scope and cannot move above it.
- Stages have one meaning wherever the pipeline puts them, so `raw`, `rate`, `increase` or `delta` has to come before the aggregate and `topk` after it. `where`, `every` and `stale` may go anywhere. A `where` always filters the input series or events, never what an aggregate gives.
- Each `where` adds a condition. Label keys must be valid text and cannot start with `__`. In the text syntax, whitespace, parentheses, commas, single quotes and the characters `!=^~` end a key. Use the structured AST for keys containing those characters.
- Use `==`, `!=`, `^=` for a prefix, `~=` for a glob or `in ('a', 'b')` for membership. Membership values are sorted and must be unique, with at least two values. A missing label never matches, including for `!=`.
- Metrics require an explicit aggregate. Choose `sum`, `avg`, `min`, `max`, `count`, `count_distinct(label)` or `histogram_quantile(0..1)`. Apply `raw`, `rate(duration)`, `increase(duration)` or `delta(duration)` before the aggregate. `topk(k, value)` or `topk(k, key)` requires grouping.
- Events stream raw records by default. Add `count` with optional grouping for per-step counts. Only event counts and metrics accept `every` and `stale`.
- Durations use an integer followed by `ms`, `s`, `m`, `h` or `d`. `every` is at least `100ms`. Rate, increase and delta windows are at least `1s`. The maximum window is seven days. A quantile has one to six digits after its decimal point, if it has one. Omitted `stale` defaults to `max(30s, every)`, and an explicit stale window cannot be shorter than `every`.

Predicates and group keys are sorted. Contradictory equalities and equality/inequality pairs are rejected. A valid pipeline can still be too long to publish as a track.

| Budget | Limit |
| --- | --- |
| Query UTF-8 bytes / fields including source | 16 KiB / 64 |
| Scope prefix | 4,096 bytes / 32 segments |
| Name or key / text literal | 256 / 512 bytes |
| Predicates / membership entries / group keys | 32 / 32 / 16 |
| Input labels per series or event | 64 |
| Ranking size / window | 1,000 / 7 days |
| Standalone canonical plan, including scope | 5,120 bytes |
| MoQ broadcast `.metrics/<scope>` | 4,096 bytes and 32 segments, leaving 4,087 bytes and 31 segments for the scope |
| MoQ track `q/<base64url>` | 1,024 bytes, including the two-byte prefix |

## AST and authorization

`parse` and `parse_bytes` return a `Plan` for syntax and canonicalization. `Plan::authorize(&Grant)`, `parse_authorized`, `decode_plan`, and `decode_track` construct an opaque `AuthorizedPlan`. It owns a copy of the grant and checks both the grant and the selector in `matches_scope(&Scope, overflow)`. Even root grants require a concrete selector on the track.

The Rattle APIs take native `metrics_core::Grant` values. Generated Rust and wasm32 callers use `Grant::parse` or explicit `Grant::root` to build an [opaque owner](https://github.com/kixel-ai/snek/issues/674) for `parse_authorized_binding`, `decode_plan_binding`, `decode_track_binding` and `canonical_round_trip_binding`. Reuse the returned plan with `authorized_matches_scope`, `authorized_encode`, `authorized_name` and `authorized_label_match`.

Parsing cannot determine a metric's signal kind. Live and store evaluators must call `SignalOperatorMatrix::check` when attaching a series. Counters require `rate` or `increase` and gauges require `raw` or `delta`. Neither accepts histogram quantiles. Exponential histograms require `increase` with `histogram_quantile`, `count` or `sum`.

## Canonical v3

Version 2 and earlier plans are rejected. Standalone bytes start with byte tag `3`, followed by a selector tag and a length-prefixed scope prefix. Metric plans use kind tag `0`, rate tags `0..3`, aggregate tags `0..6`, and event plans use kind tag `1` with rollup tag `0` or `1`. All lengths, counts, durations and integer arguments use canonical unsigned LEB128. Metric names are length-prefixed required text. Event kinds use a zero length for omission. Group prefixes store relative depth. Event-count rollups encode both `every` and `stale`, while raw event plans retain the default windows.

`Plan::moq_track()` returns a `QueryTrack` with separate `broadcast` and `track` strings. The unpadded base64url payload omits the length and bytes of the scope. `decode_track(broadcast, track, grant)` restores the scope from the broadcast, checks the grant and compares both fields with the canonical pair. An escaped slash stays inside its segment.

Unseeded FNV-1a plan hashes are removed. Downstream view tables should key canonical bytes with their seeded hash state.

## Proven and tested

<!-- proven -->
| Claim | Evidence |
| --- | --- |
| `matches_labels`, `glob`, `same_bytes`, `SignalOperatorMatrix::check`, `AuthorizedPlan::matches_scope` and getters perform no heap operations. | **Proven** on Rattle MIR by the `("", no_more)` default in [Allows.antt](specs/Allows.antt). |
| Query operations terminate, never panic and permit only fallible allocation. | **Proven** on Rattle MIR. Explicit exceptions cover owned plan construction and authorization, parsing, codecs, their wrappers and destructors. Six derived equality methods also inherit [allocator effects from vector comparison](https://github.com/kixel-ai/rattle/issues/148). |
| Successful authorization preserves the original plan and grant. The selector of every `AuthorizedPlan` lies under its granted prefix (if any), and so do those of `parse_authorized`, `decode_plan` and `decode_track` under the grant that they were given. A scope match lies under both the granted prefix and the selector prefix. | **Proven** by the type invariant of `AuthorizedPlan`, the postconditions of these functions and `AuthorizedPlan::matches_scope`, and shared `metrics_core` contracts. |
| Every `Plan` has at most 32 predicates and 16 group keys, and its windows are ordered and within their limits. `Plan::new` keeps the scope, the window and the number of predicates. Plans encode to at most 5,120 bytes. A successful MoQ pair has exactly `.metrics/<scope>` within the broadcast limits and a `q/` track of at most 1,024 bytes. | **Proven** by the type invariants of `Plan` in [ast.rt](src/ast.rt) and the postconditions in [canonical.rt](src/canonical.rt). |
| Successful `canonical_round_trip` returns bytes identical to its input. | **Proven** by the postcondition in [canonical.rt](src/canonical.rt). |
| Predicate semantics, normalization, authorization, exact bytes and track round trips agree across generated Rust and wasm32. | **Tested** in [Rust](../../tests/metrics_query.rs) and [Node](../../tests/metrics_query.mjs) using [shared vectors](../../tests/metrics_query_vectors.txt). |
| Without memory, every parser, decoder and encoder gives `QueryError::Allocation` and leaks nothing. Malformed input remains `QueryError::Invalid`, while refused allocations remain `QueryError::Allocation`. | **Tested** by refusing each allocation in turn in [Rust](../../tests/metrics_query.rs). |
| Mutated plans, tracks and queries fail or round-trip, with the same bytes or error in Rust and wasm32. | **Tested** by seeded mutations in [Rust](../../tests/metrics_query.rs), whose answers [Node](../../tests/metrics_query.mjs) repeats. |
<!-- /proven -->

Proofs cover Rattle MIR. Generated Rust, WebAssembly glue, host allocators and runtime behavior are tested separately. This crate uses no foreign I/O or storage. Run `just prove` on Linux and `just test` in the development shell.

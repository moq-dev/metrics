# Canonical query plans and MoQ tracks

`metrics_query` parses bounded metric pipelines and structured event streams, authorizes a scope and produces a stateless v2 track name. Time ranges travel on the MoQ subscription so different ranges can reuse the same live track.

```text
metrics('cdn/p1/**') | where name=='egress_bytes' | rate(10s) | sum by (country) | topk(10, value)
events('cdn/p1') | where kind == 'moq.session.failed'
events('cdn/p1/*') | where region in ('eu', 'us') | where host ~= 'edge-?' | count by (region) | every 250ms
```

## Pipelines

Start with `metrics('<scope>')` or `events('<scope>')`. Separate stages with `|`. Unicode whitespace can surround operators, parentheses, commas and keywords. Single quotes enclose literal text. Write `''` for a literal quote. Spaces, commas and pipes inside a literal are data. In the text syntax, label keys are single words. They cannot contain whitespace, parentheses, commas, quotes, pipes or operator characters (`!`, `=`, `^`, `~`). Use the structured AST for keys that contain those characters.

- Scopes select an exact path (`a/b`), direct children (`a/b/*`), a subtree including its root (`a/b/**`) or only overflow at a path (`overflow(a/b)`). Direct selectors include overflow at their root. Recursive selectors include overflow throughout the subtree. Grants are literal prefixes. [Shared scope validation](../metrics_core/README.md) handles escaped slashes and backslashes.
- Each `where` adds a condition. For metrics, `where name == 'x'` selects a metric. For events, `where kind == 'x'` selects an event kind. These selectors accept only equality and may appear once. Omitting the selector allows any name or kind. A quoted `'*'` is literal.
- Other keys match labels. Use `==`, `!=`, `^=` for a prefix, `~=` for a glob or `in ('a', 'b')` for membership. A glob matches the entire string. `?` consumes one Unicode scalar and `*` consumes zero or more. Regex is outside Tier 1.
- Metrics apply `raw` (default), `rate(duration)`, `increase(duration)` or `delta(duration)` before the aggregate. Choose `sum` (default), `avg`, `min`, `max`, `count`, `count_distinct(label)` or `quantile(0..1)` with up to six fractional digits. Follow the aggregate with an optional `by (label, prefix(depth), ...)`. A separate `topk(k, value)` or `topk(k, name)` ranks the resulting groups. Without `by`, the aggregate produces just one group. Move grouping from v1 `topk(10, value) by (country)` to `sum by (country) | topk(10, value)`.
- Events stream raw records by default. Add `count` with optional grouping for per-step counts. Metric rates, other aggregates, ranking and staleness are invalid for events.
- Metrics and event counts accept `every duration` (default `1s`). Metrics also accept `stale duration` (default `30s`). Durations are positive integers with units `ms`, `s`, `m`, `h` or `d`.

Stage order normalizes to the same plan. Only `where` may repeat. Predicates and group keys are sorted and duplicates rejected. Each membership list is sorted and deduplicated.

| Budget | Limit |
| --- | --- |
| Query UTF-8 bytes / fields including source | 16 KiB / 64 |
| Scope prefix or grant | 4,096 bytes / 32 segments |
| Name or key / text literal | 256 / 512 bytes |
| Predicates / entries per membership list before deduplication / group keys | 32 / 32 / 16 |
| Input labels per series or event | 64, matching the wire limit |
| Ranking size / window | 1,000 / 7 days |
| Standalone canonical bytes / entire track name | 1,024 bytes each |

The last two byte limits apply when encoding or decoding their respective forms. A valid pipeline may be too long to publish as a track.

## AST and bindings

`Plan::kind()` exposes `QueryKind::Metrics` with independent `aggregate` and optional `topk`, or `QueryKind::Events` with an optional `EventRollup::Count`. In Rattle, call `Plan::matches_labels` with a borrowed slice of key/value pairs from one series or event. All predicates must match. A missing or repeated queried key fails the match, including for `!=`. Check the signal, metric name or event kind and scope separately. The glob evaluator uses one fixed row of 513 booleans and visits at most one cell per pattern and input character pair.

Generated Rust and WebAssembly callers obtain an authorized opaque plan from `parse`, `parse_bytes`, `decode_plan` or `decode_track`. Borrow the same plan for `matches_plan(&plan, grant, scope, overflow)`, `encode_plan(&plan)`, `hash_plan(&plan)` and `name_plan(&plan)`. Dispose of the WebAssembly handle after its last use.

## Canonical v2

Version 1 plans and tracks are rejected. Reparse the query to migrate. Standalone bytes start with version byte `2`, selector tag (exact, direct, recursive, overflow in order from zero) and a length-prefixed scope prefix. All lengths, counts, durations and integer arguments use canonical unsigned LEB128 from `metrics_core`. Strings contain UTF-8 bytes. A zero length denotes an omitted optional name or kind.

- Signal tag `0` carries the optional metric name, rate, aggregate, group list, optional ranking, step and staleness. Rate and aggregate tags follow the order listed above, from zero. Quantiles store millionths. Group keys use `0` plus a label or `1` plus a depth. A present ranking uses `1`, size and order (`0` value, `1` name). Absence uses `0`.
- Signal tag `1` carries the optional event kind, then `0` for raw records or `1` for counts with a group list and step.
- Both end with a counted predicate list. Each entry contains the key, a tag from zero in the operator order above, then a string or a counted list of strings for membership.

The 64-bit FNV-1a hash covers the standalone bytes including scope. A track uses `<scope>/.metrics/q/<base64url>`. The unpadded suffix encodes the same bytes with the scope length and text omitted. Decoding restores the prefix from the path and checks it against the grant. Both decoders re-encode to reject noncanonical input.

## Proven and tested

<!-- proven -->
| Claim | Evidence |
| --- | --- |
| The parser, AST, matcher, codecs and hash terminate without panics or undefined behavior and use only fallible allocation. A successful label match has at most 64 input labels. | **Proven** on Rattle MIR under [Allows.antt](specs/Allows.antt) and the [AST contracts](src/ast.rt). |
| Successful scope matches imply selector containment. Authorization implies grant containment of the plan prefix. A successful `matches_plan` implies grant containment of the requested scope. | **Proven** by the [scope contracts](src/ast.rt), [binding contract](src/canonical.rt) and [shared prefix proof](../metrics_core/proofs/Lib.antt). |
| Whenever `canonical_round_trip` succeeds, the returned bytes equal its input. | **Proven** by the [postcondition](src/canonical.rt) and [byte equality proof](proofs/Lib.antt). |
| Predicate semantics, normalization, authorization behavior, exact bytes, hashes and track round trips agree across generated Rust, WasmGC and LLVM wasm32. | **Tested** in [Rust](../../tests/metrics_query.rs) and [Node](../../tests/metrics_query.mjs) using [shared vectors](../../tests/metrics_query_vectors.txt). Rust also compares globs with an independent recursive matcher. |
<!-- /proven -->

Proofs end at MIR. Translation, bindings, host allocators and runtimes are tested. This crate uses no foreign axioms, network I/O or storage. Run `just prove` on Linux and `just test` in the development shell.

# Canonical metrics query core

`metrics_query` is the bounded Rattle core for structured metrics queries. It provides the query AST, a deterministic pipeline parser, scope authorization, and a canonical binary representation embedded directly in stateless MoQ track names.

Query time ranges are intentionally absent from the AST: a MoQ subscription carries its range separately so relative time windows share a single cached live track.

## Pipeline syntax and limits

Pipelines start with `metrics('<scope>')` and accept pipe-separated stages (in any order, at most once per stage class except `where`):

- **Scope selector:** exact (`a/b`), direct children (`a/b/*`), recursive subtree (`a/b/**`), or overflow (`overflow(a/b)`). Wildcard selectors match overflow series in aggregate queries; granted prefixes reject wildcards.
- **Filters:** `where <key> <op> '<value>'` with `==`, `!=`, `^=` (prefix), `~=` (glob using `*` and `?` over bounded, control-free text), or `~` (regex). `where name == '<metric>'` sets the metric name (defaults to `'*'`, at most once; `name` accepts only `==`). Single quotes inside string literals escape as `''`. Regex validation permits literals, groups (up to depth `16`), alternation, anchors, non-empty character classes, backslash escapes, and non-stacked `*`, `+`, or `?` quantifiers; `{`/`}` repetition braces are rejected.
- **Event kind:** `event '<kind>'`.
- **Rate operation:** `raw` (default), `rate(<dur>)`, `increase(<dur>)`, or `delta(<dur>)` with `s`/`m`/`h` units.
- **Aggregate and grouping:** `sum` (default), `avg`, `min`, `max`, `count`, `count_distinct(<label>)`, `quantile(<0..1>)`, or `topk(<k>, value|name)`, optionally followed by `by (<label | prefix(<depth>)>, ...)`.
- **Window:** `every <dur>` (default `1s`) and `stale <dur>` (default `30s`).

Predicates and group keys are canonically sorted on insertion, and duplicate predicates or group keys are rejected (`QueryError::NonCanonical`). Canonical encoding produces version `1` compact bytes (retaining the label argument of `count_distinct`), hashed with 64-bit FNV-1a, and formatted into self-describing track names `<scope>/.metrics/q/<base64url>`.

Hard ceilings enforced across parsing, encoding, and decoding (syntax and AST limits apply at parse and decode; canonical-byte and track-name limits apply when encoding/naming and decoding):

| Budget | Limit |
| --- | --- |
| Query text / pipeline stages | `16 KiB` / `64` |
| Scope selector (in query / canonical encoding) | `512` bytes / `32` segments |
| Grant or matched scope (`authorize` / `matches_plan`) | `4,096` bytes / `32` segments |
| Name / text literal length | `256` / `512` bytes |
| Predicates / group keys | `32` / `16` |
| Regex group nesting depth | `16` |
| `topk` `k` / max window duration | `1,000` / `7d` |
| Canonical bytes and track name | `1,024` bytes |

## Public API

Rust and WebAssembly bindings pass `Plan` as an opaque handle so nested fields do not need re-encoding shims:

- **Construct & authorize:** `parse`, `parse_bytes`, `decode_plan`, and `decode_track` validate, canonicalize, and authorize the plan against the caller's granted prefix before returning a `Plan` handle. `decode_plan` and `decode_track` reject non-canonical encodings.
- **Inspect (borrowing):** `matches_plan(&plan, grant, scope, overflow)` checks whether `scope` is authorized under `grant` and matched by `plan` without consuming the handle.
- **Encode (consuming):** `encode_plan`, `hash_plan`, and `name_plan` consume `Plan` once to produce canonical bytes, the 64-bit FNV-1a hash, or the MoQ track name.
- **Verify:** `canonical_round_trip(bytes, grant)` decodes, authorizes, and re-encodes canonical bytes.

## Proven vs. tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The parser, AST validation, canonical encoder, FNV-1a hash, base64url track-name encoder, and bounded decoder have no undefined behavior, never panic, and terminate (`#![total]`) for arbitrary byte slices and strings. | **Proven** by Rattle for the MIR of [src](src), with [fallible allocation](specs/Allows.antt) as the only allowance. |
| A successful `ScopeSelector::matches` or `Plan::matches_scope` implies that the requested scope is within the selector prefix. `Plan::authorize` implies that the plan prefix is within the grant prefix, and `matches_plan` checks the requested scope against the grant before returning. | **Proven** by Rattle postconditions for the MIR of [src](src). Wildcard, overflow, authorization-error, and escaped-scope behavior is also **tested** at the generated boundary in [Rust](../../tests/metrics_query.rs) and [Node.js](../../tests/metrics_query.mjs). |
| Predicate and group-key ordering is normalized, duplicate entries are refused, limits are enforced, and equivalent pipelines produce identical bytes, hashes, and track names. | **Tested** in [Rust](../../tests/metrics_query.rs) and [Node.js](../../tests/metrics_query.mjs). The MIR also **proves** that a successful `canonical_round_trip` returns the exact input bytes after bounded decode and re-encode. |
| Rust, WasmGC, and LLVM wasm32 parse the same dashboard and relay view queries and return identical canonical bytes and authorization errors. | **Tested** in [Rust](../../tests/metrics_query.rs) and [Node.js](../../tests/metrics_query.mjs) against [metrics_query_vectors.txt](../../tests/metrics_query_vectors.txt). |
| Translation, JavaScript runtimes, WebAssembly engines, and allocator behavior at the foreign boundary are correct. | **Tested**, not proven, by the generated Rust and both WebAssembly packages. |
<!-- /proven -->

The proof ends at MIR. This crate has no network, storage, TLS, or other foreign-function assumptions.

## Checks

Run `just prove` on Linux to check the committed MIR hashes and `just test` to exercise generated Rust, WasmGC, and LLVM wasm32.

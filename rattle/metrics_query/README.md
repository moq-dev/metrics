# Canonical metrics query core

`metrics_query` is the bounded Rattle core for structured metrics queries. It
contains the query AST, a small pipeline parser, scope authorization, and a
deterministic binary representation used directly in MoQ track names. Query
time ranges are intentionally absent from the AST. A subscription carries its
range separately so a relative range does not change a shared live track.

The parser accepts `metrics('scope')` followed by `where`, `event`, rate or
delta operations, aggregates, `by (...)` grouping, and `every` or `stale`
durations. Scope selectors support exact paths, direct children with `/*`,
recursive subtrees with `/**`, and `overflow(path)`. Wildcard selectors include
overflow series in aggregate matches. Pushed scope prefixes reject wildcards.
The caller's granted prefix is checked before a plan is returned.

Regex predicates use a bounded syntax with literals, groups, alternation,
anchors, character classes, escaped characters, and single `*`, `+`, or `?`
quantifiers. Repetition braces are rejected. Glob predicates use `*` and `?`
over the bounded, control-free text value.

All peer-controlled text, predicates, group keys, top-k values, durations, AST
depth, and encoded track bytes have hard ceilings. Predicates and group keys are
sorted as they enter the plan, while duplicate keys are rejected. Canonical
bytes use a versioned compact encoding, and the track name is
`<scope>/.metrics/q/<base64url>` with a 1,024-byte total limit. `count_distinct`
retains its label argument in that encoding.

The public Rust and WebAssembly APIs pass `Plan` as an opaque generated handle.
The handle is consumed exactly once by `encode_plan`, `hash_plan`, or
`name_plan`, so callers do not need a byte re-encoding shim for the nested AST.

Canonical bytes and self-describing track names can be decoded with the same
bounded core, and decoding reauthorizes the plan and rejects non-canonical
bytes.

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The parser, AST validation, canonical encoder, FNV hash, base64url track-name encoder, and bounded decoder have no undefined behavior, never panic, and terminate for arbitrary byte slices and strings. | **Proven** by Rattle for the MIR of [the `.rt` sources](src), with fallible allocations as the only allowance in [the allocation policy](specs/Allows.antt). |
| A successful `ScopeSelector::matches` or `Plan::matches_scope` result implies that the requested scope is within the selector prefix. `Plan::authorize` implies that the plan prefix is within the grant prefix, and `matches_plan` checks the requested scope against the grant before returning. | **Proven** by Rattle postconditions for the MIR of [the `.rt` sources](src). Wildcard, overflow, authorization-error, and escaped-scope behavior is also **tested** at the generated boundary in [Rust](../../tests/metrics_query.rs) and [Node.js](../../tests/metrics_query.mjs). |
| Predicate and group-key ordering is normalized, duplicate entries are refused, limits are enforced, and equivalent pipelines have identical bytes, hashes, and track names. | **Tested** in [Rust](../../tests/metrics_query.rs) and [Node.js](../../tests/metrics_query.mjs). The MIR also proves that a successful `canonical_round_trip` returns the exact input bytes after bounded decode and re-encode. |
| Rust, WasmGC, and LLVM wasm32 parse the same dashboard and relay view queries and return the same canonical bytes and authorization errors. | **Tested** in [Rust](../../tests/metrics_query.rs) and [Node.js](../../tests/metrics_query.mjs) against generated outputs. |
| Translation, JavaScript runtimes, WebAssembly engines, and allocator behavior at the foreign boundary are correct. | **Tested**, not proven, by the generated Rust and both WebAssembly packages. |
<!-- /proven -->

The proof ends at MIR. This crate has no network, storage, TLS, or other
foreign-function assumptions. Run `just prove` to check the committed MIR
hashes and `just test` to exercise generated Rust, WasmGC, and LLVM wasm32.

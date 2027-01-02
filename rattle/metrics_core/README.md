# Shared metrics primitives

`metrics_core` is a leaf crate. It owns the values and checks that can be shared without pulling in a frame codec, query engine, or histogram.

- `Scope::parse` accepts a nonempty path of up to 4,096 UTF-8 bytes and 32 segments, matching the existing wire and query limits. Only `\/` and `\\` are escapes. Empty segments, `.`, `..`, `*`, `**`, `.overflow`, `.metrics` (reserved for control tracks), and Unicode control characters are invalid. Validation borrows slices of the input. Only the owned result needs a string allocation. `Scope::from_string` validates an existing allocation and takes ownership, and `valid_scope` only checks borrowed text. Scopes are ordered by their bytes.
- `Grant::parse` creates only a validated prefix grant. Use `grant.allows(&scope)` or `grant.allows_selector(&selector)`. The entire selector prefix must lie at or below the grant, even for direct and overflow selectors. Only explicit `Grant::root()` covers every scope and root overflow. All comparisons keep the slash in `a\/b` inside the segment.
- For writes, check **both** the grant and `PrincipalRole::allows_write` after validating the metric name or event kind. Only System can write to `.self` or its descendants. Relay and System may use `moq` and `moq.*`. Paths like `acme/.hidden/cam` and `acme/.self` are ordinary tenant paths.
- For reads, construct a `ReadGrant` from `(Grant, PrincipalRole)`. It rejects `Tenant` root grants and non-`System` grants rooted at `.self` or its descendants, and `PrincipalRole::allows_read` / `ReadGrant::allows` / `ReadGrant::allows_selector` / `ReadGrant::allows_system` exclude `.self` and its descendants for both `Tenant` and `Relay`. Only `System` may read `.self`. `ReadGrant::allows_prom_scope` also refuses explicit exact Prometheus `moq_scope` matchers on `.self` for `Relay` while preserving tenant semantics.
- `Scope::depth()` returns the cached segment count. `ScopeSelector::depth()` returns the depth of its prefix. `ScopeSelector::matches_scope` checks the prefix boundary and uses both cached depths, while `matches` validates raw input and reuses the cached prefix depth. Both use a separate overflow flag.
- `valid_text` checks nonempty text against a caller-supplied byte limit and rejects Unicode controls. `valid_peer_label_key` also rejects the internal `__` prefix.
- `Finite` keeps the binary64 bits, including both signs of zero and subnormals. Both constructors reject NaNs and infinities. `NonNegativeFinite` also rejects negative values and maps both zeros to the bits of +0.
- `TimeRange::closed(start_ms, end_ms)` requires `start_ms < end_ms` and excludes the end. Adjacent ranges do not overlap. `TimeRange::live(start_ms)` includes every timestamp from the start through `u64::MAX`. Its `end_ms()` returns `None`.
- `DataQuality::EXACT` is zero. `union` accumulates `OVERFLOW_FOLDED` (1), `OVERFLOW_EXCLUDED` (2), `CARDINALITY_SHED` (4), `LATE_OR_LAGGED` (8) and `TYPE_MISMATCH_SKIPPED` (16). `from_bits` rejects unknown flags. Bindings expose the constants as functions such as `DataQuality::exact()` and `DataQuality::overflow_folded()`, plus `is_exact` to test for zero and `contains` to check that every requested bit is present. The empty mask matches every value.
- `put_varint` and `get_varint` write and read canonical unsigned LEB128. A malformed, overflowing or truncated read leaves the cursor unchanged. `encode_varint` and `decode_varint` expose the same operations to bindings, returning the consumed length on decode. `zigzag` and `unzigzag` map signed integers, including both endpoints, onto unsigned ones.
- `HashSeed` rejects an all-zero key. `SeededState` provides domain-separated SipHash-1-3 over length-prefixed text and byte parts, plus stable pair, prefix, emitter, symbol, byte-key and epoch helpers.

| Selector | Ordinary scope | Overflow scope |
| --- | --- | --- |
| Exact | Same path | Never |
| Direct | One child segment | Same path |
| Recursive | Same path or descendant | Same path or descendant |
| Overflow | Never | Same path |

Native Rattle exposes `Grant::Prefix(Scope)` and `Grant::Root`. Rust and JavaScript use an [opaque owner](src/bindings.rt) with the same methods because [mir2rs cannot borrow this enum](https://github.com/kixel-ai/snek/issues/674).

## Proven and tested

<!-- proven -->
| Claim | Evidence |
| --- | --- |
| Numeric, range and quality operations, varint decoding, text and scope validation, root grant construction, and read-only authorization and selector checks perform no heap operations. | **Proven** by the `no_more` default in [Allows.antt](specs/Allows.antt). Owned scope, selector and prefix grant construction, their destructors, and varint writes retain `fallible_allocations`. This includes the opaque grant wrapper. |
| MIR terminates, never panics, has no undefined behavior, and permits only fallible allocation. | **Proven** by Rattle with [Allows.antt](specs/Allows.antt). |
| A successful prefix check or selector match implies byte-prefix containment ending at equality or a slash. | **Proven** by the [postconditions](src/scope.rt) and [boundary proof](proofs/Lib.antt). |
| Prefix grants only authorize scopes and selector prefixes within their boundary. Parsing preserves prefix bytes and cannot grant root. Only root authorizes root overflow. | **Proven** by the [grant contracts](src/scope.rt). |
| `Scope::as_str` and `ScopeSelector::prefix` preserve the stored bytes. Role, `ReadGrant`, and peer key checks implement the reserved namespaces and exclude `.self` reads for `Tenant` and `Relay`. | **Proven** by the [accessor and authorization contracts](src/scope.rt) against [byte predicates](specs/Lib.antt). |
| An accepted scope retains its bytes and the segment count from the validator. Reconstructing that scope from the same owned text succeeds. `valid_scope` accepts exactly the same texts. | **Proven** against the [byte scan](specs/Scopes.antt) by [constructor contracts](src/scope.rt) and [loop invariants](proofs/Invariants.antt). |
| `Finite::from_bits` accepts exactly the patterns without an all-ones exponent and preserves the bits. | **Proven** by the [constructor contract](src/number.rt). |
| `NonNegativeFinite::from_bits` accepts words below the +infinity encoding plus negative zero, canonicalizing the latter to 0. `NonNegativeFinite::new` accepts every finite float without a minus sign and keeps its absolute value. | **Proven** by the [constructors and invariant](src/number.rt). |
| Bounded ranges have strictly ordered endpoints. Membership and overlap use exclusive ends. Quality union is bitwise OR, exactness tests for zero, and containment tests all mask bits. | **Proven** by [range](src/time.rt) and [quality](src/quality.rt) contracts. |
| `put_varint` and `get_varint` are exact canonical unsigned LEB128 counterparts. A `put_varint` without memory and a failed `get_varint` change nothing. Also, `zigzag` and `unzigzag` are signed round trips including both endpoints. | **Proven** by the [varint contracts](src/varint.rt) and [round-trip lemmas](proofs/Lib.antt). |
| `HashSeed` rejects only the all-zero key, and `SeededState` applies the shared SipHash-1-3 state after its domain word and length-prefixes every byte part. `epoch` joins the hashes of two domains and is never zero. | **Proven** by [hash](src/hash.rt) and its `no_more` allowances in [Allows.antt](specs/Allows.antt). |
| Escape and control handling, grant direction, role combinations, selector semantics, float conversions, interval endpoints, and quality flags. | **Tested** using [Rust](../../tests/core.rs) and [wasm32](../../tests/core.mjs). |
| Without memory, valid allocating constructors return `Err(CoreError::Allocation)`, malformed inputs return `Err(CoreError::Invalid)`, and `encode_varint` gives `None` without leaking. Hostile scopes and varints read as independent oracles say, and every keyed hash is the one of an independent SipHash-1-3, in Rust and wasm32. | **Tested** by refusing each allocation in turn and by seeded mutations in [Rust](../../tests/core.rs), whose answers [wasm32](../../tests/core.mjs) repeats. |
<!-- /proven -->

The proofs cover Rattle MIR. Generated Rust, WebAssembly, JavaScript glue and host allocators are tested separately. This crate uses no foreign axioms, network or storage. Run `just prove` on Linux and `just test` in the development shell.

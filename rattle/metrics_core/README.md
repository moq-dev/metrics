# Shared metrics primitives

`metrics_core` is a leaf crate. It owns the values and checks that can be shared without pulling in a frame codec, query engine, or histogram.

- `Scope::parse` accepts a nonempty path of up to 4,096 UTF-8 bytes and 32 segments, matching the existing wire and query limits. Only `\/` and `\\` are escapes. Empty segments, `.`, `..`, `*`, `**`, `.overflow`, and Unicode control characters are invalid. Validation borrows slices of the input. Only the owned result needs a string allocation. `Scope::from_string` validates an existing allocation and takes ownership.
- `boundary_prefix` validates both paths before comparing their encoded bytes. This keeps the slash in `a\/b` inside the segment. `ScopeSelector::matches` checks the same boundary and uses the unescaped depth and the separate overflow flag.
- `valid_text` checks nonempty text against a caller-supplied byte limit and rejects Unicode controls.
- `Finite` keeps the binary64 bits, including both signs of zero and subnormals. Both constructors reject NaNs and infinities.
- `put_varint` and `get_varint` write and read canonical unsigned LEB128. A malformed, overflowing or truncated read leaves the cursor unchanged. `encode_varint` and `decode_varint` expose the same operations to bindings, returning the consumed length on decode. `zigzag` and `unzigzag` map signed integers, including both endpoints, onto unsigned ones.

| Selector | Ordinary scope | Overflow scope |
| --- | --- | --- |
| Exact | Same path | Never |
| Direct | One child segment | Same path |
| Recursive | Same path or descendant | Same path or descendant |
| Overflow | Never | Same path |

## Proven and tested

<!-- proven -->
| Claim | Evidence |
| --- | --- |
| MIR terminates, never panics, has no undefined behavior, and permits only fallible allocation. | **Proven** by Rattle with [Allows.antt](specs/Allows.antt). |
| A successful prefix check or selector match implies byte-prefix containment ending at equality or a slash. | **Proven** by the [postconditions](src/scope.rt) and [boundary proof](proofs/Lib.antt). |
| A scope accepted by the shared validator retains its bytes. Reconstructing that scope from the same owned text succeeds. | **Proven** against the [byte scan](specs/Lib.antt) by [constructor contracts](src/scope.rt) and [loop invariants](proofs/Invariants.antt). |
| `Finite::from_bits` accepts exactly the patterns without an all-ones exponent and preserves the bits. | **Proven** by the [constructor contract](src/number.rt). |
| Escape and control handling, selector semantics, float conversions, varint canonicality and signed round trips. | **Tested** using [Rust](../../tests/core.rs), [WasmGC and LLVM wasm32](../../tests/core.mjs). |
<!-- /proven -->

The proofs cover Rattle MIR. Generated Rust, WebAssembly, JavaScript glue and host allocators are tested separately. This crate uses no foreign axioms, network or storage. Run `just prove` on Linux and `just test` in the development shell.

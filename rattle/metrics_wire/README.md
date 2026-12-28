# Metrics wire core

`metrics_wire` is the Rattle core for bounded metrics samples and structured
events. It owns the canonical scope and label values, finite numeric values,
temporality, explicit end-of-series markers, exponential-histogram bucket runs,
and a versioned batch codec. Every decoded string, label set, field list,
histogram run list, sample list, and event list has a hard limit.

The wire frame starts with `MW01`, followed by a version byte, a 128-bit run
identifier, a batch identifier, sample and event counts, and the records. The
codec rejects truncated frames, unknown versions, invalid UTF-8, invalid scopes,
non-finite values, zero-width delta windows, inconsistent histogram counts, and
frames that exceed the byte or cardinality budgets. `EndOfSeries` is a distinct
sample value, so staleness never enters a numeric gauge or histogram as `NaN`.

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The core is memory-safe, never panics, terminates, and keeps all decoder loops and allocations within their checked bounds. | **Proven** by Rattle for the MIR generated from [the `.rt` sources](src) with [the allocation allowance](specs/Allows.antt) and [the codec proof](proofs/Codec.antt). |
| Scope, label, finite-value, temporality, event, and histogram validation reject the invalid states described above. | **Proven** for the MIR's control flow and bounds. The exact foreign floating-point behavior remains an assumption of the Rattle numeric model. |
| The Rust translation and both browser translations agree with Rattle's recorded cases and survive the deterministic adversarial corpus. | **Tested** in [Rust](../../tests/metrics_wire.rs) and [Node.js](../../tests/metrics_wire.mjs) using `mir2rs`, WasmGC, and `mir2llvm` wasm32 output. |
<!-- /proven -->

The proof boundary ends at the MIR. `mir2rs`, `mir2llvm`, WebAssembly engines,
and allocation behavior of generated bindings are tested, not proven by Rattle.
The crate has no network, storage, TLS, or other foreign-function assumptions.

`just prove` checks the committed MIR hashes on a proving Linux host. `just test`
fetches the same MIR, compiles the Rust output, and runs the Rust, WasmGC, and
wasm32 corpus tests.

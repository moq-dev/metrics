# Metrics wire core

`metrics_wire` is the Rattle core for bounded metrics samples and structured
events. It owns the canonical scope and label values, finite numeric values,
temporality, explicit end-of-series markers, exponential-histogram bucket runs,
and a versioned batch codec. Every decoded string, label set, field list,
histogram run list, sample list, and event list has a hard limit.

The wire frame starts with `MW01`, followed by version 2, a 128-bit run
identifier, a batch identifier, sample and event counts, a per-batch string
dictionary, timestamp and metadata columns, value columns, and event records.
Integers use LEB128, signed values use zig-zag encoding, counters use reset-safe
deltas, timestamps use delta-of-delta encoding, float columns use Gorilla-style
XOR windows, and histogram offsets use deltas. Event field keys use the
dictionary while field values stay inline. The codec rejects truncated frames,
unknown versions, invalid UTF-8, invalid scopes, non-finite values, zero-width
delta windows, inconsistent histogram counts, non-canonical labels or bucket
runs, and frames that exceed the byte or cardinality budgets. `EndOfSeries` is a
distinct sample value, so staleness never enters a numeric gauge or histogram as
`NaN`.

Event identity is deliberately outside the untrusted frame. The batch run ID
provides the emitter restart boundary. A collector or relay adds its
authenticated principal after decoding instead of accepting a peer-asserted
principal.

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The core's MIR is memory-safe and its bounded allocations, indexing, and arithmetic have no undefined behavior. | **Proven** by Rattle for the MIR generated from [the `.rt` sources](src) with [the allocation allowance](specs/Allows.antt). The proof includes the codec's checked failure paths. |
| Scope, label, finite-value, temporality, event, and histogram validation reject the invalid states described above. | **Proven** for the MIR's control flow and bounds. The exact foreign floating-point behavior remains an assumption of the Rattle numeric model. |
| Codec termination, lossless round trips, and rejection of truncated or adversarial frames. | **Tested** in the interpreter and generated Rust and browser adapters. The public codec functions remain `#[partial]`, so Rattle does not claim a termination theorem for them. |
| The Rust translation and both browser translations agree with the recorded cases and deterministic adversarial corpus. | **Tested** in [Rust](../../tests/metrics_wire.rs) and [Node.js](../../tests/metrics_wire.mjs) using `mir2rs`, WasmGC, and `mir2llvm` wasm32 output. |
<!-- /proven -->

The proof boundary ends at the MIR. `mir2rs`, `mir2llvm`, WebAssembly engines,
and allocation behavior of generated bindings are tested, not proven by Rattle.
The crate has no network, storage, TLS, or other foreign-function assumptions.

`just prove` checks the committed MIR hashes on a proving Linux host. `just test`
fetches the same MIR, compiles the Rust output, and runs the Rust, WasmGC, and
wasm32 corpus tests. The structured `encode_batch` and `decode_batch` functions
are the native Rattle API. Generated bindings expose byte-oriented batch
builders and scalar accessors because their FFI cannot marshal a nested `Batch`
with vectors directly.

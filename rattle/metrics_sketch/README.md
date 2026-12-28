# Proven exponential histogram and sketch

`metrics_sketch` is the bounded Rattle core for base-2 exponential histograms. It accepts finite observations with an optional weight, folds sign buckets when a range exceeds the configured capacity, merges cumulative snapshots, computes interval deltas, and estimates quantiles.

The bucket index follows the OpenTelemetry and Prometheus Native Histogram rule

`ceil(log2(value) * 2^scale) - 1`

for non-negative scales. Negative scales use the corresponding coarser logarithmic step. Scales are clamped to `[-4, 20]`. Each sign has a preallocated 160-slot vector. An observation that cannot fit even at the minimum scale is rejected with `false`, leaving the histogram unchanged.

Allocation failure returns `false` or `None` through the fallible vector paths. The fixed sign capacity is a hard bound on every peer-controlled histogram.

<!-- proven -->
| Claim | How we know |
| --- | --- |
| `metrics_sketch` has no undefined behavior in its MIR, and its storage operations use the declared fallible-allocation policy. | **Proven** by Rattle for the MIR of [the program](src/main.rt) with the pinned standard library and `specs/Allows.antt`. |
| Finite-value admission, bounded sign ranges, downsampling count conservation, scale alignment, merge, delta subtraction, and quantile lookup behave as specified by the generated Rust API. | **Tested** across lag edges, resets and underflow, merge stress, and reference bucket indexes in [Rust](../../tests/sketch.rs). |
| The same operations and finite-value rejection work through both generated WebAssembly bindings. | **Tested** in [Node.js](../../tests/sketch.mjs) against the WasmGC and LLVM wasm32 packages. |
| Quantile relative error stays below the contract used by this crate for log-normal, bimodal, and heavy-tail inputs. | **Tested** on deterministic synthetic distributions in [Rust](../../tests/sketch.rs), including the `50ms` to `5s` lag range. |
<!-- /proven -->

The proof ends at MIR. It covers neither translation nor the Rust, WebAssembly, and JavaScript runtimes that execute generated code. The differential and distribution checks exercise those foreign boundaries separately.

Run `just prove` to reprove the crate and compare its MIR hashes. Run `just test` to fetch the matching MIR and test the generated Rust and both WebAssembly packages.

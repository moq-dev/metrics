# Proven exponential histogram and sketch

`metrics_sketch` is the bounded Rattle core for base-2 exponential histograms. It accepts finite observations with an optional weight, folds sign buckets when a range exceeds the configured capacity, merges cumulative snapshots, computes interval deltas, and estimates quantiles.

The bucket index follows the OpenTelemetry and Prometheus Native Histogram rule

`ceil(log2(value) * 2^scale) - 1`

for non-negative scales. Negative scales use the corresponding coarser logarithmic step. Scales are clamped to `[-4, 20]`. An observation that cannot fit even at the minimum scale is rejected with `false`, leaving the histogram unchanged.

Each sign has a preallocated 160-slot vector. Allocation failure returns `false` or `None`. Imported ranges use an exclusive end, so a one-slot range can start at `i32::MAX - 1` but cannot start at `i32::MAX`. `from_parts` rejects overflowing counts even when the declared total is `u64::MAX`.

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The MIR terminates (`#![total]`), never panics, has no undefined behavior and uses only fallible allocation. | **Proven** by Rattle for [the program](src/main.rt) with the pinned standard library and [allocation policy](specs/Allows.antt). |
| Each sign has 160 slots, a zero tail, `len ≤ max_buckets` with `1 ≤ max_buckets ≤ 160`, and an exclusive end that fits in `i32`. Scale stays in `[-4, 20]`. | **Proven** by the [histogram invariant](specs/Lib.antt) and [zero-tail lemma](proofs/Lib.antt). |
| The mathematical sum of both active ranges and the zero bucket equals the stored count. Observation, merge and delta update the total exactly on success. Folding and downscaling preserve it. | **Proven** using natural-number prefix sums and [loop invariants](proofs/Invariants.antt). The proof works for either outcome of each floating-point threshold comparison. |
| Every integer rank below the count selects a position. Increasing ranks give nondecreasing keys ordered by sign (negative, zero, positive), signed bucket index (negated for negative values), then rank within the bucket. | **Proven** by [lookup](src/exp.rt)'s `Located` contract and the [monotone theorem](proofs/Lib.antt). All zero ranks share one position. |
| Finite-value checks, bucket placement, scale and threshold alignment, and the IEEE-754 path from a quantile to a rank and from a position to an interpolated, clamped value behave as expected. | **Tested** in [Rust](../../tests/sketch.rs) and [Node.js](../../tests/sketch.mjs) with WasmGC and LLVM wasm32. Floating-point monotonicity and accuracy are outside the proof. |
| Quantile relative error stays below the tested bound for log-normal, bimodal and heavy-tail inputs. | **Tested** on deterministic synthetic distributions in [Rust](../../tests/sketch.rs), including the `50ms` to `5s` lag range. |
<!-- /proven -->

The proof ends at MIR. Translation by `mir2rs`, `mir2wasmgc` and `mir2llvm`, foreign assumptions, allocators and execution in Rust, WebAssembly and JavaScript are outside it. The cross-target tests exercise the generated code. This crate performs no network or storage I/O.

Run `just prove` to reprove the crate and compare its MIR hashes. Run `just test` to fetch the matching MIR and test the generated Rust and both WebAssembly packages.

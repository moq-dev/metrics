# Proven exponential histogram and sketch

`metrics_sketch` is the bounded Rattle core for base-2 exponential histograms. It accepts finite observations with a `u64` weight (weight `0` is a no-op), folds buckets when a range exceeds the configured capacity, merges snapshots, computes interval deltas, and estimates quantiles.

## Model and limits

- **Bucket mapping:** For non-negative scales, bucket index follows the OpenTelemetry and Prometheus Native Histogram rule `ceil(log2(value) * 2^scale) - 1`. Negative scales use the corresponding coarser logarithmic step.
- **Scale and capacity:** Valid scales lie in `[-4, 20]` and `max_buckets` lies in `[1, 160]`. `ExpHistogram::new` clamps both (`bucket_index` also clamps `scale`), while `from_parts` rejects out-of-range values with `None`.
- **Bounded storage:** Each sign preallocates a 160-slot vector using fallible allocation (returning `false` or `None` on OOM).
- **Failure semantics:** `observe` returns `false` and leaves the histogram unchanged if an observation cannot fit at scale `-4`, produces a non-finite sum, or overflows `u64` counts. `from_parts` rejects negative `zero_threshold`, non-finite `sum`/`min`/`max`, overflowing or mismatched counts (even at `u64::MAX`), and unrepresentable exclusive ends (`offset + len > i32::MAX`, so a one-slot range can start at `i32::MAX - 1` but not `i32::MAX`).

## Proven vs. tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The MIR terminates (`#![total]`), never panics, has no undefined behavior, and uses only fallible allocation. | **Proven** by Rattle for [src/main.rt](src/main.rt) with the pinned standard library and [allocation policy](specs/Allows.antt). |
| Each sign has 160 slots, a zero tail, `len ≤ max_buckets` with `1 ≤ max_buckets ≤ 160`, and an exclusive end that fits in `i32`. Scale stays in `[-4, 20]`. | **Proven** by the [histogram invariant](specs/Lib.antt) and [zero-tail lemma](proofs/Lib.antt). |
| The mathematical sum of both active ranges and the zero bucket equals the stored count. Observation, merge, and delta update the total exactly on success; folding and downscaling preserve it. | **Proven** using natural-number prefix sums and [loop invariants](proofs/Invariants.antt). The proof holds for either outcome of each floating-point threshold comparison. |
| Every integer rank below the count selects a position. Increasing ranks give nondecreasing keys ordered by sign (negative, zero, positive), signed bucket index (negated for negative values), then rank within the bucket. | **Proven** by `lookup` in [src/exp.rt](src/exp.rt) (`Located` contract) and the [monotone theorem](proofs/Lib.antt). All zero ranks share one position. |
| Finite-value checks, bucket placement, scale and threshold alignment, and the IEEE-754 path from a quantile to a rank and from a position to an interpolated, clamped value behave as expected. | **Tested** in [Rust](../../tests/sketch.rs) and [Node.js](../../tests/sketch.mjs) with WasmGC and LLVM wasm32. Floating-point monotonicity and accuracy are outside the proof. |
| Quantile relative error stays below the tested bound for log-normal, bimodal, and heavy-tail inputs. | **Tested** on deterministic synthetic distributions in [Rust](../../tests/sketch.rs), including the `50ms` to `5s` lag range. |
<!-- /proven -->

The proof ends at MIR. Translation by `mir2rs`, `mir2wasmgc`, and `mir2llvm`, allocators, and execution in Rust, WebAssembly, and JavaScript are outside it. This crate performs no network, storage, or foreign-function I/O.

## Checks

Run `just prove` on Linux to reprove the crate and compare its MIR hashes. Run `just test` to fetch the matching MIR and test the generated Rust and both WebAssembly packages.

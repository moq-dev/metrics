# Sparse exponential histograms

`ExpHistogram` stores strictly increasing `BucketRun { offset: i32, count: u64 }` entries for each sign and a separate zero count. A gap costs no slots. Empty histograms allocate nothing. Adding weight to an existing run uses binary search and updates it in place.

## Model and limits

- The offset for a nonzero magnitude is `ceil(log2(abs(value)) * 2^scale) - 1`. An exact power of two belongs to the interval ending there. [Bucket mapping](src/mapping.rt) extracts the exponent and significand from [`Finite`](../metrics_core/README.md), normalizing subnormals with a shift. At most 20 fixed-point squarings resolve the fractional digits. Quantile estimates construct powers directly from binary64 bits.
- `new` clamps scale to `[-4, 20]` and capacity to `[1, 160]` occupied runs per sign. `from_runs` rejects invalid settings, unsorted or duplicate offsets, zero counts, unreachable indices (including gaps between subnormals), wholly folded runs, negative thresholds, reversed extrema, and inconsistent or overflowing totals. `from_owned_runs` accepts already allocated vectors and does no copying. `is_importable` checks whether the current histogram can be imported unchanged.
- `observe` accepts a finite value and a `u64` weight. Zero weight does nothing. `merge` chooses the finest common scale that fits the receiver's capacity. An empty operand does not force a scale change. At scale `-4`, an overfull result fails. Failed mutations, including allocation failures and non-finite sums, leave the histogram unchanged.
- `downscale` coalesces adjacent runs with the same parent using signed floor division. `fold_zero` only widens the zero bucket. A zero threshold never folds a sign bucket. For a positive threshold the first retained bucket contains the next representable magnitude above it. A bucket straddling the threshold stays intact.
- `sub_delta` rejects decreases in count or zero count before alignment, then checks zero and both signs again at the common scale and threshold. A successful delta has unknown extrema. `quantile` traverses negative runs in reverse order, then zeros and positive runs, interpolating within the selected bucket and clamping to known extrema.

## Proven and tested

<!-- proven -->
| Claim | Evidence |
| --- | --- |
| Mapping, histogram lookup, run validation and scalar getters perform no heap operations. | **Proven** by the granular `no_more` entries in [Allows.antt](specs/Allows.antt). Mutating and rebinning paths retain `fallible_allocations`. |
| MIR terminates, never panics, has no undefined behavior, and permits only fallible allocation. | **Proven** by Rattle with [Allows.antt](specs/Allows.antt). |
| Scale and capacity stay in range, both vectors fit the capacity, all counts are positive and offsets strictly increase on each side. | **Proven** by the [histogram invariant](specs/Lib.antt). |
| Both sign masses plus the zero bucket equal the stored count. Observation, merge, and subtraction update that total exactly on success. Folding and downscaling conserve it. | **Proven** with natural-number [prefix sums](proofs/Lib.antt), [loop invariants](proofs/Invariants.antt) and [method contracts](src/exp.rt). These hold for either outcome of threshold comparisons. |
| Each integer rank below the count has a position. Increasing ranks give nondecreasing keys by sign, signed offset and rank within a bucket. | **Proven** by the `lookup` contract and [monotone theorem](proofs/Lib.antt). |
| An importable histogram can be rebuilt exactly from its scalar fields and run vectors. The bucket calculation and the subnormal search follow the same deterministic steps on both paths. | **Proven** by the [import contracts](src/exp.rt), [operational definitions](specs/Mapping.antt) and [loop proofs](proofs/Mapping.antt). |
| Numerical correctness of bit mapping, representable offsets, threshold alignment, reset detection and quantile accuracy. | **Tested** against independent expectations in [Rust](../../tests/sketch.rs) and [wasm32](../../tests/sketch.mjs). Rust also checks allocations, seeded rebinning and relative error on synthetic distributions. |
<!-- /proven -->

The proof ends at MIR. Floating-point accuracy, translation by `mir2rs` and `mir2llvm`, JavaScript glue and host allocation are tested separately. This crate uses no foreign axioms, network or storage. Run `just prove` on Linux and `just test` in the development shell.

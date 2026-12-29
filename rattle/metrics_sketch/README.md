# Sparse exponential histograms

`ExpHistogram` stores strictly increasing `BucketRun { offset: i32, count: u64 }` entries for each sign and a separate zero count. A gap costs no slots. Empty histograms allocate nothing. Adding weight to an existing run uses binary search and updates it in place.

## Model and limits

- The offset for a nonzero magnitude is `ceil(log2(abs(value)) * 2^scale) - 1`. An exact power of two belongs to the interval ending there. [Bucket mapping](src/mapping.rt) extracts the exponent and significand from [`Finite`](../metrics_core/README.md), normalizing subnormals with a shift. At most 20 fixed-point squarings resolve the fractional digits. Quantile estimates construct powers directly from binary64 bits.
- `Scale::new` validates `[-4, 20]` and `BucketLimit::new` validates `[1, 160]` runs per sign. `ExpHistogram::new` takes those values. A `NonNegativeFinite` threshold maps either zero encoding to positive zero.
- `from_runs` rejects unsorted, duplicate, empty, unreachable or wholly folded runs and inconsistent or overflowing counts. `from_owned_runs` takes the vectors without copying. `is_importable` checks whether the histogram can be imported unchanged.
- Optional `Bounds` pair a minimum and maximum. Each must match the outermost occupied bucket on its side. If that side is empty, the extremum must fall in the populated zero interval or, if there are no zeros, in the nearest opposite run. Empty histograms require absent bounds and a zero sum, canonicalized to positive zero. Nonempty sums must be finite. The importer cannot reconstruct the original observations from the runs.
- `observe` takes a finite value and a weight. Zero weight does nothing. `merge` chooses the finest common scale that fits the receiver's capacity. An empty operand does not force a scale change. `SketchError::Full` reports exhaustion at scale `-4`, `Overflow` reports arithmetic failure and `Allocation` reports a refused allocation.
- `downscale` coalesces adjacent runs with the same parent using signed floor division. `fold_zero` only widens the zero bucket. A zero threshold never folds a sign bucket. For a positive threshold the first retained bucket contains the next representable magnitude above it. A bucket straddling the threshold stays intact.
- `sub_delta` rejects decreases in count or zero count before alignment, then checks zero and both signs again at the common scale and threshold. A decrease returns `SketchError::Reset`. A successful delta has unknown extrema. Invalid quantiles return `InvalidQuantile`, while a valid query on an empty histogram returns `Ok(None)`. `quantile` traverses negative runs in reverse order, then zeros and positive runs, interpolating within the selected bucket and clamping to known extrema.
- A subtraction with equal counts and no bucket decrease has no observations to carry a sum, so its result canonicalizes the sum to positive zero even if the two finite snapshots accumulated in a different order.

## Proven and tested

<!-- proven -->
| Claim | Evidence |
| --- | --- |
| Mapping, histogram lookup, run validation and scalar getters perform no heap operations. | **Proven** by the granular `no_more` entries in [Allows.antt](specs/Allows.antt). Mutating and rebinning paths retain `fallible_allocations`. |
| MIR terminates, never panics, has no undefined behavior, and permits only fallible allocation. | **Proven** by Rattle with [Allows.antt](specs/Allows.antt). |
| Scale and capacity stay in range, both vectors fit the capacity, all counts are positive and offsets strictly increase on each side. | **Proven** by the [histogram invariant](specs/Lib.antt). |
| An error from `observe`, `merge`, `downscale` or `fold_zero` leaves the receiver unchanged. | **Proven** by the [failure postconditions](src/exp.rt). Injected allocation failures are **tested** in [Rust](../../tests/sketch.rs). |
| Both sign masses plus the zero bucket equal the stored count. Observation, merge, and subtraction update that total exactly on success. Folding and downscaling conserve it. | **Proven** with natural-number [prefix sums](proofs/Lib.antt), [loop invariants](proofs/Invariants.antt) and [method contracts](src/exp.rt). These hold for either outcome of threshold comparisons. |
| Each integer rank below the count has a position. Increasing ranks give nondecreasing keys by sign, signed offset and rank within a bucket. | **Proven** by the `lookup` contract and [monotone theorem](proofs/Lib.antt). |
| An importable histogram can be rebuilt exactly from its scalar fields and run vectors. The bucket calculation and the subnormal search follow the same deterministic steps on both paths. | **Proven** by the [import contracts](src/exp.rt), [operational definitions](specs/Mapping.antt) and [loop proofs](proofs/Mapping.antt). |
| The clamped scale factor and both representable endpoint offsets agree with `raw` for every scale from `-4` through `20`. | **Proven** by the finite 25-case table and endpoint bridge in [MappingReal.antt](proofs/MappingReal.antt), with `bucket_index` carrying the `raw` postcondition into MIR. |
| Every finite normalized binary64 significand lies in the exact open-left, closed-right real interval selected by `raw`, including the non-positive-scale quotient path and all 20 fixed-point squaring steps. | **Proven** in [Bucket.antt](proofs/Bucket.antt), using the two-limb square bridge, the recursive refinement bound in [Refine.antt](proofs/Refine.antt), and the certified distance from each internal edge in [Edges.antt](proofs/Edges.antt). |
| Each nonzero finite binary64 magnitude maps to its exact bucket. For a threshold strictly between zero and the largest finite value, `boundary` selects the first bucket containing a representable magnitude above it. | **Proven** by `bucket_index` and `first` in [Magnitude.antt](proofs/Magnitude.antt). |
| Fine and coarse argument reduction return fractions in `[0, 1]` with explicit rounding bounds. | **Proven** by `fine` and `coarse` in [Reduction.antt](proofs/Reduction.antt). |
| The mul/add-only Horner interpolation stays within `1.13e-7` relative error of `exp2` on the reduced fraction `[0, 1]`. | **Proven** over `ℝ` in [Polynomial.antt](proofs/Polynomial.antt) and [Accuracy.antt](proofs/Accuracy.antt) by `fractional_bound` using `RattleFloats.Tracking` and a rational Taylor truncation bound. |
| Scaling a certified interpolation through `two_to` has a normal relative bound and an explicit subnormal half-unit term. The out-of-range exponent clamps are exact, while the exceptional top-binade overflow cutoff remains Tested. | **Proven** in [Power.antt](proofs/Power.antt) and [Scaling.antt](proofs/Scaling.antt). |
| End-to-end `bucket_value_at` and `quantile` accuracy, signed-run estimates, extrema clamping, reset detection and the real overflow cutoff. | **Tested** in [Rust](../../tests/sketch.rs) and [wasm32](../../tests/sketch.mjs). The interval lemmas in [Quantile.antt](proofs/Quantile.antt) require exact argument reduction. Rust also checks allocations, seeded rebinning and relative error on synthetic distributions. |
<!-- /proven -->

The proof ends at MIR. Floating-point translation by `mir2rs` and `mir2llvm`, JavaScript glue and host allocation are tested separately. This crate uses no foreign axioms, network or storage. Run `just prove` on Linux and `just test` in the development shell.

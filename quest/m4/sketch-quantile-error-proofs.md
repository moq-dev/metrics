# [S] Finish end-to-end metrics_sketch quantile and overflow real-analysis proofs

## Goal

Complete the remaining ~15% of the real-analysis proof layer for `rattle/metrics_sketch` on top of PR #33's already-proved `Bucket`/`Magnitude`/`Polynomial`/`Accuracy`/`Power`/`Scaling` and `Reduction.{fine,coarse}` theorems — closing the gap to a fully end-to-end formally verified exponential histogram while keeping the `mul`/`add`-only, wasm32-compatible implementation and placing this work in `m4` so it never preempts `m0`–`m3` product milestones or conflicts with PR #40.

Non-goals: switching `metrics_sketch` to `f64::exp2_nearest` / `f64::log2_nearest` (both require `mul_add`, which `mir2llvm` rejects on wasm32 per [kixel-ai/snek#623](https://github.com/kixel-ai/snek/issues/623)), or changing the public `ExpHistogram` API settled by `/quest/m0/sketch-fail-closed-errors-and-bounds.md`.

## Plan

- **Compose argument reduction with scaling (`rattle/metrics_sketch/proofs/Quantile.antt`, `Reduction.antt`):**
  - Carry `Reduction.fine` and `Reduction.coarse`'s explicit rounding tolerances through `exp2` (using `exp_moves` as in `Accuracy.antt`) and compose with `Scaling.{normal, power_bound, overflow}` into an unconditional theorem for `specs.interpolate` and `bucket_value_at` over both scale-sign branches (retaining normal relative error, subnormal absolute tolerance, exact lower tail clamp, and an upper `MAX_FINITE` clamp bound carrying the `Reduction` tolerance since rounded argument reduction can trigger `top` slightly below `MAX_FINITE`, replacing the exact-reduction-only `normal_bucket_interval`/`subnormal_bucket_interval` premises).
- **End-to-end `ExpHistogram::quantile` postcondition (`rattle/metrics_sketch/src/exp.rt`, `proofs/Quantile.antt`):**
  - Compose `lookup`, `Located`, signed-run ordering, `selected_estimate`, `Finite::new`, and `Bounds` extrema clamping (adapted to the fail-closed `Bounds`/`SketchError` API from `/quest/m0/sketch-fail-closed-errors-and-bounds.md`) into an end-to-end postcondition on `ExpHistogram::quantile` covering negative, zero, and positive positions without caller-supplied numerical-error premises.
- **Top-binade real-overflow certificate (`rattle/metrics_sketch/proofs/Power.antt`, `Scaling.antt`):**
  - Prove the exact real-overflow inequality for `two_to` on its own argument (`top(n, x) == true` implies `exp2(1023 + x) > MAX_FINITE`), and derive the corresponding `Reduction`-tolerance approximation bound when `top` fires on a rounded fraction inside `bucket_value_at` and `quantile`.
- **Docs & verification:**
  - Regenerate and publish MIR hashes (`quest gate snek prove --write --affected metrics_sketch`, `snek upload`), pass `just ci`, and promote end-to-end `bucket_value_at`/`quantile` approximation bounds and `two_to`'s exact upper `MAX_FINITE` overflow clamp from **Tested** to **Proven** in `rattle/metrics_sketch/README.md` and `README.md`.

## Required

- [Make metrics_sketch fail-closed with typed errors, bounds, and extrema checks](/quest/m0/sketch-fail-closed-errors-and-bounds.md) - settles `Scale`, `BucketLimit`, `Bounds`, and `SketchError` before closing the final quantile proof layer

## Related

- [kixel-ai/rattle#89](https://github.com/kixel-ai/rattle/issues/89) - mounting `antt/lib/solver` in `//bazel:logic` (optional speedup; `RattleFloats.Solve.{Rat,Real}` works today)
- [kixel-ai/rattle#91](https://github.com/kixel-ai/rattle/issues/91) - `std::vec::Gap` re-export for future zero-alloc in-place `project()` downscaling

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

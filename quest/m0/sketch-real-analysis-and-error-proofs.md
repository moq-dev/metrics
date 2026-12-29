# [M] Prove metrics_sketch real-number bucket mapping and quantile error bounds

## Goal

Complete the remaining real-analysis proof layer for `rattle/metrics_sketch` while preserving the mul/add-only, wasm32-compatible implementation. Existing proofs cover exact bucket mapping, polynomial and scaling bounds, and rounding in fine and coarse argument reduction.

Keep the public `ExpHistogram` API unchanged. Avoid `f64::exp2_nearest` and `f64::log2_nearest` because both require `mul_add`, which `mir2llvm` rejects on wasm32 ([kixel-ai/snek#623](https://github.com/kixel-ai/snek/issues/623)).

## Plan

- Compose `Reduction.fine` and `Reduction.coarse` with `Scaling` into a theorem for `specs.interpolate` and `bucket_value_at` over both scale-sign branches. Carry the argument-reduction tolerance through `exp2` and retain the normal relative, subnormal absolute, and exact tail-clamp cases.
- Add an `ExpHistogram::quantile` postcondition derived from `lookup`, `Located`, signed-run ordering, `selected_estimate`, `Finite::new`, and extrema clamping. Cover negative, zero, and positive positions without caller-supplied numerical-error premises.
- Prove the real-overflow condition for the exceptional top binade and connect it to the runtime `top` predicate before claiming the upper `MAX_FINITE` clamp as Proven.
- Keep the README Proven table aligned with the theorems actually discharged. Promote end-to-end `bucket_value_at` and `quantile` accuracy only after those compositions are proved.

## Related

- [Tighten zero-alloc Allows.antt policies and layout/hot-path hardening across m0/m1 crates](/quest/m0/zero-alloc-allows-and-layout-hardening.md) - proves `no_more` on pure paths and retains the follow-up model/table-proof work

- [kixel-ai/rattle#89](https://github.com/kixel-ai/rattle/issues/89) - mounting `antt/lib/solver` in `//bazel:logic` (optional speedup if available; `RattleFloats.Solve.{Rat,Real}` works today)
- [kixel-ai/rattle#91](https://github.com/kixel-ai/rattle/issues/91) - `std::vec::Gap` re-export for future zero-alloc in-place `project()` downscaling

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

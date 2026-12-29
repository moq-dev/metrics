# [M] Prove metrics_sketch real-number bucket mapping and quantile error bounds

## Goal

Formally prove in `rattle/metrics_sketch` — over exact real numbers (`reals`, `RattleFloats.Tracking`, `RattleFloats.Solve.{Rat,Real}`, `<level l> where l >= 1, logic l`, and `May` tolerance-ε refinement) — both the exact OTel exponential-histogram bucket mapping of `bucket_index` and piecewise certified accuracy bounds for `fractional_two`, `two_to`, `bucket_value_at`, and `ExpHistogram::quantile` (tight relative error on normal unclamped values, explicit subnormal rounding tolerance on `[-1074, -1022)`, and exact clamping below `2^-1074` / above `MAX_FINITE`), **without** introducing `f64::mul_add` (`fma`) so `metrics_sketch` stays fast, compact, and 100% compatible with `mir2llvm`'s `Target::Wasm32` (`snek js`).

Non-goals: switching `metrics_sketch` to `f64::exp2_nearest` / `f64::log2_nearest` (rejected: both invoke `f64::mul_add`, which `mir2llvm` refuses on `wasm32` per `kixel-ai/snek#623`, and pull multi-precision search tables into browser `.wasm` bundles; `f64::*_nearest` is reserved for Linux-server-only `metrics_promql`), or changing the public `ExpHistogram` API.

## Plan

- **Decision (2026-12-28, maintainer `/quest-plan`):** Keep `metrics_sketch`'s compact, `mul_add`-free `*`/`+` Horner polynomial in `src/mapping.rt` and prove its accuracy against `ℝ` with `RattleFloats.Tracking` + `RattleFloats.Solve.{Rat,Real}` + `May` tolerance-ε refinement (rejected: leaving float accuracy tested-only; migrating `metrics_sketch` to `f64::exp2_nearest` gated on wasm32 software `fma`).
- **1-`refl` finite scale & bounds proofs (`rattle/metrics_sketch/proofs/MappingReal.antt`):**
  - Build directly on the operational definitions already proven in `rattle/metrics_sketch/specs/Mapping.antt` and `proofs/Mapping.antt` (`factor`, `low`, `high`, `raw`, `boundary`, `occupied` — landed in `#24`), avoiding re-proving machine-level loop extraction.
  - Use `native.Bool.eq_of_all_below` to prove in one `refl` over all 25 scales (`-4..=20`) that `factor(scale) == 2^|scale|` and `[low(scale), high(scale)]` matches `raw(MIN_SUBNORMAL, scale)` through `raw(MAX_FINITE, scale)`.
- **Exact `bucket_index` theorem over `ℝ` (`<level l> where l >= 1, logic l`):**
  - Import pre-mounted `reals`, `RattleFloats.Solve.Real` (`ring`/`lin` with `&`/`✕`/`multiple`/`square`), `Rattle.core.specs.Numbers.Elementary.Functions.{exp2, log2}`, and `Rattle.core.specs.Lemmas.Numbers.Elementary.Moves` (`exp2-add`, `exp2-whole`, `exp2_mono`), plus `Rattle.core.specs.Lemmas.Numbers.Integers.Signed` (`signed` ruleset for `div_euclid`/`rem_euclid`).
  - Prove the real-number bridge from `specs.Mapping.raw` (and thus `bucket_index`) to `ℝ`: for every valid `scale in -4..=20` and every nonzero `v: Finite`, `k = bucket_index(v, scale)` satisfies `exp2 (k / 2^scale) < |v| ≤ exp2 ((k + 1) / 2^scale)` (covering subnormals, powers of two, negative scales, and the 95-bit fixed-point `refine`/`square` loop). If the proof uncovers any edge-case rounding discrepancy in the 95-bit squaring loop, fix it and add a regression vector in `tests/sketch.rs` + `tests/sketch.mjs`.
  - Prove `specs.Mapping.boundary` (`zero_boundary(threshold, scale)`) is the first bucket strictly containing representable magnitudes above `threshold`.
- **Piecewise certified `fractional_two`, `two_to`, `bucket_value_at`, and `quantile` error bounds:**
  - Use `RattleFloats.Tracking` (`Code` + `Report`, symbolic rounding-error cancellation in `refl`) and `RattleFloats.Solve.{Rat,Real}` to prove a tight relative-error bound `ε` on `fractional_two(x)` vs `exp2(x)` for `x ∈ [0, 1]`, and a **piecewise** accuracy theorem on `two_to(e, x)` and `bucket_value_at(index, scale, f)` vs `exp2((index + f) / 2^scale)`:
    - *Normal unclamped domain* (`-1022 ≤ exponent ≤ 1023`, result within `[2^-1022, MAX_FINITE]`): tight certified relative error `ε`.
    - *Subnormal domain* (`-1074 ≤ exponent < -1022`): explicit absolute error bound of half a subnormal unit (`2^-1075`) plus polynomial rounding contribution (avoiding false uniform relative bounds near `2^-1074`).
    - *Clamped tails* (`exponent < -1074` → `MIN_SUBNORMAL = 2^-1074`, `exponent > 1023` or overflow → `MAX_FINITE`): explicit exact clamp postconditions.
    (Checking whether `RattleFloats` hits any missing extension on the pinned bundle; if needed, note `kixel-ai/rattle#67` as a pin-bump prerequisite.)
  - Compose with `exp.rt`'s already-proven `Located` / `monotone` rank theorems using a small `May` tolerance-ε specification (modeled on Rattle's `examples/ray_tracer`) proving that for any valid `ExpHistogram` and `q ∈ [0, 1]`, `quantile(q)` returns a finite estimate within the selected bucket's exact real interval expanded by the piecewise normal-relative or subnormal-absolute tolerance (and clamped cleanly to `[min, max]` / `MIN_SUBNORMAL` / `MAX_FINITE`).
- **Proof hygiene & verification:**
  - Scope float/real lemmas under `mapping-default_tactic` (`PREFIX-default_tactic`) and distill heavy `grind` steps to `grind_qf` so `snek prove` stays fast.
  - Regenerate MIR hashes on Linux with `quest gate snek prove --write --affected metrics_sketch`, verify `just prove` and `just test` (Rust + wasm32), and promote bit mapping and quantile error accuracy from **Tested** to **Proven** in `rattle/metrics_sketch/README.md` (`<!-- proven -->` table).

## Related

- [Tighten zero-alloc Allows.antt policies and layout/hot-path hardening across m0/m1 crates](/quest/m0/zero-alloc-allows-and-layout-hardening.md) - proves `no_more` on pure paths and retains the follow-up model/table-proof work

- [kixel-ai/rattle#89](https://github.com/kixel-ai/rattle/issues/89) - mounting `antt/lib/solver` in `//bazel:logic` (optional speedup if available; `RattleFloats.Solve.{Rat,Real}` works today)
- [kixel-ai/rattle#91](https://github.com/kixel-ai/rattle/issues/91) - `std::vec::Gap` re-export for future zero-alloc in-place `project()` downscaling

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

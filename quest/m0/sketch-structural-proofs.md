# [M] Prove structural invariants, termination, and discrete rank-lookup monotonicity for metrics_sketch

## Goal

Prove `#![total]` termination, bounded bucket capacity (`<= max_buckets <= 160` per sign), exact count conservation (`sum(buckets) + zero_count == count`), and discrete rank-lookup monotonicity in `quantile` for `rattle/metrics_sketch` in Rattle. Fix the saturating count-sum validation and upper-offset boundary in `from_parts`, delete the unreachable `clear_buckets` fallback branches in `add_to_range` once the capacity bound is proven, and update `rattle/metrics_sketch/README.md`'s proven catalog with the exact boundary between proven structural/integer invariants and tested IEEE-754 float interpolation.

Non-goals: proving IEEE-754 `RattleIeee.Float` monotonicity across `fractional_two`'s degree-8 Horner polynomial, `two_to`, `bucket_value_at`, or `clamp_quantile` (those float interpolation paths remain tested in `tests/sketch.rs` and `tests/sketch.mjs`), changing `sub_delta` zero-threshold alignment semantics, or gating `m1`/`m2` quests on this proof work.

## Plan

- **Termination (`#![total]`):**
  - Add `#![total]` to `rattle/metrics_sketch/src/main.rt` alongside `#![never_panics]` and remove `#[partial]` from all 31 annotated functions in `rattle/metrics_sketch/src/exp.rt`.
  - Supply termination measures/variants for every `while` loop (`from_parts`, `merge`, `sub_delta`, `quantile`, `observe`, `fold_zero_buckets`, `merge_range`, `subtract_range`, `two_to`, `sum_buckets`, `raw_bucket_index`, `downscale`, `range_scale`, and `add_to_range`).
- **Structural invariant and count conservation (`rattle/metrics_sketch/specs/Lib.antt`, `proofs/Lib.antt`):**
  - Define an `ExpHistogram` validity predicate holding across `new` (`exp.rt:43-69`), `with_zero_threshold` (`exp.rt:72-74`), `from_parts` (`exp.rt:98-140`), `merge` (`exp.rt:143-175`), `sub_delta` (`exp.rt:177-201`), `observe` (`exp.rt:244-286`), `fold_zero_buckets` / `align_zero_thresholds` (`exp.rt:335-371`), and `downscale` / `range_scale` / `add_to_range` (`exp.rt:582-677`):
    - `positive.len() == MAX_BUCKETS` and `negative.len() == MAX_BUCKETS` (`160`), with `1 <= max_buckets <= MAX_BUCKETS`, `positive_len <= max_buckets`, `negative_len <= max_buckets`, and trailing slots `positive[positive_len..MAX_BUCKETS]` / `negative[negative_len..MAX_BUCKETS]` equal to `0`.
    - `MIN_SCALE <= scale <= MAX_SCALE` (`-4..=20`), and non-overflowing bucket index spans when non-empty: `offset as i64 + len as i64 <= i32::MAX as i64` (enforced in `from_parts` as well, with a unit test in `tests/sketch.rs`). Requiring `offset + len <= i32::MAX` (rather than `offset + len - 1 <= i32::MAX`) ensures `offset.saturating_add(len as i32).saturating_sub(1)` in `combined_span` (`exp.rt:326-329`), `range_scale` (`exp.rt:617`), and `add_to_range` (`exp.rt:638`) never clamps `high` down by one at `i32::MAX`.
    - Exact count conservation in mathematical integers: `sum(positive[0..positive_len]) + sum(negative[0..negative_len]) + zero_count == count_total` (which fits in `u64`, since `count_total: u64`).
  - Fix `from_parts` (`exp.rt:136-138`) to sum the untrusted `positive` and `negative` input slices with `checked_add` and return `None` on `u64` overflow instead of calling saturating `positive_count()`/`negative_count()` (which currently accepts e.g. `positive = [u64::MAX, 1], zero_count = 0, count_total = u64::MAX`); add a unit test in `tests/sketch.rs`.
  - Prove `fold_zero_buckets` conserves `sum(buckets) + zero_count == count_total` parametrically over any boolean bucket predicate, requiring no IEEE-754 float model (and proving `zero.checked_add(*bucket)` never overflows while the invariant holds). Preserve `sub_delta`'s conservative pre-alignment `previous.zero_count > self.zero_count` check (`exp.rt:178`) alongside the post-alignment check (`exp.rt:189`).
  - Prove `saturating_add` in `downscale` (`exp.rt:595`), `add_to_range` (`exp.rt:673`), and `sum_buckets` (`exp.rt:509`) never saturates when the invariant and `checked_add` on `count_total` hold.
  - Once `span <= max_buckets <= MAX_BUCKETS` is proven after the downscaling loop in `add_to_range`, delete the unreachable `clear_buckets(buckets)` fallback branches at `exp.rt:650` and `exp.rt:667` along with the dead `clear_buckets` helper (`exp.rt:563-569`).
- **Discrete rank-lookup monotonicity in `quantile` (`exp.rt:203-242`):**
  - Extract the pure discrete rank-lookup step mapping `rank < count_total` to a discrete position (`Sign::Negative { bucket_index, within } | Sign::Zero | Sign::Positive { bucket_index, within }`, where negative buckets are walked in descending index order toward zero and positive buckets in ascending index order from zero).
  - Prove that under the `ExpHistogram` count-conservation invariant, non-decreasing `rank` maps to lexicographically non-decreasing ordered keys `(sign_order, signed_bucket_key, within_rank)` where `Negative < Zero < Positive` and `signed_bucket_key: i64` is `-(bucket_index as i64)` for `Negative`, `0` for `Zero`, and `+(bucket_index as i64)` for `Positive`.
  - Keep `quantile`'s IEEE-754 float interpolation (`fractional_two`, `two_to`, `bucket_value_at`, `clamp_quantile`) covered by the existing Rust and Node.js tests (`tests/sketch.rs`, `tests/sketch.mjs`).
- **Verification and documentation:**
  - Update the `<!-- proven -->` catalog in `rattle/metrics_sketch/README.md` to list `#![total]`, bounded bucket capacity, exact count conservation, and discrete rank-lookup monotonicity as proven while explicitly documenting that IEEE-754 float interpolation and quantile accuracy remain tested in Rust and WebAssembly.
  - Regenerate MIR hashes on Linux with `quest gate snek prove --write --affected metrics_sketch`, verify with `just prove`, and pass `just test` (Rust, WasmGC, and LLVM wasm32).

## Closes

- [Prove numerical invariants for rattle/metrics_sketch in Rattle](https://github.com/moq-dev/metrics/issues/7)

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

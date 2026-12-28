# [M] Prove primitive and column codec round-trip lemmas for metrics_wire

## Goal

Prove compositional round-trip lemmas in Rattle for every primitive and column codec in `rattle/metrics_wire` (`put_varint`/`get_varint`, `put_i64`/`get_i64`, `put_float`/`get_float`, `put_timestamp_column`/`get_timestamp_column`, `put_value`/`get_value`, and `put_histogram`/`get_histogram`), add a deterministic randomized valid-batch round-trip corpus in Rust and WebAssembly tests, and update `rattle/metrics_wire/README.md`'s proven catalog for the newly proven column lemmas and tested corpus.

Non-goals: proving end-to-end `Batch::decode(Batch::encode(batch)) == Ok(batch)` (`/quest/m0/wire-batch-roundtrip-proof.md`), tightening v2 decoding into a canonical-wire bijection (`encode(decode(bytes)) == Ok(bytes)`), extracting a separate primitive codec crate before `m2` starts, or gating `m1`/`m2` quests on this proof work.

## Plan

- **Keep codecs cleanly modularized inside `rattle/metrics_wire`:**
  - `rattle/metrics_wire/src/lib.rt` already enforces `#![never_panics]` and `#![total]`. Keep the primitive and column codecs in `rattle/metrics_wire/src/codec.rt` (or internal submodules of `metrics_wire`) and their `.antt` specs/lemmas in `rattle/metrics_wire/specs/` and `proofs/` cleanly factored so `/quest/m2/block-codec-and-index.md` can later reuse the varint/zig-zag primitives and lemmas as well as the compositional prefix-preserving proof pattern without premature crate extraction.
- **Compositional prefix-preserving round-trip lemmas (`rattle/metrics_wire/specs/`, `proofs/`):**
  - State each lemma in prefix/suffix form: if `put_*(out, x)` appends `encoded` bytes onto `out`, then `get_*(prefix ++ encoded ++ suffix, at = prefix.len())` returns `Ok(x)` and advances `at` to `prefix.len() + encoded.len()` (plus matching decoder state updates for stateful codecs).
  - **LEB128 varints & byte/string framing:** `put_byte`/`get_byte`, `put_varint`/`get_varint` (`codec.rt:70-95`), `put_bytes`/`get_bytes`, and `put_string`/`get_string` (`codec.rt:97-128`) under sufficient `DecodeBudget`.
  - **Signed zig-zag integers:** `put_i64`/`get_i64` (`codec.rt:133-142`), covering `i64::MIN`, `-1`, `0`, and `i64::MAX`.
  - **Gorilla XOR floats:** `put_finite`/`get_finite` (`codec.rt:144-148`) and `put_float`/`get_float` (`codec.rt:150-220`) over valid `Finite(u64)` values (bit-exact equality, preserving `-0.0` vs `+0.0`), carrying the window invariant (`has_window => previous_leading <= 63 && previous_trailing <= 63 && previous_leading + previous_trailing < 64`) across calls.
  - **Delta-of-delta timestamps:** `put_timestamp_column`/`get_timestamp_column` (`codec.rt:461-551`). Handle the signed-zero state-machine catch explicitly: for sequences such as `[10, 5, 5]`, the encoder finishes sample 2 with `(previous_negative = false, previous_magnitude = 0)` while the decoder finishes with `(previous_negative = true, previous_magnitude = 0)`. Relate encoder and decoder `(negative, magnitude)` states by mathematical signed integer value (`if negative { -(magnitude as int) } else { magnitude as int }`) in the loop invariant (keeping `codec.rt` wire output byte-identical) so induction closes cleanly across arbitrary sign flips and `u64::MAX` raw-reset (`mode == 2`) jumps.
  - **Delta-encoded histogram runs:** `put_histogram`/`get_histogram` (`codec.rt:335-384`) for valid `ExpHistogram` values (`ExpHistogram::validate`), proving `i64`-widened offset differences round-trip back to exact `i32` offsets across `i32::MIN..=i32::MAX` gaps.
  - **Typed sample values and reset-safe counters:** `put_value`/`get_value` (`codec.rt:386-448`) tracking `(previous_counter, has_counter)` and Gorilla float state across all `SampleValue` variants (`Counter`, `Gauge`, `Histogram`, `EndOfSeries`).
- **Deterministic randomized valid-batch test corpus:**
  - Add a deterministic seeded valid-batch round-trip generator in `tests/metrics_wire.rs` (with a cross-check slice in `tests/metrics_wire.mjs` against both WasmGC and LLVM wasm32) exercising `i64::MIN`/`i64::MAX`, timestamp sign flips (including `[10, 5, 5]`) and `u64::MAX` raw-reset jumps, Gorilla window reuse and expansion, `-0.0` vs `+0.0`, `i32::MIN`→`i32::MAX` histogram run gaps, near-full dictionaries, and frames right at `MAX_FRAME_BYTES` / `MAX_DECODED_BYTES`.
- **Documentation and verification:**
  - Update the `<!-- proven -->` catalog in `rattle/metrics_wire/README.md` (`README.md:49-58`) to list the proven primitive/column round-trip lemmas alongside the tested seeded valid-batch corpus, while noting that end-to-end `Batch::decode(Batch::encode(batch))` composition remains in `/quest/m0/wire-batch-roundtrip-proof.md`.
  - Regenerate MIR hashes on Linux with `quest gate snek prove --write --affected metrics_wire`, verify with `just prove`, and pass `just test` (Rust, WasmGC, and LLVM wasm32), keeping the golden frame in `tests/metrics_wire.hex` unchanged.

## Related

- [Prove that metrics_wire's decode undoes encode](https://github.com/moq-dev/metrics/issues/8) - batch-level theorem and issue closure live in `/quest/m0/wire-batch-roundtrip-proof.md`
- [Prove end-to-end Batch decode undoes encode in metrics_wire](/quest/m0/wire-batch-roundtrip-proof.md) - composes these column lemmas into the full batch left-inverse theorem
- [Immutable columnar block codec and per-block bitmap postings (metrics_block)](/quest/m2/block-codec-and-index.md) - can reuse the varint/zig-zag lemmas and compositional round-trip proof pattern

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

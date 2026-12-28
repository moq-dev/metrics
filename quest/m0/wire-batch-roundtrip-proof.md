# [M] Prove end-to-end Batch decode undoes encode in metrics_wire

## Goal

Prove in Rattle that `Batch::decode(&bytes) == Ok(batch)` whenever `batch.encode() == Ok(bytes)` for every valid in-budget `metrics_wire::Batch` (modulo fallible allocation during decode), and update `rattle/metrics_wire/README.md`'s proven catalog to reflect the proven left-inverse round-trip theorem.

Non-goals: tightening v2 decoding to prove a canonical-wire bijection (`encode(decode(bytes)) == Ok(bytes)`, which would break the v2 wire format), or gating `m1`/`m2` quests on this proof work.

## Plan

- **Dictionary and record-level round-trip lemmas (`rattle/metrics_wire/specs/`, `proofs/`):**
  - Prove `collect_dictionary` (`codec.rt:238-255`) interns every string referenced by `batch.samples` and `batch.events` so subsequent `Dictionary::intern` calls during encoding (`codec.rt:45-55`) never mutate the dictionary and return an in-bounds index whose `Dictionary::get` (`codec.rt:57-63`) yields the exact original `String`.
  - Prove `put_labels`/`get_labels` (`codec.rt:296-318`), `put_temporality`/`get_temporality` (`codec.rt:320-333`), and `put_events`/`get_event` (`codec.rt:553-583`) invert each other on validated `Labels`, `Temporality`, and `Event` values (`model.rt:161-171`, `model.rt:413-421`), and prove `put_sample_metadata`/`get_sample_metadata` (`codec.rt:450-459`) recovers the exact `(scope, name, labels, temporality)` fields of a validated `MetricSample` (`model.rt:345-361`) while preserving the caller-supplied `timestamp_ms` and setting `value` to `SampleValue::EndOfSeries` (leaving timestamps and values to their dedicated column lemmas).
- **Exact `DecodeBudget` equivalence (`codec.rt:270-294` vs `codec.rt:615-654`):**
  - Prove that whenever `estimate_decoded_cost(batch, &dictionary)` succeeds (`Ok(())`), the sequence of `DecodeBudget::charge_*` calls performed by `decode_batch` over the encoded frame consumes the exact same byte total (never returning `WireError::Limit` or `WireError::Overflow`).
- **End-to-end `Batch::decode(encode(batch))` theorem (`batch.rt:47-71`, `codec.rt:585-654`):**
  - Compose header framing (`MAGIC`, `VERSION`, `run_id`, `batch_id`, counts), dictionary decode, timestamp column, sample metadata column, value column, event records, trailing-byte check (`at == data.len()`), and final `batch.validate()` (`batch.rt:66-71`) using the column round-trip lemmas from `/quest/m0/wire-column-roundtrip-proofs.md`.
  - Because `Finite(pub(crate) u64)` (`model.rt:177-191`) compares raw IEEE-754 bits, structural equality `decoded == batch` holds bit-for-bit including `-0.0` vs `+0.0`.
  - State the allocation assumption cleanly per `specs/Allows.antt`: if `batch.encode() == Ok(bytes)` and `Batch::decode(&bytes)` does not fail with `WireError::Allocation`, then `Batch::decode(&bytes) == Ok(batch)`.
- **Documentation and verification:**
  - Update the `<!-- proven -->` table in `rattle/metrics_wire/README.md` (`README.md:49-58`) to replace `"No theorem says that decode undoes encode."` with the proven left-inverse theorem, explicitly noting that v2 decode does not enforce canonical wire encoding (`encode(decode(bytes))` is out of scope) and that allocation failure during decode still returns `Err(WireError::Allocation)`.
  - Regenerate MIR hashes on Linux with `quest gate snek prove --write --affected metrics_wire`, verify with `just prove`, and pass `just test` (Rust, WasmGC, and LLVM wasm32), keeping `tests/metrics_wire.hex` unchanged.

## Required

- [Prove primitive and column codec round-trip lemmas for metrics_wire](/quest/m0/wire-column-roundtrip-proofs.md) - supplies the primitive and column round-trip lemmas composed here

## Related

- [Immutable columnar block codec and per-block bitmap postings (metrics_block)](/quest/m2/block-codec-and-index.md) - follows the same compositional round-trip proof structure for Tier 2/3 blocks

## Closes

- [Prove that metrics_wire's decode undoes encode](https://github.com/moq-dev/metrics/issues/8)

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

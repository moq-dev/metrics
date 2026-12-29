# Metrics wire core

`metrics_wire` is the bounded Rattle core for metrics samples, structured events, and the versioned columnar wire codec. It owns canonical scopes and labels, finite numeric values, temporality, explicit `EndOfSeries` markers, and exponential-histogram bucket runs.

## Wire format and limits

Frames start with magic `MW01` and version `2`, followed by:

1. Big-endian 128-bit `run_id` and LEB128 `batch_id`.
2. Sample count, event count, and per-batch string dictionary.
3. Timestamp column (delta-of-delta encoded).
4. Sample metadata (dictionary-indexed scope/name/labels and temporality).
5. Sample value column (reset-safe integer counter deltas, zig-zag LEB128 integer gauges, Gorilla-style XOR float windows, histogram bucket runs with delta-encoded offsets and plain LEB128 counts, and `EndOfSeries`).
6. Event records (dictionary-indexed scope, kind, labels, and field keys; inline field values).

The codec rejects truncated or trailing-byte frames, unknown versions, invalid UTF-8, invalid scopes, non-finite values, zero-width delta windows, `start_ms > timestamp_ms`, inconsistent histogram counts, non-canonical labels or bucket runs, and frames exceeding byte or cardinality budgets. `EndOfSeries` is a distinct sample value so staleness never enters numeric gauges or histograms as `NaN`.

Event identity is deliberately outside the untrusted frame: `run_id` marks the emitter restart boundary, and a collector or relay attaches its authenticated principal after decoding.

Hard ceilings enforced across construction, encoding, and decoding (per-value and batch-count limits apply at construction and decode; frame size, decoded memory budget, and dictionary entry limits apply at encode and decode):

| Budget | Limit |
| --- | --- |
| Frame bytes / decoded memory budget | `1 MiB` / `2 MiB` |
| Samples / events per batch | `1,024` / `1,024` |
| Dictionary entries | `4,096` |
| Scope length / path segments | `4,096` bytes / `32` |
| Metric name or event kind / field key | `256` bytes |
| Labels per sample or event (key / value) | `64` (`128` / `256` bytes) |
| Fields per event (value) | `64` (`256` bytes) |
| Histogram bucket runs per sign | `160` |

## The `Batch` handle

`Batch` is the shared opaque API across Rattle, Rust, and both WebAssembly packages. Every value is validated at construction so a batch never holds an invalid sample or event:

- **Write:** `Batch::new(run_id, batch_id)`, then `push_sample` and `push_event`. `MetricSample::new` validates the timestamp, scope, name, `Labels`, `Temporality`, and `SampleValue`. `Labels::insert` maintains canonical key order. `ExpHistogram::new` with `push_positive` and `push_negative` maintains the total count. `Event::new` takes the sequence number, timestamp, scope, kind, and labels, and `push_field` appends fields. A refused push returns `WireError` and leaves state unchanged.
- **Frame:** `Batch::encode` and `Batch::decode`. A batch within every per-field cardinality limit can still exceed the `1 MiB` frame or `2 MiB` decoded budget, in which case `encode` returns `WireError::Limit` without modifying the batch.
- **Read:** Indexed accessors (`sample_*`, `event_*`) return `None` for out-of-range indices or mismatched kinds, run in `O(1)` time, and lend strings without copying. `sample_histogram` returns summary fields while `sample_positive_run` and `sample_negative_run` read bucket runs by index.

Rattle callers can also borrow slices directly via `samples()` and `events()`.

## Proven vs. tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The core never panics, always terminates (`#![total]`), and has no undefined behavior for any bytes or calls on a `Batch`. Each allocation can fail without aborting. | **Proven** by Rattle for the MIR of [src](src), with [fallible allocation](specs/Allows.antt) as the only allowance. |
| Scopes, labels, finite values, temporality, histograms, events, and limits are checked where each value is made, and a refused push changes nothing. | **Tested** in [Rust](../../tests/metrics_wire.rs), and in part in [Node.js](../../tests/metrics_wire.mjs). |
| Each primitive and column codec reads back what it wrote and stops right after it, whatever bytes precede or follow: varints, zig-zag integers, byte strings and text, floats by their bits, the timestamp column, bucket runs, histograms, and each sample value with the counter and float state it carries. | **Proven** by Rattle as [contracts on the codecs](src/codec.rt), against the format in [specs](specs). They hold where the writer succeeds; allocating readers may still return `Allocation` and require remaining decode budget. |
| Every field of a batch survives a round trip. Every truncation of a frame is refused, and every mutated frame is refused or decodes to a batch that round-trips. | **Tested** in the interpreter and in [Rust](../../tests/metrics_wire.rs) across 4,096 seeded batches, column extremes, a full dictionary, and frames at both byte limits. No theorem says yet that `decode` undoes `encode`: the dictionary, labels, temporality, events, and whole frame remain tracked in [wire-batch-roundtrip-proof.md](../../quest/m0/wire-batch-roundtrip-proof.md). |
| Rust, WasmGC, and LLVM wasm32 write [the same golden frame](../../tests/metrics_wire.hex) and read identical fields from it. All three write identical bytes for 64 seeded batches, and both WebAssembly packages agree on the hostile corpus. | **Tested** in [Rust](../../tests/metrics_wire.rs) and [Node.js](../../tests/metrics_wire.mjs) on the output of `mir2rs`, `mir2wasmgc`, and `mir2llvm`. |
<!-- /proven -->

The proof ends at MIR. Translation, WebAssembly engines, and host allocators are tested, not proven. This crate has no network, storage, TLS, or other foreign-function assumptions.

## Checks

Run `just prove` on Linux to check the committed MIR hashes. Run `just test` to fetch the matching MIR and run the Rust, WasmGC, and wasm32 contract tests.

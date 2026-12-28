# Metrics wire core

`metrics_wire` is the Rattle core for bounded metrics samples and structured
events. It owns the canonical scope and label values, finite numeric values,
temporality, explicit end-of-series markers, exponential-histogram bucket runs,
and a versioned batch codec. Every decoded string, label set, field list,
histogram run list, sample list, and event list has a hard limit.

The wire frame starts with `MW01`, followed by version 2, a 128-bit run
identifier, a batch identifier, sample and event counts, a per-batch string
dictionary, timestamp and metadata columns, value columns, and event records.
Integers use LEB128, signed values use zig-zag encoding, counters use reset-safe
deltas, timestamps use delta-of-delta encoding, float columns use Gorilla-style
XOR windows, and histogram offsets use deltas. Event field keys use the
dictionary while field values stay inline. The codec rejects truncated frames,
unknown versions, invalid UTF-8, invalid scopes, non-finite values, zero-width
delta windows, inconsistent histogram counts, non-canonical labels or bucket
runs, and frames that exceed the byte or cardinality budgets. `EndOfSeries` is a
distinct sample value, so staleness never enters a numeric gauge or histogram as
`NaN`.

Event identity is deliberately outside the untrusted frame. The batch run ID
provides the emitter restart boundary. A collector or relay adds its
authenticated principal after decoding instead of accepting a peer-asserted
principal.

## The `Batch` handle

`Batch` is the one API of the crate, the same in Rattle, Rust and both
WebAssembly packages. It is opaque, and each value is checked where it is made,
so a batch never holds an invalid sample or event.

- **Write:** `Batch::new(run_id, batch_id)`, then `push_sample` and `push_event`.
  `MetricSample::new` takes the scope, name, `Labels`, `Temporality` and
  `SampleValue`. `Labels::insert` keeps the canonical order. `ExpHistogram::new`
  with `push_positive` and `push_negative` keeps the total count. `Event::new`
  takes the scope, kind and labels, and `push_field` adds the fields. A refused
  push gives a `WireError` and changes nothing.
- **Frame:** `encode` and `decode`. A batch within every cardinality limit can
  still be over the byte budget, and then `encode` gives `Limit` and leaves the
  batch as it was.
- **Read:** each accessor takes the index of a sample or event and gives nothing
  for an index out of range or a value of another kind. Each costs constant time
  and lends text without copying it. `sample_histogram` gives everything but the
  bucket runs, which `sample_positive_run` and `sample_negative_run` read.

Rattle crates can also borrow the lists with `samples` and `events`.

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The core never panics, always ends and has no undefined behavior, for any bytes and any calls on a `Batch`. Each allocation can fail without aborting. | **Proven** by Rattle for the MIR of [the `.rt` sources](src), with [fallible allocation](specs/Allows.antt) as the only allowance. |
| Scopes, labels, finite values, temporality, histograms, events and limits are checked where a value is made, and a refused push changes nothing. | **Tested** in [Rust](../../tests/metrics_wire.rs), and in part in [Node.js](../../tests/metrics_wire.mjs). |
| Each primitive and column codec reads back what it wrote and stops right after it, whatever bytes come before and after: varints, zig-zag integers, byte strings and text, floats by their bits, the timestamp column, bucket runs, histograms, and each sample value with the counter and float state it carries. | **Proven** by Rattle as [contracts on the codecs](src/codec.rt), against the format in [`specs`](specs). They hold where the writer succeeds. A reader that allocates may still give `Allocation`, and needs what it charges to be left in the budget. |
| Every field of a batch survives a round trip. Each truncation of a frame is refused, and each mutated one is refused or decodes to a batch that round-trips. | **Tested** in the interpreter and in [Rust](../../tests/metrics_wire.rs), with 4096 seeded batches, the extremes of each column, a full dictionary, and frames right at both byte limits. No theorem says yet that `decode` undoes `encode`: the dictionary, labels, temporality, events and the whole frame [remain](../../quest/m0/wire-batch-roundtrip-proof.md). |
| Rust, WasmGC and LLVM wasm32 write [the same frame](../../tests/metrics_wire.hex), and read the same fields from it. All three write the same bytes for 64 of the seeded batches, and both WebAssembly packages read those back and answer the same to a hostile corpus. | **Tested** in [Rust](../../tests/metrics_wire.rs) and [Node.js](../../tests/metrics_wire.mjs) on the output of `mir2rs`, `mir2wasmgc` and `mir2llvm`. |
<!-- /proven -->

The proof ends at the MIR. The translations, the WebAssembly engines and the
allocators behind them are tested, not proven. The crate has no network, storage,
TLS, or other foreign-function assumptions.

`just prove` checks the committed MIR hashes on a proving Linux host. `just test`
fetches the same MIR and runs the Rust, WasmGC, and wasm32 tests.

# `metrics_sdk`

`metrics_sdk` is the single Rattle facade used by `@moq/metrics`. It keeps
scope and name validation, query and preset tracks, wire-v4 encoding, ML01
validation, timed-group headers, and exponential-histogram math in the proven
cores. Browser callers receive an
owned byte buffer and metadata in one call, then use `copyBytes` once. The
returned buffer starts at offset zero and is safe to retain across later calls
and WebAssembly memory growth.

## Boundary

Inbound wire and ML01 bytes are borrowed as a checked `Region`. `decode_frame`
validates the complete frame with `metrics_live::Frame::decode`, returns its
single owned `Vec<u8>`, and exposes quality, folded-row, sequence, and layout
metadata alongside it. The JS binding makes typed-array views over that one
copied buffer and calls one `TextDecoder.decode` for its validated string table.
No mutable static or thread-local state is used.

`encode_batch` is the only encoder. It takes samples of every `SeriesKind` of
`metrics_wire`, structured events, labels for the whole batch and labels for
each sample. Floats cross as their IEEE-754 bits. `sketch_histogram` makes the
histogram of a sample from plain values.

`validate_scope` and `validate_metric_name` are the checks of `metrics_core`
and the wire. `preset_track` is that of `metrics_serve`, whose server resolves
the track.

## Proven

<!-- proven -->
| Claim | Evidence |
| --- | --- |
| Facade calls are panic-free and total for every byte string and numeric input. | **Proven** by Rattle for `src` with `#![never_panics]` and `#![total]`. |
| `validate_scope` takes exactly the scopes of `metrics_core`, and `validate_metric_name` exactly the names of up to 256 bytes without control characters. | **Proven** as `accepts` and `checks` of both in [`api.rt`](src/api.rt). |
| A preset track is its valid scope, `/.metrics/view/` and its name, and nothing else. | **Proven** as the contract of `preset_track` in [`api.rt`](src/api.rt). That the server's router takes the same names and finds the preset there is **tested** by `name_case` on random scopes and names in Rust and wasm32, and by Rattle's interpreter. |
| A batch has the kind, value, labels, window, start and fields that went in. | **Tested** by `kind_case` for each kind with each value, and by `batch_case` for one batch of all, in Rust, wasm32 and the interpreter. `@moq/metrics` encodes that batch to the same bytes. |
| A refused allocation is an error and leaks nothing. | **Tested** in Rust for `preset_track`, `sketch_histogram` and `encode_batch` by refusing allocations in turn. |
| Invalid ML01 frames, v3 queries, v4 batches, non-finite gauges, and invalid histogram bounds fail closed. | **Proven** by the delegated core validators and **tested** by Rust and wasm32 mutation cases. |
| Only named facade functions may allocate or drop heap values. | **Proven** by `specs/Allows.antt`, whose default is `("", no_more)` and whose function entries use `fallible_allocations`. |
| JS frame bytes are owned and remain valid after later calls or memory growth. | **Tested** with `copyBytes`, retained typed-array views, and forced growth in `tests/metrics_sdk.mjs`. |
| Native and wasm32 query, frame, wire, and histogram answers are bit-for-bit equal. | **Tested** by `tests/metrics_sdk.rs` and `tests/metrics_sdk.mjs` against recorded fixtures, including the exact quantile bits. |
<!-- /proven -->

Translation, allocation glue, and JavaScript engine behavior remain tested at
the boundary. The core proofs do not claim those implementation layers.

## Measured browser artifact

With the pinned snek main, `snek js --size` produces a 97,260-byte `index.wasm`,
38,834 bytes after `gzip -9`. The interpreter cases aren't in it.

On an aarch64 Linux host on 2027-01-01, Node.js 24.22.3 decoded the 156-byte
recorded timed-group frame in 9.0 to 10.6 microseconds, as the means of five
runs of 10,000 calls after 1,000 warm-up calls. This measures the generated
facade and its one owned `copyBytes` result, without transport or scheduling
time. `decodeFrame` of `@moq/metrics`, which also makes the views, strings and
folded keys, took 10.3 to 12.2 microseconds.

The contracts of this crate and of `@moq/metrics` ran in Node.js 24.22.3 and
Bun 1.4.5. Headless Chromium 159.0.8154.107 loaded the package over HTTP,
encoded a gauge, and refused a preset named `../q/foo`.

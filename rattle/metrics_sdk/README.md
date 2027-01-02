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
The Rattle facade has no mutable static or thread-local state. JavaScript
reuses a UTF-8 encoder and decoder and an eight-byte scratch view for scalars.

`encode_batch` is the only encoder. It takes samples of every `SeriesKind` of
`metrics_wire`, structured events, labels for the whole batch and labels for
each sample. Floats cross as their IEEE-754 bits. `sketch_histogram` makes the
histogram of a sample from plain values.

`validate_scope` and `validate_metric_name` are the checks of `metrics_core`
and the wire. `query_track`, `authorized_track` and `preset_track` return a
`QueryTrack` with separate `broadcast` and `track` fields. The TypeScript
facade still returns combined names until the client migrates to these fields.

## Proven

<!-- proven -->
| Claim | Evidence |
| --- | --- |
| Facade calls are panic-free and total for every byte string and numeric input. | **Proven** by Rattle for `src` with `#![never_panics]` and `#![total]`. |
| `validate_scope` takes exactly the scopes of `metrics_core`, and `validate_metric_name` exactly the names of up to 256 bytes without control characters. | **Proven** as `accepts` and `checks` of both in [`api.rt`](src/api.rt). |
| A preset has exactly the broadcast `.metrics/<scope>` with a valid scope and track `view/<name>`. | **Proven** as the contract of `preset_track` in [`api.rt`](src/api.rt). That the server's router takes the same names and finds the preset there is **tested** by `name_case` on random scopes and names in Rust and wasm32, and by Rattle's interpreter. |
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

With snek `dcf2993c`, `snek js --size` produces a 97,260-byte `index.wasm`,
38,834 bytes after `gzip -9c index.wasm`. The interpreter cases aren't in it.

On aarch64 Linux on 2027-01-02, Node.js 24.22.3 decoded the 156-byte first
[recorded timed group](../../tests/fixtures/metrics_serve_timed_group.hex)
in a median 9.4 µs (9.1–11.1 µs) for the generated facade including one owned
`copyBytes` result. The full `@moq/metrics` `decodeFrame`, including typed
views, strings and folded keys, took 10.6 µs (9.9–14.3 µs). These are the
median and range of seven run means of 10,000 calls per path after 1,000
warm-up calls, alternating order and checking the returned bytes. They
exclude transport and scheduling.

Headless Chromium 159.0.8154.107 loaded the built package over HTTP, used
both a custom URL and WASM bytes, encoded a gauge, histogram, event and end
marker, and refused a non-finite counter, an oversized gauge and an empty batch.

# `metrics_sdk`

`metrics_sdk` is the single Rattle facade used by `@moq/metrics`. It keeps
query canonicalization, wire-v4 encoding, ML01 validation, timed-group headers,
and exponential-histogram math in the proven cores. Browser callers receive an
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

## Proven

<!-- proven -->
| Claim | Evidence |
| --- | --- |
| Facade calls are panic-free and total for every byte string and numeric input. | **Proven** by Rattle for `src` with `#![never_panics]` and `#![total]`. |
| Invalid ML01 frames, v3 queries, v4 batches, non-finite gauges, and invalid histogram bounds fail closed. | **Proven** by the delegated core validators and **tested** by Rust and wasm32 mutation cases. |
| Only named facade functions may allocate or drop heap values. | **Proven** by `specs/Allows.antt`, whose default is `("", no_more)` and whose function entries use `fallible_allocations`. |
| JS frame bytes are owned and remain valid after later calls or memory growth. | **Tested** with `copyBytes`, retained typed-array views, and forced growth in `tests/metrics_sdk.mjs`. |
| Native and wasm32 query, frame, wire, and histogram answers are bit-for-bit equal. | **Tested** by `tests/metrics_sdk.rs` and `tests/metrics_sdk.mjs` against recorded fixtures, including the exact quantile bits. |
<!-- /proven -->

Translation, allocation glue, and JavaScript engine behavior remain tested at
the boundary. The core proofs do not claim those implementation layers.

## Measured browser artifact

See the [SDK README](../../js/metrics/README.md) for the current WASM size.
The measurements below predate the switch to snek v0.3.0.

On the aarch64 Linux build on 2026-12-31, `snek js --size`
produced an 88,492-byte `index.wasm`, 36,255 bytes after `gzip -9`. A Node.js
24.22.3 run decoded the 156-byte recorded timed-group frame 10,000 times after
1,000 warm-up calls. The mean was 11.98 microseconds per frame. This measures
the generated facade and its one owned `copyBytes` result, without transport
or scheduling time.

The contract ran in Node.js 24.22.3, Bun 1.4.5, and headless Chromium
159.0.8154.107. Chromium exercised the browser `fetch` path for the generated
WASM assets.

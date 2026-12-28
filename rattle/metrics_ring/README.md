# Proven bounded hot ring and cardinality core

`metrics_ring` owns the Tier 1 in-memory window for recent metric samples and
structured-event identities. The `HotRing` handle takes caller-provided seed
keys and hard limits. Every series identity, path prefix, dedup entry, point,
and event is stored in a bounded vector. A seeded tag is used before string
comparison, so a peer cannot choose the fixed hash seed used by an ordinary
map.

Delta ingestion remembers `(emitter_id, batch_id)` before applying a value.
When a scope or path child reaches a configured limit, Delta values go to an
internal `__overflow__` series and retain their exact sum. Cumulative values
are refused at the same boundary and increment `cardinality_dropped` and
`cumulative_dropped`. Cumulative samples with an unknown start, a new start,
or a series that returned after `EndOfSeries` first create a baseline point.
An explicit start change or decrease creates a reset point. `EndOfSeries` is a
separate point kind and marks the series ended immediately.

The point window is a bounded FIFO ring per series with a global byte ceiling.
Point cursors let a block writer ask for records after a flush cursor. Events
are deduplicated by `(emitter_id, seq)` and use the same bounded FIFO policy.

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The Rattle core has no panics or undefined behavior, always terminates, and uses only the declared fallible allocation allowance. | **Proven** by Rattle for the MIR of [the `.rt` sources](src) under [the allocation specification](specs/Allows.antt). |
| Series count, point count, dedup window, event window, and point bytes stay within their configured ceilings for arbitrary calls. | **Proven** by bounded loops and storage checks in the MIR. The generated bindings are tested separately. |
| Seeded identity tags, Delta deduplication, exact Delta overflow sums, cumulative baseline and reset handling, end markers, FIFO wrap behavior, and event deduplication follow the API contract. | **Tested** in [Rust](../../tests/ring.rs) and [Node.js](../../tests/ring.mjs) against generated Rust, WasmGC, and LLVM wasm32 bindings. |
| The generated Rust, WasmGC and wasm32 implementations agree. | **Tested** by the cross-target tests. Translation, allocators, and the JavaScript runtimes are outside the MIR proof. |
<!-- /proven -->

The proof ends at MIR. It does not prove foreign runtimes, generated-code
translation, or network and storage durability. This crate has no foreign
functions, network, filesystem, or billing behavior.

Run `just prove` to reprove the crate and compare its MIR hashes. Run `just
test` to fetch the matching MIR and run the Rust and WebAssembly tests.

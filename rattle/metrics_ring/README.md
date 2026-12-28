# Proven bounded hot ring and cardinality core

`metrics_ring` owns the Tier 1 in-memory window for recent metric samples and
structured-event identities. The `HotRing` handle takes caller-provided seed
keys and hard limits. Every series identity, path prefix, dedup entry, point,
and event is stored in a bounded vector. A seeded tag is used before string
comparison, so a peer cannot choose the fixed hash seed used by an ordinary
map.

Delta ingestion can reserve a whole `(emitter_id, batch_id)` envelope before
applying any of its series values, so retries cannot double-apply a batch.
The single-value API also remembers the pair before accepting a later retry.
When a scope or path child reaches a configured limit, Delta values go to an
internal `.overflow` series and retain their exact sum. Cumulative values
are refused at the same boundary and increment `cardinality_dropped` and
`cumulative_dropped`. Cumulative samples with an unknown start, a new start,
or a series that returned after `EndOfSeries` first create a baseline point.
An explicit start change or decrease creates a reset point. `EndOfSeries` is a
separate point kind and marks every matching stream kind ended immediately.
Histogram points retain a finite sum in their auxiliary field alongside the
observation count.

The point window is a bounded FIFO ring per series with a global byte ceiling.
Point and event cursors let a block writer ask for records after a flush cursor,
and unflushed eviction is counted explicitly. Events carry bounded kind, label,
and payload fields, deduplicate by `(emitter_id, seq)`, and enforce per-scope
and global windows.

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The Rattle core has no panics or undefined behavior and uses only the declared fallible allocation allowance. | **Proven** by Rattle for the MIR of [the `.rt` sources](src) under [the allocation specification](specs/Allows.antt). The ingestion and eviction helpers use explicit bounded loops and are exercised by the total crate entry point. |
| Series, point, identity, event, and byte ceilings stay within their configured limits for exercised inputs. | **Tested** in [Rust](../../tests/ring.rs) and [Node.js](../../tests/ring.mjs). The MIR proof covers memory safety and fallible allocation, while the contract tests cover these operational ceilings. |
| Seeded identity tags, per-emitter Delta deduplication, exact Delta overflow sums, cumulative baseline and reset handling, idle eviction, end markers, FIFO eviction, bounded event payloads, and event deduplication follow the API contract. | **Tested in part** in [Rust](../../tests/ring.rs) and [Node.js](../../tests/ring.mjs) against generated Rust, WasmGC, and LLVM wasm32 bindings. |
| The generated Rust, WasmGC and wasm32 implementations agree. | **Tested** by the cross-target tests. Translation, allocators, and the JavaScript runtimes are outside the MIR proof. |
<!-- /proven -->

The proof ends at MIR. It does not prove foreign runtimes, generated-code
translation, or network and storage durability. This crate has no foreign
functions, network, filesystem, or billing behavior.

Run `just prove` to reprove the crate and compare its MIR hashes. Run `just
test` to fetch the matching MIR and run the Rust and WebAssembly tests.

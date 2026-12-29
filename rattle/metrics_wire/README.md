# Metrics wire core

`metrics_wire` groups live samples by series and carries structured events alongside them. It uses [shared scopes and finite binary64 values](../metrics_core/README.md) and the [sparse exponential histogram](../metrics_sketch/README.md). Version 3 replaces the pre-release v2 format. Readers reject earlier versions.

## Wire format and limits

Counts, lengths, dictionary indices and unsigned integers use unsigned LEB128. Signed integers use zigzag followed by unsigned LEB128. Floats use eight little-endian bytes, preserving signed zero and subnormal bits. Strings have a byte length followed by UTF-8.

1. The header contains `MW01`, the byte `3`, a big-endian 128-bit `run_id` and a `batch_id`.
2. The dictionary contains a count and the strings in first-use order. A [compressed binary trie](src/dictionary.rt) interns strings in one pass. Bit tests advance strictly down the trie. A zero terminator distinguishes a prefix from a longer string because indexed text excludes NUL. Each distinct string uses one leaf and at most one branch. Emission only reads this index and checks equality at the candidate leaf.
3. The group count precedes the groups. A group stores scope and name indices, a label count and sorted key/value index pairs, temporality, a nonzero point count, then timestamp/value pairs. Temporality tag `0` means cumulative with unknown start, `1` carries the start in milliseconds, and `2` carries a nonzero delta window in milliseconds.
4. The first timestamp is absolute. Later timestamps encode the low 64 bits of the difference as a signed integer. Addition wraps on read. Each group starts with fresh timestamp and counter state.
5. The event count precedes events in insertion order. Each event stores sequence number, timestamp, scope and kind indices, labels, and a field count. Field keys use dictionary indices and values are inline strings, including empty strings and control characters.

| Point tag | Payload |
| --- | --- |
| `0` | Absolute unsigned counter at the start of a run or after a decrease |
| `1` | Floating-point counter |
| `2` | Signed integer gauge |
| `3` | Floating-point gauge |
| `4` | Sparse histogram |
| `5` | End of series, no payload |
| `6` | Unsigned increment from the immediately preceding integer counter |

A histogram carries signed scale, capacity per sign, zero threshold, zero count, total count, sum, optional minimum and maximum (presence byte then float if present), then positive and negative runs. Each side starts with a count. Each run contains a signed offset difference from the previous offset (initially zero) and an unsigned count. The shared importer checks that offsets represent reachable buckets and that counts agree.

Version 3 retains both presence bytes. The decoder requires the minimum and maximum to be either both absent or both present, ordered and in the outermost populated buckets. An empty histogram must have no bounds and a zero sum. A negative zero threshold or empty sum becomes positive zero on import.

The decoder rejects truncated and trailing frames, duplicate group keys, invalid references, noncanonical labels, invalid scopes, non-finite values, inconsistent histograms and timestamps before a known cumulative start. The authenticated emitter identity travels outside the frame. The run ID marks one start of the emitter.

Construction bounds counts and individual values. Both codec paths use the same `DecodeBudget` to account for strings, each dictionary reference copied into a record, vectors, points, runs and events. Decoding charges before reserving memory. The budget uses fixed sizes on all targets. It bounds the decoded representation independently of the frame limit.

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

Build a batch with `Batch::new(run_id, batch_id)`, then `push_sample` and `push_event`. A series key is the scope, name, canonical labels and complete temporality, including any start or window. The first occurrence fixes group order. A value-kind change or `EndOfSeries` marker stays in the same point sequence. Interleaved pushes A1, B1, A2 therefore read back as A1, A2, B1. Failed pushes leave the batch unchanged.

Rattle callers can iterate `groups()` and each group's `points`, or borrow `events()`. Rust and WebAssembly expose `group_count` and `group_size`. The flat `sample_*` accessors scan groups in order and return `None` for missing indices or a mismatched value kind. Event access is indexed directly. `sample_histogram` includes `max_buckets`, and the run accessors return one bucket at a time.

`encode` can return `Limit` for a batch over the dictionary, frame or decoded budget. The decoder reconstructs each group once, with no per-point copies of the metadata.

## Proven vs. tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Batch read-only accessors and their lookup helpers perform no heap operations. | **Proven** by the granular `no_more` entries in [Allows.antt](specs/Allows.antt). Frame construction, decoding and pushes retain `fallible_allocations`. |
| The core never panics, always terminates (`#![total]`), and has no undefined behavior for any bytes or calls on a `Batch`. Each allocation can fail without aborting. | **Proven** by Rattle for the MIR of [src](src), with [fallible allocation](specs/Allows.antt) as the only allowance. |
| Scopes, labels, finite values, temporality, histograms, events, and limits are checked where each value is made, and a refused push changes nothing. | **Tested** in [Rust](../../tests/metrics_wire.rs), and in part in [Node.js](../../tests/metrics_wire.mjs). |
| If `batch.encode()` returns bytes, `Batch::decode(&bytes)` returns `Ok(batch)` or `Err(WireError::Allocation)`. Equality includes every group, point, event and float bit pattern. | **Proven** for the public [MIR methods](src/batch.rt). The encoder supplies a [frame witness](specs/Records.antt) including exact dictionary references and charges. The decoder consumes that frame to its end. [The composition](src/cases.rt) applies to an arbitrary batch. |
| Histogram readback consumes the exact encoded bytes for each bounds pair, preserves the suffix and accounts for the run vectors. | **Proven** by the [codec contracts](src/codec.rt) and [paired tag proofs](proofs/Histograms.antt). Rejection of partial, reversed and out-of-bucket pairs is **tested** by the [interpreter cases](mir/cases.txt) replayed in Rust and wasm32. |
| Every truncation of the golden frame is refused. Mutations either fail or yield a batch that round-trips. Boundary and randomized batches exercise exact decoded values and re-encoding. | **Tested** with [interpreter cases](mir/cases.txt) and [Rust](../../tests/metrics_wire.rs), including 4,096 seeded batches, wrapping clocks, resets, interleaving, a full dictionary and both byte limits. The inverse theorem concerns bytes from successful encodes. It makes no claim of canonical input bytes for arbitrary accepted frames. |
| Rust and wasm32 write [the same golden frame](../../tests/metrics_wire.hex) and read identical fields from it. Rust and wasm32 match the same golden frame and seeded-batch digest. The wasm32 contract also checks hostile decoder inputs. | **Tested** in [Rust](../../tests/metrics_wire.rs) and [Node.js](../../tests/metrics_wire.mjs) on the output of `mir2rs` and `snek js`. |
| Without memory, every constructor, push, `encode` and `decode` gives `Allocation`, changes nothing and leaks nothing. | **Tested** by refusing each allocation in turn in [Rust](../../tests/metrics_wire.rs). |
<!-- /proven -->

The proof ends at MIR. Translation, WebAssembly engines, and host allocators are tested, not proven. This crate has no network, storage, TLS, or other foreign-function assumptions.

## Checks

Run `just prove` on Linux to check the committed MIR hashes. Run `just test` to fetch the matching MIR and run the Rust and wasm32 contract tests.

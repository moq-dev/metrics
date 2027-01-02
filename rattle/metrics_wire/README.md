# Metrics wire core

`metrics_wire` groups live samples by series and carries structured events alongside them. It uses [shared scopes and finite binary64 values](../metrics_core/README.md) and the [sparse exponential histogram](../metrics_sketch/README.md). Version 4 replaces the pre-release v2/v3 formats. Readers reject earlier versions.

## Wire format and limits

Counts, lengths, dictionary indices and unsigned integers use unsigned LEB128. Signed integers use zigzag followed by unsigned LEB128. Floats use eight little-endian bytes, preserving signed zero and subnormal bits. Strings have a byte length followed by UTF-8.

1. The header contains `MW01`, the byte `4`, a big-endian non-zero 128-bit `run_id` and a `batch_id`.
2. The dictionary contains a count and the strings in the order in which the groups and then the events first use them. Each string is used, valid as a [shared text](../metrics_core/README.md) of at most 4,096 bytes, and there once. The decoder rejects any other dictionary, so a batch has one. A [compressed binary trie](src/dictionary.rt) interns strings in one pass. Bit tests advance strictly down the trie. A zero terminator distinguishes a prefix from a longer string because indexed text excludes NUL. Each distinct string uses one leaf and at most one branch. The encoder emits each index immediately, appends the dictionary, then rotates it ahead of the body. The decoder sorts borrowed string references to reject duplicates and carries the text validation proof to each use.
3. The group count precedes the groups. A group stores scope and name indices, a label count and sorted key/value index pairs, a typed `SeriesKind`, a nonzero point count, then timestamp/value pairs. Point values omit redundant value-kind tags. Typed groups use a one-byte presence marker, with `0` for `EndOfSeries` and `1` before the payload for the group's kind. The untyped end marker has no payload byte. Cumulative points carry an optional per-point start timestamp, which must not be later than the point timestamp. Gauges have no temporality.
4. The first timestamp is absolute. Later timestamps encode the low 64 bits of the difference as a signed integer. Addition wraps on read. Each group starts with fresh timestamp and counter state.
5. The event count precedes events in insertion order. Each event stores sequence number, timestamp, scope and kind indices, labels, and a field count. Field keys use dictionary indices and values are inline strings, including empty strings. Unicode control characters are rejected.

| `SeriesKind` tag | Meaning |
| --- | --- |
| `0` | Delta integer counter, followed by a nonzero `window_ms` |
| `1` | Delta floating counter, followed by a nonzero `window_ms` |
| `2` | Delta histogram, followed by a nonzero `window_ms` |
| `3` | Cumulative integer counter |
| `4` | Cumulative floating counter |
| `5` | Cumulative histogram |
| `6` | Integer gauge |
| `7` | Floating gauge |
| `8` | Untyped end of series |

A histogram carries signed scale, capacity per sign, zero threshold, zero count, total count, sum, optional minimum and maximum (presence byte then float if present), then positive and negative runs. Each side starts with a count. Each run contains a signed offset difference from the previous offset (initially zero) and an unsigned count. The shared importer checks that offsets represent reachable buckets and that counts agree.

Version 4 retains both presence bytes. The decoder requires the minimum and maximum to be either both absent or both present, ordered and in the outermost populated buckets. An empty histogram must have no bounds and a zero sum. A negative zero float counter, zero threshold or empty sum becomes positive zero on import. Apart from that sign, an accepted frame is the one that `encode` writes for its batch. Gauges keep the sign.

The decoder rejects truncated and trailing frames, duplicate, unused, misordered or invalid dictionary entries, duplicate group keys, overlong varints, invalid references, reserved `__*` peer labels, noncanonical labels and event fields, invalid scopes, non-finite values, negative float counters, inconsistent histograms and timestamps before a known cumulative start. The authenticated emitter identity travels outside the frame. The run ID marks one start of the emitter.

Construction bounds counts and individual values. Both codec paths use the same `DecodeBudget` to account for strings, each dictionary reference copied into a record, vectors, points, runs and events. Before decoding reserves memory for a list, its count has to fit both the list's limit and what is left of the frame, at the fewest bytes that an item can have. Nested lists exclude the minimum bytes for later records and points. The decoder charges 16 bytes per borrowed reference while checking dictionary uniqueness. Each group costs 128 bytes plus a four-byte index. Each point costs 8 bytes for an untyped end, 24 for a gauge, 40 for a counter, or 136 for a histogram. Typed end markers take a full slot. Run storage is charged separately. Earlier v4 readers charged 160 bytes per point and may refuse newly admitted frames near the decoded limit. The budget uses fixed sizes on all targets. It bounds the decoded representation independently of the frame limit.

| Budget | Limit |
| --- | --- |
| Frame bytes / decoded memory budget | `1 MiB` / `2 MiB` |
| Samples / events per batch | `1,024` / `1,024` |
| Dictionary entries | `4,096` |
| Scope length / path segments | `4,096` bytes / `32` |
| Metric name or event kind / field key | `256` bytes |
| Labels per sample or event (key / value) | `64` (`128` / `256` bytes) |
| Fields per event (value) | `64` (`256` bytes) |
| Histogram bucket runs per sign | The histogram's own capacity, up to `160` |

## The `Batch` handle

Build a batch with a non-zero `RunId` and `Batch::new(run_id, batch_id)`, then `push_sample` and `push_event`. A series key is the scope, name, canonical labels and typed `SeriesKind`. Cumulative starts belong to points, so a restart does not split a group. The first occurrence fixes group order. `EndOfSeries` is accepted inside a typed group through `MetricSample::new_typed`, and also has an explicit untyped kind for metadata-less stale markers. `MetricSample::new` only makes the untyped marker, so it rejects one with a start or a delta window. Interleaved pushes A1, B1, A2 therefore read back as A1, A2, B1. Failed pushes leave the batch unchanged.

For many points of one series, `push_series(sample)` accepts the first point and returns the group index, including when the series already exists. Use that index only on the same batch. `push_point(index, timestamp_ms, start_ms, value)` reuses the group's metadata and checks the point. New groups leave all earlier indices valid.

Labels store up to 24 bytes of key and value together inline. Longer pairs share one string allocation. The key length marks the split between the two original UTF-8 strings. The v4 charge stays at 48 bytes per pair plus both string references and their contents. The translated pair occupies 40 bytes on x86-64 and 32 bytes on wasm32.

A second vector indexes groups in circular blocks of 32 entries, the square root of the group limit. Each four-byte entry holds a 16-bit sort key, an 11-bit group number and five bits for the block origin. The sort key adds compact suffixes of the first and last label values, counting a single label once. Without labels it uses the metric name. Each suffix uses the low four bits of the final byte offset and of up to three trailing bytes. Ties compare the entire series key. The builder searches by logical rank. Insertion shifts partial blocks at the ends and moves one entry per whole block between them. Decoding sorts once with every origin at zero and rejects adjacent duplicates. Neither path changes first-use order in the batch.

Rattle callers can iterate `groups()` and each group's `points`, ordered by timestamp with push order preserved for ties, or borrow `events()`. Rust and WebAssembly expose `group_count` and `group_size`. The flat `sample_*` accessors scan groups in order and return `None` for missing indices or a mismatched value kind. Event access is indexed directly. `sample_histogram` includes `max_buckets`, and the run accessors return one bucket at a time.

`encode` can return `Limit` for a batch over the dictionary, frame or decoded budget. The decoder reconstructs each group once, with no per-point copies of the metadata.

## Proven vs. tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Batch read-only accessors and their lookup helpers perform no heap operations. | **Proven** by the granular `no_more` entries in [Allows.antt](specs/Allows.antt). Frame construction, decoding and pushes retain `fallible_allocations`. |
| The core never panics, always terminates (`#![total]`), and has no undefined behavior for any bytes or calls on a `Batch`. Each allocation can fail without aborting. | **Proven** by Rattle for the MIR of [src](src), with [fallible allocation](specs/Allows.antt) as the only allowance. |
| A `RunId` is not zero. `Label` and `Field` texts are valid and within their limits, and so are the name of a sample, group or event. `Labels` has at most 64 pairs and an `Event` at most 64 fields. No sample or group of a batch, decoded or pushed, has a label key in the reserved `__` namespace. | **Proven** by the invariants of [these types](src/model.rt) and the [definition of a peer's labels](specs/Labels.antt), which every function that makes or changes a value has to keep. |
| A failed `Labels::insert`, `Event::push_field`, `Batch::push_sample`, `Batch::push_series`, `Batch::push_point` or `Batch::push_event` leaves its value as it was. | **Proven** by their [postconditions](src/model.rt), also of [the batch](src/batch.rt). |
| An accepted count is within its limit, and that many of the smallest items fit in what is left of the frame. | **Proven** by the [contract of `get_count`](src/codec.rt), which reads every count. That the size it is given is the smallest is **tested** by reading frames of every kind. |
| Label and field keys are unique and in order, values match the kind of their series, and timestamps, windows and temporality are valid. Each rejected frame has the error of the rule that it breaks. | Checked where each value is made, and **tested** in [Rust](../../tests/metrics_wire.rs) and [Node.js](../../tests/metrics_wire.mjs). |
| If `batch.encode()` returns bytes, `Batch::decode(&bytes)` reads back every group, point, event and float bit pattern, modulo allocation refusal. | **Tested** in Rust and wasm32 with exact equality, seeded batches, golden frames, and allocation-failure injection. The guarded helper is a test oracle and does not claim a codec-level MIR inverse theorem. |
| Histogram readback consumes the exact encoded bytes for each bounds pair, preserves the suffix and accounts for the run vectors. | **Tested** by the [interpreter cases](mir/cases.txt) replayed in Rust and wasm32, including partial, reversed and out-of-bucket rejection. |
| Every truncation of the golden frame is refused. Mutations either fail or yield a batch that re-encodes consistently. Boundary and randomized batches exercise exact decoded values and re-encoding. | **Tested** with [interpreter cases](mir/cases.txt) and [Rust](../../tests/metrics_wire.rs), including 4,096 seeded batches, wrapping clocks, resets, interleaving, a full dictionary and both byte limits. Every accepted mutation has to be the frame that its batch encodes to, up to the sign of a zero, and none of these frames may take over 68 times its bytes in memory. Others can take more, as a dictionary string is copied for each use, and `DecodeBudget` bounds them all. |
| Rust and wasm32 write [the same golden frame](../../tests/metrics_wire.hex) and read identical fields from it. Rust and wasm32 match the same golden frame and seeded-batch digest. The wasm32 contract also checks hostile decoder inputs. | **Tested** in [Rust](../../tests/metrics_wire.rs) and [Node.js](../../tests/metrics_wire.mjs) on the output of `mir2rs` and `snek js`. |
| Without memory, every constructor, push, `encode` and `decode` gives `Allocation`, changes nothing and leaks nothing. Malformed values are still `Invalid`. | **Tested** by refusing each allocation in turn in [Rust](../../tests/metrics_wire.rs). |
<!-- /proven -->

The proof ends at MIR. Translation, WebAssembly engines, and host allocators are tested, not proven. This crate has no network, storage, TLS, or other foreign-function assumptions.

## Checks

Run `just prove` on Linux to check the committed MIR hashes. Run `just test` to fetch the matching MIR and run the Rust and wasm32 contract tests.

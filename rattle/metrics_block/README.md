# Metrics block core

`metrics_block` writes and reads the immutable blocks that metrics and events rest in once they leave memory. A block is one byte string for a local disk or an object store. Its footer says where everything is, so a query reads the footer, picks chunks without decoding any, and fetches only their pages.

It uses the [shared scopes, time ranges, finite values and `DataQuality`](../metrics_core/README.md) and the [sparse exponential histogram](../metrics_sketch/README.md). It does no I/O and doesn't compress: [a small zstd binding](ffi/zstd.rs) sits outside the proven core.

## Writing and reading

1. Give `BlockBuilder` every `Series`, `Event` and quality mark, in any order. Scopes are a parsed `metrics_core::Scope`, or `None` for the root. `build` sorts them, names their text by a dictionary and refuses what no reader would take.
2. For `Codec::Raw`, `Draft::seal` makes the block. For `Codec::Zstd`, compress each `Draft::page` and give them all to `Draft::seal_stored`.
3. To read, fetch the last bytes of a block. `Trailer::read` takes 40 of them. Check its hash against the object name and bound its footer length before requesting more bytes. `Index::open(tail, total)` authenticates the footer and checks that the page lengths, footer and trailer exactly fill the object.
4. `Index::select` answers a `ScopeSelector`, class, metric, labels and half-open `TimeRange` from the footer, and `Index::place` says which page has a chunk. `Index::select_events` uses the same typed scope and range boundary to pick pages that may have events. `None` selects every scope, including root overflow. `Index::extent` says which bytes a page is.
5. Check the bytes with `Page::holds`, or let `Index::stored` cut them out of a whole block and check them. Decompress them to exactly `Page::raw_len` bytes, then call `Index::chunks` or `Index::events`.

`verify` checks both magic words, the directory and every stored page. `Index::verify_body` and `verify_pages_body` perform the same whole-block verification against an already-opened directory without re-decoding the footer. A suffix alone cannot check the leading magic or unread pages. The name must come from a trusted listing. SHA-256 binds the contents to that name but does not identify the writer.

For pre-sorted callers such as compaction, `merge_dictionaries` merges sorted input dictionaries upfront and `BlockWriter` streams canonical events and chunks immediately into `PendingPage` / `SealedPage` batches without buffering the whole uncompressed block or re-sorting. `parse_chunks` decodes raw chunk page bytes independently before `Index::check_chunks` validates them against directory headers.

## Format

| Part | Bytes |
| --- | --- |
| Magic | `MB04` |
| Pages | Those of events, then those of chunks (granules), one after another, each compressed apart from the rest |
| Footer | Described below, never compressed |
| Trailer | Footer length (`u32`, little-endian), 32 bytes of `SHA-256(MB04 || footer || footer_len)`, `MB04` |

Unsigned integers are LEB128 varints, as in `metrics_core::varint`, and signed ones are zigzag varints. A `u128` is its high and its low half. Tags and `bool`s take a byte. A number that takes more bytes than it needs is refused. Each list starts with its length. Text is UTF-8 without control characters, by `metrics_core::valid_text`.

**Upgrade.** The first flush with write ordinals is a one-way upgrade. Older readers reject the new MB04 tags as unsupported. This reader still accepts all four resolution tags. Tags 1 and 2 are minutes and hours. Tag 3 denotes raw data followed by two unsigned varints, the first write ordinal and the difference from first to last inclusive. The first must be positive and the addition must fit in 64 bits. Tag 0 is legacy raw data with no span. Only readers accept that form. The encoded directory includes the span before page compression, so its full size counts toward footer admission.

**The footer** has these in order:

1. Resolution and write span, codec (`Raw`, `Zstd`), the half-open time range, cursor spans `(ring_epoch, min_cursor, max_cursor)`, and the sorted hashes of imported batches and of replaced blocks (32 bytes each).
2. The dictionary: every scope, metric, label key, label value, event kind and field key, strictly ascending. So ids compare as their text does, and all scopes below a scope are one range of ids, which `Index::select` and `Index::select_events` look up instead of comparing the text of each chunk.
3. The `DataQuality` of each scope that has more than exact data.
4. A header for each chunk: scope, overflow class, metric, sorted labels, kind, first and last timestamp, and number of samples. They are in the order of these fields.
5. A posting for each label: which chunks have it, as runs of `(start, length)`.
6. What each page of events has: first and last scope, and the half-open time range.
7. For each page: number of items, stored length, raw length, and 32 bytes of SHA-256 of the stored bytes. The lengths add up to where each page starts.

The reader builds directories for page byte offsets and first chunk numbers. Looking up an extent or a granule takes constant time. Locating a chunk by number uses binary search. A third list records chunks with overflow or folded labels. None of these directories is serialized. Cache and query admission charge all three, spare vector capacity and nested string, label and run allocations. Both targets use the larger 64-bit MIR layout for slots containing pointers.

A label is a key, a value and whether overflow folded the value. So a folded value differs from a literal `__other__`.

**Every scope is one that `metrics_core::Scope` takes**, in headers, quality marks and pages of events alike. The one other text is the empty one, which is the root. Only chunks that overflow folded (`OverflowDetail`, `OverflowCatchAll`) and quality marks may be of the root. Exact chunks and events never are.

**Selectors** find these of a prefix. No selector finds the root, which only a query without one reads:

| Kind | Exact chunks and events | Chunks that overflowed |
| --- | --- | --- |
| `Exact` | Of the prefix itself | None |
| `Direct` | One segment below the prefix | Of the prefix itself |
| `Recursive` | Of the prefix and all below it | Of the prefix and all below it |
| `Overflow` | None | Of the prefix itself |

**What a block came from** is all or nothing. Its cursor spans and import hashes say that everything from those sources is in it, at its resolution. Its replaced blocks are those whose content it took over, so a reader that sees both skips them.

**A chunk** has its kind, timestamps, starts, resets, values, ends of series, and the latest running total of a cumulative series:

| Column | Coding |
| --- | --- |
| Timestamps, ends | How much the distance to the last one changed. They rise strictly |
| Starts of increases, absent for gauges | `0` the same as the last, `1` unknown, `2` and a time, `3` and the distance to the last start |
| Resets of a cumulative series | How often its source started over in each sample. The list is empty if it never did |
| Integer counters, counts of events | The increase |
| Integer gauges | The difference from the last |
| Floats that are whole numbers of 10<sup>-n</sup>, up to 9 decimals | `n`, then the units like integers |
| Any other finite floats | XOR with the last one's bits: the count of zeros below the change and one, then the change without them. `0` if nothing changed |
| Histograms | Every field of `ExpHistogram`, whose bucket offsets are differences |
| Rollups of a gauge | The last value like a gauge of its type, the least and the greatest by their difference from that, the sum, the count, the difference to the last time and the signed, wrapping difference to the last write ordinal, both from the preceding bucket and initially zero. The sum of integers has 128 bits and lies between the minimum and maximum multiplied by the count. Floats go by the XOR |

`Values::reals` and `Values::positives` pick the decimal form only if every value comes back bit for bit. `Values::rounded` is the one lossy choice, and rounds half units away from zero. Already integral units are unchanged.

**A rollup** has one sample for each bucket of a minute or an hour, stamped with the bucket's last millisecond. A counter or histogram has the same kind as the raw series, a gauge is a `GaugeIntRollup` or `GaugeFloatRollup`, and events are counted by an `EventCount` series named after their kind. The last value must lie between the extrema. A zero count requires a zero sum and carries a correction of a previously counted instant. Writers use value tags 9 and 10 for integer and real gauge rollups. Readers also accept tags 7 and 8 and give those last values ordinal zero.

**A page of events** has columns of scope, kind, timestamp, emitter id, run (never zero), sequence number, labels, and sorted fields. Emitter ids are `u64`s, coded like sequence numbers by the difference from the last.

## Limits

| What | Limit |
| --- | --- |
| A page, raw or stored | 64 MiB |
| Each list, and the dictionary | 2<sup>32</sup> - 1 items |
| Footer | 2<sup>32</sup> − 1 bytes on wire, 64 MiB in the store |

A block has no secrets from whoever can write one, so take only blocks from your own store. The reader reserves the declared list length. It skips that reservation when the remaining input has less than one byte per item or cannot cover the slots at 35 bytes per input byte (a 280-byte chunk takes at least eight bytes on disk). It then grows the list as it reads items. Limit the footer length that you fetch and how many pages you decode at once to limit memory.

The builder ends a page before what it holds could pass 64 MiB, so only a single chunk or event over that is refused.

`BlockBuilder::build` refuses all that a reader would: a block whose `TimeRange` is live, an exact series of the root, an event whose run is zero, two chunks of one series that overlap in time, repeated label or field keys, timestamps that don't rise, control characters, and samples or events outside the block's time range.

## Size and speed

For 1,440 minute buckets of a drifting integer gauge flushed once a minute, `just bench-block` measured 17,302 bytes before write ordinals and 21,625 bytes with them. At zstd level 3 the page grew from 3,187 to 3,273 bytes, an extra 86 bytes (2.7%).

The measurements below predate MB04. See [cold reads](../metrics_store/README.md#cold-read-measurements) for the new format. `just bench-block` measured this on an x86-64 server that also had other work, with zstd at level 3. The target is at most 2 bytes a sample for steady counters and gauges. All sizes include the footer.

| Series | 1 s for an hour | With 5 ms jitter |
| --- | --- | --- |
| A counter near 1,000/s | 0.95 | 1.73 |
| A counter that mostly rests | 0.05 | 0.73 |
| A float counter in milliseconds | 0.92 | 1.68 |
| An integer gauge that drifts | 0.46 | 1.14 |
| A memory gauge in 4 KiB pages | 0.46 | 1.16 |
| A float gauge of two decimals | 0.61 | 1.28 |
| A float gauge that rests | 0.02 | 0.66 |
| A noisy float gauge of all 53 bits | 6.46 | 7.38 |

| Mix of all eight | Bytes a sample | Footer | Open | Scan, on one core | Select a label |
| --- | --- | --- | --- | --- | --- |
| 800 series, 1 s for an hour | 1.24 | 0.7% | 0.1 ms | 95 M samples/s | 1 µs |
| The same with 5 ms jitter | 1.97 | 0.5% | 0.1 ms | 82 M samples/s | 1 µs |
| 40,000 series of short broadcasts, 10 s for ten minutes | 1.94 | 22.3% | 3.9 ms | 76 M samples/s | 39 µs |

**Floats aren't packed by the bit** as Gorilla does. Whole bytes repeat where the values do, which zstd then folds: for the gauge of two decimals, Gorilla's bits take 2.55 bytes a value after zstd, and whole bytes 1.77. Noise takes 6.39 and 6.43.

## Proven vs. tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Nothing here panics, runs forever or has undefined behavior, for any bytes and any calls. No failed allocation aborts. | **Proven** by Rattle for the MIR of [src](src). [Allows.antt](specs/Allows.antt) allows nothing but fallible allocations, and those only where a block is written, read or built. |
| A successful open authenticates the directory against its trailer. A successful whole-block check also matches every page length and SHA-256 digest. | **Proven** by [`opened`, `intact` and `holds`](specs/Block.antt). Collision resistance is an assumption. |
| If `Index::seal` gives a block, `Index::open` gives back the same footer from the whole block, `verify` gives its hash, and each page's extent holds the bytes that went in. | **Proven**: [`Sealed`](specs/Block.antt) and the contract of [`seal`](src/block.rt). `open` may instead run out of memory. |
| If `encode_chunks` gives a page, `decode_chunks` gives back the same chunks or runs out of memory. The same goes for events. | **Proven** by the contracts in [page.rt](src/page.rt), and as one statement by `reread` and `reopened` in [cases.rt](src/cases.rt). Equality includes every bit of every float. |
| `Index::open`, `Index::chunks`, `Index::events` and `verify` accept exactly the bytes that the format describes, and otherwise fail. | **Proven** against [the format as a parser](specs/Format.antt), which the writer and the reader share. That the format is the one described above is **tested** by an [independent decoder](../../tests/metrics_block.rs) of a counter's page. |
| An accepted footer has its lists in order, its ids inside the dictionary, its chunks and event pages inside the time range, and as many chunks as its granules say. Chunks of a series never overlap. Event page scopes never go backwards. Pages have positive item counts, and raw lengths agree with stored lengths for the raw codec. Its scopes are valid, and only what overflowed and quality marks may be of the root. | **Proven** by [`valid_index`](specs/Index.antt) and the formats of its columns. |
| Accepted columns use canonical start transitions, XOR changes and run repeats. Integer rollup sums respect their extrema and a latest total cannot start after its timestamp. | **Proven** by [Columns.antt](specs/Columns.antt) and [Chunk.antt](specs/Chunk.antt). The decoders are also **tested** against forged pages with repaired hashes. |
| The page directories hold the prefix sums of stored lengths and granule sizes. The uncertainty list records every overflow or folded header. A wire page list cannot overflow a 64-bit offset. | **Proven** by the [Index invariants](src/index.rt). Chunk lookup and decoded heap accounting are **tested** against a scan, live native allocations and matching wasm32 charges. |
| An accepted page of events has only valid scopes, and no run that is zero. | **Proven** by the [format of its columns](specs/Event.antt) and the contracts in [page.rt](src/page.rt). That invalid ones are refused is also **tested** in Rust, and at the builder in wasm32. |
| `crc32c` and `sha256` compute their mathematical definitions. | **Proven** against [Digest.antt](specs/Digest.antt), without foreign code. That these are the published functions is **tested** by the vectors of RFC 3720 and FIPS 180-4. |
| `StoredHistogram` gives back the histogram it was made of. | **Proven** for any histogram that `metrics_sketch` can import, unless memory runs out. |
| `BlockBuilder` puts everything into the block that it was given, in order. | That it sorts is **proven**. Cross-page event key uniqueness is **tested** with different page budgets, and the remaining behavior with 400 random blocks, half of them compressed. |
| `Index::select` finds the chunks that a scan of the headers would, and `Index::select_events` misses no page that has a wanted event. | **Tested** with random queries of all four kinds of selector and of none, on blocks with escaped slashes and a root that overflowed, against a scan that shares no code with the crate. A forged posting cannot add a chunk without the matching label. Missing postings can still omit results. |
| Decimal floats come back bit for bit. | **Tested** with 80,000 values. The code compares the bits of each before it picks this form. |
| Every cut and every flipped bit of a block is refused, and a hostile footer or page behind valid hashes does no harm. | The harm is **proven** absent. The refusals are **tested** on [one block](src/cases.rt), as is reading on after 30,000 changed footers and changed pages. |
| Rust and wasm32 write the same block and read the same values from it, and the interpreter agrees. | **Tested** by the [recorded cases](mir/cases.txt) and both contract suites, in [Rust](../../tests/metrics_block.rs) and [Node.js](../../tests/metrics_block.mjs). |
| zstd gives back what it compressed, stays inside its buffers and never yields more than a page's raw length. | **Assumed** of libzstd, and **tested**. The native binding refuses oversized output, empty input and frames without the exact advertised size before allocating. A wrong page is an error or wrong samples, but no unsafety of the proven core. |
| Without memory, the builder and every reader give `Allocation`, change nothing and leak nothing. | **Tested** by refusing each allocation in turn in [Rust](../../tests/metrics_block.rs). |
| Mutated footers and pages fail, or read as values that build a block which reads the same. Rust and wasm32 agree on each. | **Tested** by seeded mutations in [Rust](../../tests/metrics_block.rs), whose answers [Node.js](../../tests/metrics_block.mjs) repeats. |
<!-- /proven -->

The proof ends at MIR. Translation by `mir2rs` and `snek js`, `rustc`, WebAssembly engines and the allocator are tested, not proven.

## Checks

`just prove` checks the committed MIR hashes on Linux. `just test-crate metrics_block metrics_block --include-tests` runs the Rust and wasm32 contract tests, and `just bench-block` the measurements above.

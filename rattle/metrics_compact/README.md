# Metrics compaction core

`metrics_compact` decides which [blocks](../metrics_block/README.md) to merge, roll up and let go of, and builds the new ones. It works in memory: its caller lists, reads, compresses, writes and deletes blocks, and tells the time.

## Compacting

1. Read the footer of every visible block of the store or of one partition with `BlockInfo::of`, and give them all to `Catalog::new`. It leaves out what another block replaced.
2. `Catalog::plan_rollup` picks the oldest blocks that the `1m` or `1h` tier still lacks, as soon as the first of their buckets has closed. Each batch takes inputs starting in one output time partition so a clock jump cannot join distant partitions into one expiry span. Call it for `1m`, then for `1h`, until there is nothing left. `Catalog::stranded` names blocks that it passes over for good, which is worth an alarm.
3. `Catalog::plan_merges` picks blocks of one tier, one time partition (an hour of raw blocks, a day of minutes, 30 days of hours) and about one size.
4. `Catalog::job` checks a task, whoever made it. `Merger::new` takes the job and the footers of `Job::blocks`, in that order, `wants` names the next page, `supply` takes it decompressed, and `finish` gives a `Draft` to compress and seal. It gives `Ok(None)` when the tier has everything already. Such a merge asks for no page.
5. Write the block. Readers skip what it `replaces` from then on, and the next merge carries on the hashes of those that are still there.
6. `prune` names the blocks that may be deleted, given a `Policy`, the time and the blocks that readers hold. Delete no others, not even replaced ones, as a reader may still hold them.

Run one compactor for each store. The plans of two could cover the same blocks in different ways.

**A store that is split needs a catalog for each part.** One flush of a ring may be written as a block for each tenant, and all of those name the same cursors. In one catalog they would pass for one flush that came many times. So give `Catalog::new` and `prune` the blocks of one part at a time.

## What counts once

**Whole blocks count by their sources.** A footer names the cursors of each ring and the imported batches that a block has all of. `Merger` takes the greatest blocks, leaves out those that the others or the rollup tier cover, and refuses the job as `Partial` if a block shares only some of its sources. So a flush that is sent again has to have the same cursors as before. If it has more, `Merger` takes it for both until either is rolled up. After that the larger one is stranded: no rollup can take it, and `prune` drops it in the end. A gap between cursors stays a gap, and what fills it later is still taken.

**Then samples of one series and time are put together by their kind:**

| Kind | In a merge | In a bucket of `1m` or `1h` |
| --- | --- | --- |
| Counters and histograms | Increases and resets add up. The newest start stays | The same |
| Gauges | The last written wins | Least, greatest, sum, count and the last with its time |
| Events | One for each scope, emitter, run and sequence number, whatever its time | How many there were for each scope, kind and set of labels, as `EventCount` |
| Latest totals of cumulative series | The one that was sampled last, then the one that started last | The same |
| Ends of series, quality marks | Every one, each for its own series or scope | The same |

A count or floating-point sum that exceeds its range saturates and marks its scope as `CARDINALITY_SHED`. When an integer gauge count saturates, the writer bounds its sum by the extrema times that count after the reduction. This keeps the degraded bucket readable.

**Which gauge was written last** goes by the greatest write ordinal at each instant. A raw sample takes the last ordinal of its block. Each rollup keeps the maximum of `(sample time, ordinal, value)` for its last sample. An equal ordinal within a raw block keeps the later push. Across blocks with the same ordinal, hash orders the inputs. Ordinals belong to one writer and object prefix.

**Late data** becomes a small rollup of its own. Covered raw sources tell the merger which events and gauge instants were counted. A newer gauge for a known instant contributes its last value and ordinal with zero count and sum. An older one contributes nothing. After the raw blocks expire, another sample can add to the count again. Only the last value is exact after corrections. Counter and histogram increases still add by provenance.

**A block waits for the next tier to have it.** Otherwise it might be merged with one that is rolled up, and could be neither rolled up nor left out. A batch normally waits for `fanout` inputs. When the next eligible input would exceed the byte limit, a batch of two or more can merge immediately. The largest input must be smaller than `fanout` times the smallest. Minute and hour blocks are grouped by size from the smallest up, skipping shared sources.

**Raw merges preserve write order.** Sort raw blocks by first ordinal and keep a run per hour of start time. The inputs must have disjoint, increasing spans. Their replacement covers both their time range and their write range. It must be separate from every other live raw block in time or in write order. Otherwise the replacement could move an earlier sample past an intervening correction. A prefix maximum of last ordinals bounds the search backward. First ordinals bound it forward. The planner checks every growing run, including prefixes a host can request after a size refusal. `Catalog::job` checks the final task independently. Restarts, imports and mixed sources follow the same rule.

**Legacy data** ranks before numbered writes. The old comparison uses each source's latest end, source identity and cursor among the selected legacy blocks. When rolling up a legacy correction, the ranks of the rollups covering known sources decide whether the correction wins. Unnumbered raw blocks can roll up and expire but cannot join raw merges. Old rollups still break ties at one instant by value. This cannot repair corrections already lost.

## The first block of a series

`Samples` takes the raw samples of one series in any order and gives a `Chunk`. What shares an instant is put together by the rules above, so whoever writes the first block can't disagree with a later merge.

## Retention

`Retention::new` takes how long memory and each tier keep data, and refuses windows that get shorter from a finer to a coarser tier. `Policy::set` takes a validated `metrics_core::Scope` and gives that scope and all below it their own retention. A block that scopes share stays for whichever keeps it longest.

A block stays while leased or while any block it replaces is visible. Otherwise it can go if another visible block replaced it. An unreplaced block stays until a newer one of its tier exists and its own window expires. A zero window allows immediate expiry under these rules.

- A backfill that is older than the `1m` window stays raw until the `1h` tier has it. If the `1h` tier would have dropped it as well, it goes without a rollup.
- A raw block normally waits for the minute tier, and a minute block for the hour tier. A partial overlap with the completed rollups strands a block. It can expire on its own schedule even when the hours are kept forever.
- A minute rollup covered by the hours stays while a raw block that can still be rolled up shares its sources. A stranded raw block cannot pin that minute. Hours stay while any finer block shares their sources.

## Proven vs. tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Nothing here panics, runs forever or has undefined behavior, for any blocks, pages and calls. No failed allocation aborts. | **Proven** by Rattle for the MIR of [src](src). [Allows.antt](specs/Allows.antt) allows nothing but fallible allocations. |
| No cursor or batch is merged twice, or merged into a tier that has it. All that an input has is in the merge or in the tier. | **Proven** for any plan by the contract of [`checked`](src/choose.rt), which `Merger::new` runs on every job. |
| The union of sources has exactly the cursors that either has, so no gap is filled. | **Proven** by [`union` and `joined`](src/provenance.rt). |
| However points are put into buckets, any choice of buckets counts what its points counted: increases, resets, samples of a gauge and entries of a histogram. The buckets rise in time, one point each. | **Proven** by [`gather` and `fuse`](src/points.rt) for any order of the points, unless a sum didn't fit, which they report. It covers same-millisecond increases and late blocks, and hours made of minutes by [`stamp-twice`](proofs/Rollup.antt). Sums of floats round. |
| Rollups of integer gauges merge in any order and grouping. | **Proven** in [Rollup.antt](proofs/Rollup.antt), where the sums fit 128 bits, as those of fewer than 2<sup>64</sup> samples do. Writing a readable, quality-marked bucket after count saturation is **tested** in [Rust](../../tests/metrics_compact.rs). |
| An event is dropped only for another with the same identity, or because a rollup has it. | **Proven** by [`firsts`](src/happen.rt). That no two of one identity stay is **tested**. |
| The overlap scan matches its inputs in order and rejects every other row intersecting the replacement in both dimensions. Replacing the inputs of a pairwise separate list keeps it pairwise separate. | **Proven** by [`raw_clear`](src/plan.rt) against [Plan.antt](specs/Plan.antt) and [`replacement-apart`](proofs/Plan.antt). Search bounds, run construction and gauge values across reads, rollups and expiry are **tested** against independent scans in [Rust](../../tests/metrics_compact.rs) and a [last-write model](../../tests/metrics_store/range.rs). |
| A merge names each of its inputs in `replaces`. | **Proven** by [`Catalog::job`](src/plan.rt). That it carries on what they replaced is **tested** with simulated crashes. |
| `prune` never names a leased block. It never removes a replacement while one of its inputs is visible. A deletion requires a visible replacement or expiry under a configured window for that tier, before its newest block. | **Proven** by [`MayGo`](specs/Retain.antt). Scope selection, coverage and stranding are **tested** against the rules above on synthetic listings and 60 random stores. |
| Given the ordered deletion indices, the surviving sources for a tier are exactly those of remaining blocks at that resolution or finer. A successful loss decision returns a span exactly when an eligible block lacks a surviving source. The span has the block’s exact bounds. | **Proven** by [`surviving` and `Survivors::loss`](src/retain.rt) against [the ordered walk](specs/Retain.antt) and a [missing cursor between verified neighbors](proofs/Provenance.antt). The store applies them to the result of `prune`. |
| `Retention` never has a coarser tier with a shorter window. | **Proven** by its type. |
| The blocks that come out say what the ones that went in said. | **Tested**: 160 random histories of restarts, gaps, late, repeated and imported flushes, bursts and crashes give the same samples in all three tiers as [a scan of every flush](../../tests/metrics_compact.rs). |
| Merge batches respect the byte cap and skip overlapping owners. Covered raw copies suppress repeated events and allow corrections without counting an instant twice. | **Tested** by the planner and rollup regressions in [Rust](../../tests/metrics_compact.rs) and planner cases in [wasm32](../../tests/metrics_compact.mjs). |
| `Samples` rejects inconsistent start times and resets before mutation, and merges equal instants in time order. | **Tested** directly, including allocation refusal during push, end and chunk construction. |
| Plans keep the number of blocks and rewrites low. | **Tested**: 256 steady flushes in one epoch leave at most 18 blocks in all three tiers at any time, and total raw rewrites are less than 3 times the input bytes. Both 32 single-flush epochs and interleaved imports yield 16 pair merges with fanout two. |
| Pruning between compactions costs the `1h` tier nothing. | **Tested**: 80 random histories are compacted and pruned in turn, and the hours still agree with a scan of every flush. |
| Without memory, every call gives `Allocation` and leaks nothing. | **Tested** by refusing each allocation of a plan, a merge, a rollup and a pruning in turn in [Rust](../../tests/metrics_compact.rs). |
| A mutated page ends the merge, or gives a block that reads. Rust and wasm32 agree on each. | **Tested** by seeded mutations in [Rust](../../tests/metrics_compact.rs), whose answers [Node.js](../../tests/metrics_compact.mjs) repeats. |
| Rust and wasm32 write the same blocks, and the interpreter agrees. | **Tested** by the [recorded cases](mir/cases.txt) and both contract suites, in [Rust](../../tests/metrics_compact.rs) and [Node.js](../../tests/metrics_compact.mjs). |
| A merge with nothing new asks for no page and gives `Ok(None)`. | **Tested** by the Rust and wasm32 contract suites. |
| What the root overflowed into is merged and rolled up like any other series, and keeps its quality. | **Tested** in [Rust](../../tests/metrics_compact.rs), also by the random histories above. |
<!-- /proven -->

The proof ends at MIR. Translation by `mir2rs` and `snek js`, `rustc`, WebAssembly engines and the allocator are tested, not proven.

## Memory

A binary min-heap picks the next series in input order on ties using merged dictionary ids. Building it takes linear time in the number of heads, and advancing one head takes logarithmically many comparisons. Input dictionaries are merged upfront (`O(D log K)`), and `BlockWriter` streams finished event and granule pages immediately for compression without buffering the whole uncompressed block. `Limits::new` bounds how many blocks and stored bytes a job merges, except that a rollup always takes at least one block. It doesn't bound the raw blocks of the same time that a `1m` rollup reads to find repeats. Those are all that overlap its inputs, and each costs a page and its events.

## Checks

`just prove` checks the committed MIR hashes on Linux. `just test-crate metrics_compact metrics_compact --include-tests` runs the Rust and wasm32 contract tests.

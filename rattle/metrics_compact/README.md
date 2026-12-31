# Metrics compaction core

`metrics_compact` decides which [blocks](../metrics_block/README.md) to merge, roll up and let go of, and builds the new ones. It works in memory: its caller lists, reads, compresses, writes and deletes blocks, and tells the time.

## Compacting

1. Read the footer of every visible block of the store or of one partition with `BlockInfo::of`, and give them all to `Catalog::new`. It leaves out what another block replaced.
2. `Catalog::plan_rollup` picks the oldest blocks that the `1m` or `1h` tier still lacks, as soon as the first of their buckets has closed. Call it for `1m`, then for `1h`, until there is nothing left. `Catalog::stranded` names blocks that it passes over for good, which is worth an alarm.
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

A sum that passes its type stays at the greatest value, and marks its scope as `CARDINALITY_SHED`.

**Which gauge was written last** goes by the cursors within one ring. Between rings, restarts and batches it goes by how far each got in time. A merged block counts as written with the last of its flushes, so between blocks that were each merged from flushes far apart this is only close.

**Late data** becomes a small rollup of its own. A bucket may be in many blocks, and a reader adds them up like a merge does. Counters can't repeat, as their sources differ. Late gauges and events are compared with the raw blocks of the same time that are rolled up already, and repeats are dropped. So once a gauge is rolled up, another value for the same time is ignored. After those raw blocks are gone, everything late is added.

**A block is merged once the next tier has it.** Otherwise it might be merged with one that is rolled up, and could be neither rolled up nor left out. A flush that came twice is in no merge, and goes with the retention of its tier.

## The first block of a series

`Samples` takes the raw samples of one series in any order and gives a `Chunk`. What shares an instant is put together by the rules above, so whoever writes the first block can't disagree with a later merge.

## Retention

`Retention::new` takes how long memory and each tier keep data, and refuses windows that get shorter from a finer to a coarser tier. `Policy::set` takes a validated `metrics_core::Scope` and gives that scope and all below it their own retention. A block that scopes share stays for whichever keeps it longest.

A block may go once a visible one replaced it, or once it ended a window ago and the next tier has all of it. It stays while it is leased, while it is the newest of its tier, and while a block that it replaces is still visible.

- A backfill that is older than the `1m` window stays raw until the `1h` tier has it. If the `1h` tier would have dropped it as well, it goes without a rollup.
- A rollup stays while a finer block has any of its sources. Otherwise that block would be rolled up twice.

## Proven vs. tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Nothing here panics, runs forever or has undefined behavior, for any blocks, pages and calls. No failed allocation aborts. | **Proven** by Rattle for the MIR of [src](src). [Allows.antt](specs/Allows.antt) allows nothing but fallible allocations. |
| No cursor or batch is merged twice, or merged into a tier that has it. All that an input has is in the merge or in the tier. | **Proven** for any plan by the contract of [`checked`](src/choose.rt), which `Merger::new` runs on every job. |
| The union of sources has exactly the cursors that either has, so no gap is filled. | **Proven** by [`union` and `joined`](src/provenance.rt). |
| However points are put into buckets, any choice of buckets counts what its points counted: increases, resets, samples of a gauge and entries of a histogram. The buckets rise in time, one point each. | **Proven** by [`gather` and `fuse`](src/points.rt) for any order of the points, unless a sum didn't fit, which they report. It covers same-millisecond increases and late blocks, and hours made of minutes by [`stamp-twice`](proofs/Rollup.antt). Sums of floats round. |
| Rollups of integer gauges merge in any order and grouping. | **Proven** in [Rollup.antt](proofs/Rollup.antt), where the sums fit 128 bits, as those of fewer than 2<sup>64</sup> samples do. For the others it is **tested**. |
| An event is dropped only for another with the same identity, or because a rollup has it. | **Proven** by [`firsts`](src/happen.rt). That no two of one identity stay is **tested**. |
| A merge names each of its inputs in `replaces`. | **Proven** by [`Catalog::job`](src/plan.rt). That it carries on what they replaced is **tested** with simulated crashes. |
| `prune` never names a leased block. It names only blocks that a visible one replaced, or that ended a window ago and before the newest of their tier. | **Proven** by [`MayGo`](specs/Retain.antt). Which window that is, and that the next tier has the data, is **tested** against the rules above on 60 random stores. |
| `Retention` never has a coarser tier with a shorter window. | **Proven** by its type. |
| The blocks that come out say what the ones that went in said. | **Tested**: 160 random histories of restarts, gaps, late, repeated and imported flushes, bursts and crashes give the same samples in all three tiers as [a scan of every flush](../../tests/metrics_compact.rs). |
| Plans keep the number of blocks and rewrites low. | **Tested**: 256 flushes leave at most 18 blocks in all three tiers at any time, and each raw byte is rewritten less than 3 times. The heuristic has no proof, as a poor plan costs time but no data. |
| Pruning between compactions costs the `1h` tier nothing. | **Tested**: 80 random histories are compacted and pruned in turn, and the hours still agree with a scan of every flush. |
| Without memory, every call gives `Allocation` and leaks nothing. | **Tested** by refusing each allocation of a plan, a merge, a rollup and a pruning in turn in [Rust](../../tests/metrics_compact.rs). |
| A mutated page ends the merge, or gives a block that reads. Rust and wasm32 agree on each. | **Tested** by seeded mutations in [Rust](../../tests/metrics_compact.rs), whose answers [Node.js](../../tests/metrics_compact.mjs) repeats. |
| Rust and wasm32 write the same blocks, and the interpreter agrees. | **Tested** by the [recorded cases](mir/cases.txt) and both contract suites, in [Rust](../../tests/metrics_compact.rs) and [Node.js](../../tests/metrics_compact.mjs). |
| A merge with nothing new asks for no page and gives `Ok(None)`. | **Tested** by the Rust and wasm32 contract suites. |
| What the root overflowed into is merged and rolled up like any other series, and keeps its quality. | **Tested** in [Rust](../../tests/metrics_compact.rs), also by the random histories above. |
<!-- /proven -->

The proof ends at MIR. Translation by `mir2rs` and `snek js`, `rustc`, WebAssembly engines and the allocator are tested, not proven.

## Memory

A merge holds one page of each input, the output, and all of its events. `Limits::new` bounds how many blocks and stored bytes a job merges, except that a rollup always takes at least one block. It doesn't bound the raw blocks of the same time that a `1m` rollup reads to find repeats. Those are all that overlap its inputs, and each costs a page and its events.

## Checks

`just prove` checks the committed MIR hashes on Linux. `just test-crate metrics_compact metrics_compact --include-tests` runs the Rust and wasm32 contract tests.

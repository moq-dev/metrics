# [M] Order gauge writes by a durable write ordinal through flush, restart, merge and rollup

## Goal

Once a reader has seen a correction of a gauge, no flush, reopen, merge, rollup or expiry brings the older value back. Only a new write changes what an instant reads, and every range and tier that has the instant agrees on its value.

On main the order of two stored writes is guessed from the times in the blocks that a read happens to pick. Four cases go wrong today:

| Write | Read | Right | Main |
| --- | --- | --- | --- |
| Issue 150: correct 5 to 9 after a restart | wide raw read, or a narrow one after a merge | 9 | 9, then 5 once the correction is flushed |
| Correct 5 to 9 in a sample older than the window, **no restart** | wide raw read | 9 | 5, while a narrow read gives 9 |
| Correct 6 to 3 in a minute that is rolled up, **no restart** | minute tier | 3 | 3, then 6 once the correction is rolled up, and for good once raw expires |
| Correct 6 to 3 after the raw blocks expired | minute tier | 3 | 6, then 3 once the correction is rolled up |

Non-goals: which late samples the ring or retention accepts, order between two collectors, exact `min`, `max`, `sum` or `count` of a corrected bucket (nothing reads them today), and repairing values that older versions already rolled up.

## Plan

- ✅ **Give every stored gauge value a write ordinal, and let the greatest one win.** The value carries its order, so nothing is left to infer from times, epochs, cursors, ranges or the order of a list. A raw block has one span of ordinals in its footer. A gauge rollup has one ordinal beside each `last`. Rejected:
  - *An ordinal in the ring epoch* (no extra bytes): historical imports have no epoch, and rollups still can't tell a correction from a repeat. Two of the four cases stay.
  - *Ordering by the flush sequence alone:* it starts over when a data directory is lost while its blocks survive, as [Tier 3](/quest/m3/server-tier3-s3.md) allows. New writes would then lose to old ones.
  - *An order for each source of a merged block:* it costs 20 bytes or more per source, and still can't place a write that came between two inputs.
  - *An ordinal for each raw sample:* it costs bytes on every sample, and the merge rule below makes it needless.
  - *Correcting the stored value at flush:* it reads cold blocks on the ingest path, and blocks are immutable.
  - *Refusing a second value for a stored instant:* it loses the correction.
  - *Rebuilding the whole bucket on a correction:* it needs raw blocks that may have expired.

### 1. Hand out ordinals (`rattle/metrics_store/src/{engine,flush,staged}.rt`)

- `Engine` keeps `written: u64`, the last ordinal handed out. `make_flush` (`engine.rt:404`) takes `at = max(written + 1, now_ms)`. Live blocks get `[at, at]`, staged history gets `[at + 1, at + 1]`, and `written` becomes `at + 1`. Overflow is `Limit`.
- History comes second because the store's clock never goes back. Once an instant is history (`history.rt:24`) it stays history, so within one flush every live write of it came first.
- The clock is only a floor. In a directory that is intact, `written + 1` alone gives the order. If the checkpoint is lost or restored from a backup, the clock keeps new writes above the surviving blocks, unless the host's clock went back as well. Document that limit.
- The unflushed cut of a reader (`Engine::read`, `engine.rt:560`) gets the ordinal that the next flush would take, without using it up. Remove the special place of the ring in `Reader::written` (`reader.rt:252`).
- Reserve the span in `Envelope::footer_charge` (`source.rt`).
- A retried flush keeps its sealed bytes, and so its ordinals.
- **Checkpoint v2** has `written: u64` right after `sealed_ms`. [#151](https://github.com/moq-dev/metrics/pull/151) owns that version and reserves the field: it writes 0 until this lands. Restore `max(written, sealed_ms)`, which also covers 0 and v1. If this lands first, it adds v2 with just this field and #151 takes v3. `checkpoint_sequence` (`engine.rt:683`) reads the version too.
- **Log record v2** needs no field. The flush that folds the log has to go through `make_flush`, keep the recorded live and history rows in separate blocks, and keep the log's order within each.

### 2. Store them (`rattle/metrics_block/src/{index,model,columns,chunk}.rt`)

- `Meta` gets `written: Option<WriteSpan { first, last }>` with `first ≤ last`. Resolution tag 3 is a raw block with a span, and tag 0 stays a raw block without one. `BlockBuilder` refuses raw without a span, so only old blocks lack it. Rollup blocks have none.
- `IntRollup` and `RealRollup` get `written: u64`, the ordinal of `last`. Value tags 9 and 10 have the column, as the difference from the bucket before. Tags 7 and 8 decode with 0. Always write the new tags.
- Allow `count == 0` in `is_possible` (`columns.rt:268`, `:292`) if the sum is 0 and `min ≤ last ≤ max`. That is a correction of an instant that is counted already.
- **No new magic.** The new tags extend `MB04`, and every old block decodes unchanged. An older binary refuses the new checkpoint when it opens the store, and the new tags as `Unsupported`. So there is no way back after the first flush, which the release note has to say. Rejected: taking `MB05` for this, which would spend a second break or hold the fix until [the MB05 quest](/quest/m3/perf-block-mb05-footer-and-selective-decode.md) is ready. That quest carries both fields over and drops the old tags.
- **Cost:** 7 to 12 bytes per raw block (a 6-byte varint and the length of the span), nothing per raw sample, and about 3 bytes per gauge bucket before compression. Reads take no more requests or pages. Measure the rollup bytes after zstd with `just bench-block` and record them.

### 3. Compare values, not places (`rattle/metrics_compact/src/{rollup,points,samples,merge,head}.rt`, `rattle/metrics_store/src/gather.rt`)

- `Level` (`rollup.rt:75`) holds the value and its ordinal, and `absorb` keeps the greater one. Two equal ordinals only occur inside one block, where the later push wins, and between blocks without one (ordinal 0), which are pushed in the order of `in_write_order` as today. A point of a raw block takes the block's `written.last`.
- `merge_ints` and `RealRollup::absorb` (`rollup.rt:120`, `:137`) pick `last` by `(last_ts_ms, written, last)` instead of `(last_ts_ms, last)`. That is still a maximum, so rollups keep merging in any order and grouping. Two rollups without an ordinal still merge to the greater `last`, as on main. Extend `merged-comm` and its neighbors in `proofs/Rollup.antt`.
- `lift` (`rollup.rt:232`) drops each point that a rollup knows. Keep dropping it if the known value is the newer one. If neither has an ordinal, the point is newer only if `in_write_order` puts its raw block after every rollup that knows it. Otherwise emit `count = 0`, `sum = 0`, `min = max = last`, and the new ordinal. The bucket's `last` follows the correction, and the instant isn't counted twice.
- `RawSample` gauges and `sample_of` (`gather.rt:342`) pass the ordinal on, so raw blocks, rollups and the ring cut of one answer compare by the same rule.

### 4. Merge only what no other write lies between (`rattle/metrics_compact/src/{plan,catalog}.rt`)

- **The invariant:** two live raw blocks never overlap in both time and ordinals. Then the span of a block is enough to order each instant that it shares with another. A flush keeps this, as its ordinals are above all others once all of its blocks are there.
- `Catalog::job` (`plan.rt:409`) refuses a raw merge as `Partial` if its output, with the hull of the inputs' times and ordinals, would overlap any other live raw block in both. Prove the check against its spec, and that the blocks stay pairwise apart. It replaces `raw_chain` and `raw_adjacent` in `specs/Plan.antt`.
- **The compactor never sees half a flush.** Under the store's lock, and *before* it lists a tenant, the compactor reads the first ordinal of the pending flush, or the one that the next flush would take (the same that the unflushed cut of a reader gets). It leaves out every block whose last ordinal is not below that until a later pass. Ordinals only grow, so every block below it was in its place before the listing began, and none can appear behind a merge or a rollup. Blocks without an ordinal are always taken. After a lost checkpoint the clock is the floor, so the surviving blocks are compacted and expire without waiting for a flush. Rejected: remembering the last committed ordinal, which is one more state and holds back those survivors; publishing the blocks of a flush in the order of their ordinals, as a listing that runs meanwhile may return the later file and miss the earlier one.
- Replace `time_order`, `raw_order` and the boundary rules (`plan.rt:84-345`) with one pass over the rows sorted by first ordinal, with one open run per hour partition. A row joins if the partition, size band, readiness and limits allow it as today, and the run's new hull passes **the same check that `job` runs**. Otherwise the run ends.
- Check a hull against every live raw block whose ordinals meet it, not just the rows skipped since the run opened. A merged block may begin before the run and reach into it, and a row after the joining one may begin inside its span. The sort bounds the search forward, and the greatest last ordinal of each prefix bounds it backward. A plan that `job` refuses would stop compaction of that tenant until the other block expires.
- Imports, mixed blocks and blocks of several epochs merge like any others. That removes two limits of the README: one raw block per restart, and up to 20,160 interleaved imports that wait to expire.
- `in_write_order` (`provenance.rt:274`) stays only to rank blocks without an ordinal among themselves, rollups included, in `Reader::written` and in `lift`. They come before every block with one. Old raw blocks are never merged raw. They still roll up, with ordinal 0, and expire. The MB05 quest deletes this too.

### What doesn't change

- **Counters and histograms:** increases are settled when a batch is taken, and blocks only add them up. Checked through flush, merge, reopen and a second merge, with a conflicting total and a late delta.
- **Latest totals and coverage:** they go by sample time, then start, then the greater total, and never by epoch. The seeding bugs of [the counter quest](/quest/m3/store-counter-recovery-and-dedup-correctness.md) are separate.
- **Ends and quality marks:** every one is kept, so no order applies.
- **Events:** the first copy of an identity stays. Visit blocks by ordinal so that this is the first one written. Copies only differ if a sender reuses an identity.
- **Identity:** provenance still says what a block has and what came twice. An ordinal never does.
- **Two replicas:** each has its own directory and prefix, so their ordinals never meet. If two collectors share a prefix by mistake, equal or overlapping spans are never merged, ties go by block hash, and counters stay right by provenance.
- **Expiry:** a correction can expire before the longer block that it corrects. No range that the tier still answers has that instant by then.

### Verification

- **The issue's case:** extend `restarted_gauges` (`tests/metrics_store/range.rs:2572`) with the flush from the issue, then a reopen. Run it with and without the merge, over `[5, 20)` and `[5, 100)`. All read 9.
- **The other three cases** of the table, with and without a restart, up to the expiry of raw.
- **A seeded model check** in `tests/metrics_store/range.rs` against a map from instant to the last value written, which knows no blocks. Steps: live, late and historical writes, several to one instant, flush, reopen with and without a pending log, one compaction step, a clock step, and expiry. After *each* step compare narrow and wide raw reads and the last sample of each minute and hour. Run it in both durability modes and with a crash at each write.
- Remove the guard in `every_answer_is_that_of_a_plain_list` that never sends two levels for one instant (`range.rs:594-599`). It hid all four cases.
- **Show that the check can fail:** it has to catch a planner without the overlap rule, rollups that break ties by value, and history numbered before live.
- `raw_order_survives_every_step` (`tests/metrics_compact.rs:2607`) gets epochs and imports that interleave. `the_last_writer_of_a_gauge_wins_until_it_is_rolled_up` (`:1268`) changes its expectation: a correction now reaches the minutes.
- **Half a flush:** run a compaction pass between every two publishes of a flush, and after one that failed, with a live block that has 5, and one flush with late history and a live correction to 9 in the same hour. Raw and minute reads give 9 from the commit on, in both orders of publishing.
- **Lost state:** delete the checkpoint and log but keep the blocks, and restore an older checkpoint. New corrections still win. Old blocks still roll up and expire before the first flush.
- **Old data:** commit a store written by main with raw blocks, rollups, a v1 checkpoint and a pending log. Include a minute with two unmerged rollups, 6 and its correction to 3 at the same last instant, and a correction that is still raw while the original is rolled up. It opens, reads as before in every tier, and takes corrections.
- **Every planned task passes `job`:** assert it in all seeded planner tests. Include blocks that reach into the next hour: M with ordinals `[1, 5]` and times `[0, 3.70M)` ms, B with `[3, 3]` and `[3.80M, 3.90M)`, X with `[6, 6]` and `[3.60M, 3.65M)`. B and X must not merge. Add the mirrored case, where the later row lies inside the run's span.
- Count merges over 32 single-flush epochs and over interleaved imports, and compare the plan time for 20,000 raw blocks with main.
- Update the READMEs of `metrics_block`, `metrics_compact` and `metrics_store`, including "This priority ends at flush". Regenerate and publish MIR and pass `nix develop --command just ci`.

## Related

- [Upgrade blocks to MB05 with compressed delta footers and selective chunk decoding](/quest/m3/perf-block-mb05-footer-and-selective-decode.md) - carries both fields over and drops the old tags
- [Stream compaction without re-sorting and parallelize page compression](/quest/m3/perf-streaming-compaction.md) - rewrites the same merge loop, and its disjoint fast path can use the overlap rule
- [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md) - can restart from a bucket alone, which is why the clock is a floor
- [Fix metrics_store cumulative backfill double-counting, dedup promotion, and read-fault simulation](/quest/m3/store-counter-recovery-and-dedup-correctness.md) - settles the order of cumulative baselines
- [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md) - needs no change, as the engine hands out the ordinals

## Closes

- [metrics_store: flushing a late correction after a restart can restore an older gauge](https://github.com/moq-dev/metrics/issues/150)

## Hosts

- linux - Rattle proving and MIR regeneration require Linux

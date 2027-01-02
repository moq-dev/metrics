# Durable tiers

`metrics_store` keeps what the [live window](../metrics_ring/README.md) forgets. It decides what a crash may lose, flushes the window into immutable [blocks](../metrics_block/README.md), takes history that is too old for the window, and names, caches and [compacts](../metrics_compact/README.md) the blocks. The crate does no I/O. The Rust in [native_ffi](native_ffi) writes files and objects and runs zstd, in the order that the crate's `Engine` asks for.

## Two ways to be safe

There is no default. `StoreConfig::new` takes a `DurabilityMode`:

| Mode | A batch counts once | A crash loses |
| --- | --- | --- |
| `DurableFrameLog` | its frame is in the log and the log is synced | Nothing that was acknowledged |
| `HaMicroBlockOnly { ha_confirmed: true }` | the window has it | What came since the last flush, so a second collector has to take the same batches. `false` is refused |

`StoreDriver::append` gives one of four answers:

- `Committed`: it counts.
- `Duplicate`: it counted before.
- `Refused`: nothing of it was written. All checks of its grant, role, repeats, clock and room come before the first byte.
- `Ambiguous`: a write failed, and the record may come back with the log. The sender may only send the very same batch again. Before the log goes on, the driver cuts the record off.

## The directory

| File | What it has |
| --- | --- |
| `<first record>.log` | Records of the log. Each has its number, when it was taken, the authenticated source, the frames as they came, and a CRC-32C |
| `<flush>.flush` | All blocks of one flush and its checkpoint. This file is the commit point |
| `checkpoint` | The checkpoint of the last flush whose blocks are all in the object store |
| `lock` | Keeps a second process out |

A flush seals the window once, compresses the pages, writes the flush file, stores each block under its name if nothing has that name yet, and replaces the checkpoint. Only then does it tell the ring that the span is stored, and removes the log that the flush covers. After an error the next call goes on with the same bytes where the last one stopped, and until then new batches are refused.

A checkpoint has the batches that count, the HTTP requests that can't be repeated yet, what is counted of each cumulative stream, and the clock. Emitters and requests are indexed by identity and by time in memory. Checkpoints still write each list in insertion order, including when the timestamps tie. On a retry, the store checks authorization for every batch and only charges the ring for new ones.

## After a crash

`StoreDriver::open` does this in order, and changes nothing that it can't read:

1. It restores the checkpoint of the last flush file. If the flush was cut off, it stores the rest first.
2. It seeds the last totals of cumulative streams from the flush files that are still here. Only then are older streams marked as forgotten, so the first sample after a restart makes no spike.
3. It cuts off a torn record at the very end of the log. Damage anywhere else is an error, and the files stay as they are.
4. It replays the records after the checkpoint with the sources that they came with. What fell out of the window meanwhile becomes history, and the rest goes to the window. Both parts and the identity of the batch are in one flush.

The window keeps `window_ms`, 15 minutes if nothing else is said, and a flush has to come more often than that.

The store's clock doesn't go back over a restart, even if the host's does. A clock that is far ahead is refused as `ClockJump` until `advance_clock` is called.

## History

Samples and events that are older than the window go into blocks of their own, which name no cursor of the ring but the digest of `(emitter, run, batch)`. `ingest_historical` is `append` with a flush right after. With a log, the answer stays `Committed` if only that flush fails, and `last_error` says why.

Cumulative snapshots become increases on the way in, so blocks and compaction only ever add up. The store knows from when to when each stream is counted. A snapshot from in between adds nothing, an earlier one reaches up to the first, and a later one goes on from the last. The live window goes on from there too. Within an import, `SnapshotTable` reckons increases from neighbors in time, whatever order or batches the snapshots came in. If two give different values for one time, the first stays and the scope is marked.

What can't be told is never counted twice:

- `max_coverage_bytes` bounds how many streams are known. A snapshot of a stream that was let go, from before that, is left out and marked `LATE_OR_LAGGED`.
- A store that starts in an empty directory counts each lifetime from its start.
- Of each emitter, the last two runs are known, with the last 128 batches of each. Older batches are refused as `Stale`. `max_emitters` bounds the emitters, and as many again are kept after that.
- A request is refused if `max_requests` others can still be repeated.

## Objects

Blocks are `<tenant>/<resolution>/<start>-<end>-<hash>.blk`, with 19 digits for each time, so a listing is in order of time. The tenant is the first segment of the scopes in it. Characters that a file system may not take are escaped, and what no tenant has is in `%root/`. A block is written only if its name is free. If the name is taken, the bytes have to be the same.

`delete_tenant` removes the objects of a tenant and empties the cache. It doesn't touch the window, the log or the flush files, which have copies of recent blocks for about two windows. Stop the tenant's ingest first, and delete again after that time.

`compact` merges and rolls up the blocks of one tenant and deletes what was replaced or is too old. A block that a [reader](#range-reads) holds stays until the last one is through. `stranded` blocks are worth an alarm.

`BlockCache` charges the retained capacity of the key, block bytes and decoded index. This budget excludes slot storage and temporary allocations. It evicts the least recently used blocks before admitting a replacement. Page reads borrow the cached directory. A query takes its own copy so eviction can proceed while the query runs. `check_block` says whether the bytes of an object are those that its name promises, for a host that reads objects itself.

## Range reads

A reader gets every sample and event of a range once, whichever tier has it, and a live range goes on into the window without a gap. `StoreDriver` does the I/O and the `Engine` decides everything else.

| Call | What it gives |
| --- | --- |
| `query(plan, range, config, now)` | One `RangeFrame` with all up to now. The plan is an `AuthorizedPlan` |
| `scan_raw_series(scan, range, config, now)` | The same for a `RawScan`, which PromQL and root operators use |
| `subscribe(plan, range, config, now)` | A `StreamId` for a live range |
| `next_frame(id, now)` | History first, and then what came since, about once a second. Nothing if none is due |
| `unsubscribe(id)` | Ends it |

`config` is the `CompactConfig` that `compact` has. A `RangeFrame` has points and not results: the increases of counters and histograms, gauges, events and event counts, each by its series. `series_id` is the same for a series in every frame of a stream. The caller evaluates `rate`, `sum` and the like, so for a full first window it has to ask from one window earlier.

The reader seals the ring even for a historical query, so its cursor always identifies the cut. If the unflushed timestamps and marks cannot overlap the range, it builds no ring block. Otherwise it copies only candidate series and events into the snapshot. A durable flush still takes the entire cut.

For label equality the reader starts from the shortest posting. It also checks overflow and folded headers that can affect quality, including those above the selected scope. The reader verifies the scope, metric, kind and all predicates before requesting a page. This assumes complete postings from the block writer, as described by [metrics_block](../metrics_block/README.md).

### Which tier answers

The coarsest tier that fits is read, and what it doesn't have yet comes from finer blocks and the window. A tier fits if its width divides the step, the window and both ends of the range, and if it still keeps the start of the range. `RetentionHorizons` says so from the clock and the retention windows alone. Hours without samples, a range that is wider than the data and a live range are all fine.

- Some questions need each sample: events as they are, `delta`, and scans for `Raw`, `Delta` or `Irate`. Only raw blocks and the window answer those.
- A gauge that was rolled up counts as the last sample of its bucket, at the time of that.
- If no tier fits, the answer is `ResolutionUnavailable`. It is never a coarser one than was asked for.

### Each sample once

Only provenance says what is in a block, and its times don't. A raw block may be a merge of many flushes, each of which has a rollup of its own. So the reader also takes in the rollups over the whole span of each raw block, even where they are outside of the range, and skips a block if what it has is replaced or covered. This holds while blocks and all that they were merged from are there together, as after a compaction that was cut off.

Events are told apart by `(scope, emitter_id, run_id, seq)`. A count adds the numbers of rollups to the events of raw blocks and the window. It reads the raw events that a rollup counted as well, so one of those that comes again isn't counted again. There are two limits:

- A rollup only has a number. If a sender repeats an event in another batch after the window let go of the first one, and both were rolled up apart, a count has both. Events as they are have it once.
- A block that shares only some of its sources with others can't be taken apart. It is left out, and the frame has `LATE_OR_LAGGED`. Compaction reports such a block as `stranded`, and a store never makes one.

### From history to live

One seal of the window cuts between the two. History has every cursor up to it, and the frames after it have each later one, whatever its time is. So a sample that comes late is in the next frame. `RangeMeta` has the span of cursors of each frame, and `handoff_ms`, which is one past the latest time so far and never falls.

A live frame may have events that history had already, if a sender repeats them after a restart. The reader remembers those of the last window and leaves them out. Samples that are too old when admitted go straight to blocks. A sample admitted inside the window may remain in the ring after it ages out until its cursor is flushed, while live views and range readers still apply their query horizon. After the flush, the sample is in the block and may remain in the ring until a later append drops it. Ask again to see it.

### Quality

Each mark of a frame is at its own scope, and what is wrong at a scope that has nothing to do with the selected ones isn't in it. What was folded above the selected scopes is `OVERFLOW_EXCLUDED` if it may have samples of the plan. A series whose kind the plan has no meaning for is skipped with `TYPE_MISMATCH_SKIPPED`, and `TypeMismatch` is the answer if there are no others.

A `RawScan` has every series by itself, with its folded labels and its overflow class. Its `Grant` is checked when it is made. Without a selector it is of all scopes and of the overflow of the root, which only the root grant may see.

### What a reader holds

Once its plan is made, a registered stream holds each block that it still has to read, and `compact` deletes none of those. It lets go when history is taken, when any step fails, and when it is cancelled. There are at most 256 readers. The reader allows up to 256 MiB for the decoded footers of a query, including spare capacity, nested allocations and page directories. It also limits the answer to 256 MiB. Exceeding either budget gives `Limit`, so even a small answer can require a narrower time range.

A host can also call `Engine::range_reader` for a detached one-shot query. It borrows the authorized plan and leaves the engine after the ring cut. The host must serialize the cut and listing with flush publication, limit concurrency itself, and protect all `listed()` hashes until the last read, including on error. Detached readers are outside the 256 registered streams and `Engine::leased()`. The native server adds their hashes to the lease set before expiration.

A flush that failed has samples that no reader could find, so a reader ends that flush first, or fails.

The driver reads a whole block even if only its footer is wanted ([issue 98](https://github.com/moq-dev/metrics/issues/98)). The cache keeps it for the pages.

## Proofs

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Nothing in `src` panics, runs forever or has undefined behavior, for any frames, files, blocks and calls. No failed allocation aborts. | **Proven** by Rattle for the MIR of [src](src). [Allows.antt](specs/Allows.antt) allows nothing but fallible allocations, for named functions. |
| Each acknowledged batch counts exactly once, whichever write fails or crashes, also if the restart fails or the outage is longer than the window. | **Tested** in both modes with a failure at each write of a script, whether nothing, a part or all of it got through, and with a crash at each write of the recovery after it. `HaMicroBlockOnly` senders start over. |
| Two collectors of the same batches each have exactly what they acknowledged, whether one of them fails or both do. With a log that is all of it. Without one, each crash loses less than `flush_ms` of batches, and never one from before a batch that it kept. | **Tested** in both modes with random failures and crashes of both at any write, also of a recovery, a flush or a compaction, with clocks that leap, and counters that restart at their first sample. Answers, live frames and the blocks themselves are held against a list of the batches. The simulation covers samples that age out before the next flush. |
| A killed process loses no batch that it acknowledged. | **Tested** with `SIGKILL` and real files. A loss of power isn't tested. |
| A flush that is tried again writes the same blocks, and the log goes last. | **Tested** with a failure at each write of a flush. |
| Damage to a log, a flush file or a checkpoint is refused, and changes no file. | **Tested** by flipping each single bit of them. |
| Totals don't depend on how an import is cut, on its order, or on flushes in between, also after rollups. | **Tested** with random histories against a plain sum, and through compaction. |
| An import that runs out of memory changes nothing, and costs nothing for other series. | **Tested** by refusing each allocation in turn, and by counting them. |
| An engine that runs out of memory refuses the batch, or halts until the log is replayed. | **Tested** by refusing each allocation in turn. |
| Nothing outside of a source's grant and role is written, also after a replay. | **Tested.** The checks themselves are proven in [metrics_core](../metrics_core/README.md). |
| A block and its marks have the scopes of one tenant only. | **Tested**. |
| The cache's charged byte count stays within budget. | **Proven** by the `BlockCache` invariant in [cold.rt](src/cold.rt) and its [eviction loop](proofs/Invariants.antt). The charges and eviction order are **tested** against a list, including refused allocations. |
| A reader gets what a plain list of all that was sent has, or `ResolutionUnavailable` exactly if no tier that fits keeps the range. | **Tested** in Rust with random traffic, late samples, history, flushes, compactions, restarts, compactions that were cut off, and deleted blocks that came back. No theorem says it. |
| A live range has each sample and event once, from hour rollups through minutes, raw blocks and the window to live frames, also if it comes late, at the same millisecond, or from a run after a restart. | **Tested** in Rust against the same list. No theorem says it. |
| No scan passes its grant, and only the root grant scans without a selector. | **Tested**. The grant checks themselves are proven in [metrics_core](../metrics_core/README.md), and what a plan selects in [metrics_live](../metrics_live/README.md). |
| What is wrong at one scope is said there and at no other, by the window, raw blocks, rollups and live frames alike. | **Tested** against a full header scan on seeded blocks, including pages skipped, folded and excluded overflow, and mismatched kinds. A separate test imports conflicting historical snapshots alongside unrelated scopes. |
| Compaction deletes no block that a reader holds, and a reader that ended holds none. | That compaction leaves held blocks alone is **proven** in [metrics_compact](../metrics_compact/README.md). That a reader holds what it reads, and lets go after success, cancellation and a failure at each read, is **tested** in Rust. |
| A reader without memory ends and holds nothing, and a live frame that couldn't be made comes with the next try. | **Tested** in Rust by refusing each allocation of each step in turn. |
| Rust and wasm32 give the same frames. | **Tested** in [Node.js](../../tests/metrics_store.mjs), which repeats Rust's answers over blocks, the window and live frames. |
<!-- /proven -->

The proof ends at MIR. `mir2rs`, `snek js` and `rustc` are tested, not proven. The files in [native_ffi](native_ffi) are plain Rust that no proof covers: the order of the steps in [driver.rs](native_ffi/driver.rs), POSIX files in [disk.rs](native_ffi/disk.rs), the local and HTTP object stores in [object_store.rs](native_ffi/object_store.rs), and the [zstd binding](../metrics_block/ffi/zstd.rs) of `metrics_block`. The HTTP store is given a transport by its caller, and is tested with one in memory, not with S3, B2 or R2. [Issue 94](https://github.com/moq-dev/metrics/issues/94) moves the files to Rattle's `std::fs::logged`.

## Checks

`just prove` checks the committed MIR hashes on Linux. `just test-crate metrics_store metrics_store --include-tests` runs the tests above in Rust, and the deterministic cases and recorded readers as wasm32. `METRICS_FUZZ_ITERS=300` runs more of the random ones.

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

A checkpoint has the batches that count, the HTTP requests that can't be repeated yet, what is counted of each cumulative stream, and the clock.

## After a crash

`StoreDriver::open` does this in order, and changes nothing that it can't read:

1. It restores the checkpoint of the last flush file. If the flush was cut off, it stores the rest first.
2. It seeds the last totals of cumulative streams from the flush files that are still here. Only then are older streams marked as forgotten, so the first sample after a restart makes no spike.
3. It cuts off a torn record at the very end of the log. Damage anywhere else is an error, and the files stay as they are.
4. It replays the records after the checkpoint with the sources that they came with. What fell out of the window meanwhile becomes history, and the rest goes to the window. Both parts and the identity of the batch are in one flush.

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

`compact` merges and rolls up the blocks of one tenant and deletes what was replaced or is too old. It takes no leases of readers into account yet, so don't run it while others read the same tenant. `stranded` blocks are worth an alarm.

`BlockCache` is charged for a block and for the index that is decoded from it.

## Proofs

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Nothing in `src` panics, runs forever or has undefined behavior, for any frames, files, blocks and calls. No failed allocation aborts. | **Proven** by Rattle for the MIR of [src](src). [Allows.antt](specs/Allows.antt) allows nothing but fallible allocations, for named functions. |
| Each acknowledged batch counts exactly once, whichever write fails or crashes, also if the restart fails or the outage is longer than the window. | **Tested** in both modes with a failure at each write of a script, whether nothing, a part or all of it got through, and with a crash at each write of the recovery after it. `HaMicroBlockOnly` senders start over. |
| A killed process loses no batch that it acknowledged. | **Tested** with `SIGKILL` and real files. A loss of power isn't tested. |
| A flush that is tried again writes the same blocks, and the log goes last. | **Tested** with a failure at each write of a flush. |
| Damage to a log, a flush file or a checkpoint is refused, and changes no file. | **Tested** by flipping each single bit of them. |
| Totals don't depend on how an import is cut, on its order, or on flushes in between, also after rollups. | **Tested** with random histories against a plain sum, and through compaction. |
| An import that runs out of memory changes nothing, and costs nothing for other series. | **Tested** by refusing each allocation in turn, and by counting them. |
| An engine that runs out of memory refuses the batch, or halts until the log is replayed. | **Tested** by refusing each allocation in turn. |
| Nothing outside of a source's grant and role is written, also after a replay. | **Tested.** The checks themselves are proven in [metrics_core](../metrics_core/README.md). |
| A block and its marks have the scopes of one tenant only. | **Tested**. |
| The cache stays within its budget. | **Tested**. |
<!-- /proven -->

The proof ends at MIR. `mir2rs`, `snek js` and `rustc` are tested, not proven. The files in [native_ffi](native_ffi) are plain Rust that no proof covers: the order of the steps in [driver.rs](native_ffi/driver.rs), POSIX files in [disk.rs](native_ffi/disk.rs), the local and HTTP object stores in [object_store.rs](native_ffi/object_store.rs), and [zstd.rs](native_ffi/zstd.rs). The HTTP store is given a transport by its caller, and is tested with one in memory, not with S3, B2 or R2. [Issue 94](https://github.com/moq-dev/metrics/issues/94) moves the files to Rattle's `std::fs::logged`.

## Checks

`just prove` checks the committed MIR hashes on Linux. `just test-crate metrics_store metrics_store --include-tests` runs the tests above, and the deterministic cases as wasm32.

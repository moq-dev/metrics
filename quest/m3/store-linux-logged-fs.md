# [M] Share ranged reads and compaction, move disk tests to confined Linux and retire the Rust store host

## Goal

Finish replacing [the Rust host](/rattle/metrics_store/native_ffi) with one proven Rattle driver and one confined Linux persistence layer. [#169](https://github.com/moq-dev/metrics/pull/169) moved segment rotation, failed-append repair, flush publication, retirement and restart into [metrics_store](/rattle/metrics_store/src/driver.rt). The server and the Rust crash and HA tests drive that journal. The in-memory server uses the same flush steps with identity compression. Keep recovery behind `Recovery::advance` so a log change needs no host replay code.

Keep the on-disk formats, `DurabilityMode` and acknowledgement semantics. Tier 3 outbound TLS and Tier B reader-lease proofs belong to the related quests below.

## Plan

The 2027-01-01 maintainer decision still applies. Finish unification in m3 before Tier 3 S3 so its transport plugs into one driver. A parallel Rust driver is temporary. The orchestrator split the journal from the read and Linux work for separate fault review. Before replacing the Rust journal, [#169](https://github.com/moq-dev/metrics/pull/169) compared files and answers across 816 seeded crash and fault runs. Repeat that comparison for the remaining driver before deletion.

1. Move the remaining ranged footer and page fetches and compaction loop from the Rust host, [server](/rattle/metrics_server/src/compaction.rt) and [simulator](/rattle/metrics_server_core/src/sim.rt) to sans-I/O Rattle in `metrics_store`. Keep `#![never_panics]`, `#![total]`, `("", no_more)` and function-level `fallible_allocations`. Preserve [read bounds](/rattle/metrics_store/README.md#reading-an-immutable-object), verification before pruning, reader pins, scheduling and interruption.
2. Extract [disk](/rattle/metrics_server/src/disk.rt) and [sys](/rattle/metrics_server/src/sys.rt) into a confined Linux module or crate shared by the server and a Linux test harness. Use `std::fs::logged` where confined, and `std::os::linux` with explicit `calls_named` and error-preserving `do ... finally` otherwise. Keep [#161](https://github.com/moq-dev/metrics/pull/161) and [its real-binary tests](/tests/metrics_server/storage.mjs), including recursive parent sync, exclusive lock and staging, descriptor reset on errors, immutable publication and codec dispatch. Exercise symlink-safe listing and prefix deletion without exposing staging files. Track confined directories, links, locks, directory entry types and sync in [rattle#245](https://github.com/kixel-ai/rattle/issues/245) and hosted parity in [snek#938](https://github.com/kixel-ai/snek/issues/938).
3. Run the shared driver with fault-injecting memory backends on Linux, macOS and wasm32, and the confined backend on Linux. Before deleting Rust, compare both hosts on identical seeded scripts with faults and crashes at every step, including recovery. Compare files and answers, preserve each behavior below and document any removed case and reason. Delete `rattle/metrics_store/native_ffi/`, including the fake HTTP transport, and remove `metrics_store` from `WITH_NATIVE_FFI` in [crates.mjs](/tests/crates.mjs).
4. Document the driver and syscall closure in both READMEs. Regenerate and publish affected MIR. Run `nix develop --command just ci --all` and the x86-64 server suite with real SIGKILL and restart.

### Rust test inventory for removal

The journal is shared. These tests in [metrics_store.rs](/tests/metrics_store.rs) still exercise Rust-only backends.

| Cases | Coverage to migrate |
| --- | --- |
| `a_killed_process_loses_no_acknowledged_batch`, `a_directory_keeps_what_it_acknowledged` | Subprocess SIGKILL and replay, exclusive lock, append, truncate, replace, remove and restart |
| `writers_of_one_object_never_mix`, `native_local_object_store_publishes_atomically_and_deletes_only_its_prefix` | Concurrent conditional create, whole winning bytes, staging isolation and component-safe deletion |
| `object_store_can_list_all_tenant_partitions_for_range_reads`, [`suffix_clamps_but_exact_reads_never_return_short`](/tests/metrics_store/ranged.rs) | Root listing, exclusive cursor, short suffix and exact reads past EOF |
| `blocks_go_through_an_http_store`, `native_http_conditional_create_distinguishes_conflict_missing_and_outage`, `listings_and_deletions_keep_whole_path_segments_and_exclusive_cursors` | Flush and restart through an object transport, distinct conflict, absence and outage, filtering and cursor behavior. Keep the mock checks when removing fake LIST and DELETE_PREFIX |

The [World](/tests/metrics_store/world.rs) tests still use the Rust host for range I/O, compaction, subscription cancellation and deletion. Preserve [ranged.rs](/tests/metrics_store/ranged.rs) byte budgets, corruption, OOM and replacement checks, [range.rs](/tests/metrics_store/range.rs) query oracles and browser parity, and [pair.rs](/tests/metrics_store/pair.rs) seeded crash and HA scripts in both modes. Keep the independent wire and block readers and bounded zstd tests.

## Related

- [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md) - plugs S3 object transport directly into this unified Rattle store driver
- [Prove metrics_store reader-lease safety with std::algebra PCM tokens](/quest/m4/store-pcm-reader-lease-proofs.md) - post-unification Tier-B formal proof quest for `metrics_store`
- [Port metrics_store tests and crash/HA simulator to native Rattle](/quest/m5/native-rattle-tests-store.md) - migrates the store test harness off Rust once this unified Rattle driver ships

## Closes

- [Port metrics_store local disk and LocalFs I/O to Rattle std::fs::logged](https://github.com/moq-dev/metrics/issues/94)

## Hosts

- linux - Rattle proving, MIR regeneration, and `std::os::linux` / `std::fs::logged` I/O tests require Linux
- x86_64 - verifies `metrics_server` integration against the unified driver

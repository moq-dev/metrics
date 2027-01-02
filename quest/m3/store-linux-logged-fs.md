# [M] Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver

## Goal

Eliminate the three-way store-driver duplication introduced by `#90`/`#95`/`#101` (`rattle/metrics_store/native_ffi/{disk,driver,object_store}.rs` in Rust, `rattle/metrics_server/src/{store,disk,compaction}.rt` in Rattle, and `rattle/metrics_server_core/src/sim.rt`): extract one shared sans-IO Rattle driver state machine plus one confined Linux persistence layer (`std::fs::logged` + `std::os::linux` `calls_named [...]` + `do ... finally` error-preserving cleanup), retire the unverified Rust `native_ffi` driver and fake `"LIST"`/`"DELETE_PREFIX"` `HttpObjectStore`, and point the collapsed crash/HA simulator in `tests/metrics_store.rs` at the single production Rattle driver.

Non-goals: changing `metrics_store`'s log/flush/checkpoint/block formats or `DurabilityMode` semantics, adding Tier-3 S3 outbound TLS (tracked in [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md)), or closing Tier-B `std::algebra` PCM reader-lease proofs ([Prove metrics_store reader-lease safety with std::algebra PCM tokens](/quest/m4/store-pcm-reader-lease-proofs.md)).

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Unify `native_ffi/driver.rs` + `metrics_server/src/{store,disk,compaction}.rt` + `metrics_server_core/src/sim.rt` into one shared Rattle store driver and pull into `m3` ahead of Tier 3 S3:** `#101` already implemented Linux `Log` and `Objects` persistence plus flush/recovery/compaction orchestration in Rattle (`rattle/metrics_server/src/{sys,disk,store,compaction}.rt`), leaving 1,380 LOC of diverging Rust in `rattle/metrics_store/native_ffi/` tested by a separate harness that doesn't exercise `metrics_server`'s code. Consolidating onto one Rattle driver state machine (consumable by both `metrics_server` and the deterministic crash/HA simulator in `tests/metrics_store.rs`) and one confined Linux persistence crate/module before `m3/server-tier3-s3.md` lets S3 Tier 3 plug into one unified driver once and retires Rust `native_ffi` earlier (rejected: maintaining a parallel Rust test driver permanently; shipping S3 on `metrics_server`'s separate driver copy first and unifying in `m4`).

- **1. Extract one sans-IO Rattle driver state machine (`rattle/metrics_store/`):**
  - Move the shared segment rotation, flush-commit staging (`<seq>.flush`, `checkpoint`, crash recovery), compaction loop, and ranged footer/page fetch orchestration out of `rattle/metrics_server/src/{store,compaction}.rt` and `rattle/metrics_server_core/src/sim.rt` into sans-IO Rattle (`rattle/metrics_store/`) so both `moq-metrics` and the deterministic `World` / crash-HA simulator drive the exact same proven state machine.
  - Keep `#![never_panics]`, `#![total]`, and `("", no_more)` + function-level `fallible_allocations` on the sans-IO driver core.
- **2. Consolidate Linux disk/object persistence onto `std::fs::logged` + `std::os::linux`:**
  - Extract and harden `rattle/metrics_server/src/{sys,disk}.rt`'s `Log` and `Objects` implementations into a shared confined Linux module/crate using `std::fs::logged` (`File::{open, create, rename, remove, remove_dir, create_dir}`, `Logged::*`) wherever available and `std::os::linux` syscalls (`flock`, `linkat`, `openat`, `getdents64`, `newfstatat`, `unlinkat`, `ftruncate`, `fsync`, `fdatasync`) with explicit `calls_named [...]` and `do { ... } finally { ... }` error-preserving cleanup where `std::fs` lacks confined wrappers.
  - Preserve the full durability and ranged-read contract — specifically closing the 4 drifts that `#132`/`#134` left behind in `rattle/metrics_server/src/{disk,store,sys}.rt` relative to `rattle/metrics_store/native_ffi/`:
    - Unconditional parent-directory `fsync` when reopening/appending a log segment (`disk.rt:56` currently syncs only `if is_new`, missing segments created before a crash).
    - Parent-directory `fsync` after every `unlinkat` in `Log::remove` (`disk.rt:87-91`), `Objects::delete` (`disk.rt:205`), and staging cleanup in `Objects::open` (`disk.rt:127`).
    - Atomic `linkat`-based `Objects::put` (`put_if_absent`, replacing the racy `read` + `renameat` overwrite in `disk.rt:188-200`) plus unconditional parent `fsync` on `AlreadyExists` / `make_child` (`sys.rt:134`).
    - Dispatching on `Codec::Raw` vs `Codec::Zstd` in `Store::page` / `raw_page` (`store.rt:312, 850-856` currently decompresses unconditionally with `zstd`).
    - Recursive parent `fsync` on directory creation, exclusive non-blocking `flock` lock file, closing/reopening cached log fds on write/sync errors, atomic `.tmp` staging with error-preserving unlink, symlink-safe `list` / `delete_prefix` (never leaking staging directories), and bounded ranged reads (short-file and past-EOF behavior).
  - Track remaining stdlib confinement gaps (confined `Directory` / `linkat`, `flock`, `d_type`-preserving `ReadDir`, and directory `fsync`) via [kixel-ai/rattle#245](https://github.com/kixel-ai/rattle/issues/245) and hosted `mir2llvm/src/hosted.c` syscall parity via [kixel-ai/snek#938](https://github.com/kixel-ai/snek/issues/938).
- **3. Retire `rattle/metrics_store/native_ffi/` Rust driver & fake `HttpObjectStore`:**
  - Rewire `tests/metrics_store.rs` (including the collapsed crash/HA simulator in `tests/metrics_store/pair.rs`) to drive the unified Rattle sans-IO driver against in-memory fault-injecting `World` backends on macOS/Linux/wasm32 and against the confined Rattle Linux backend on Linux (including `SIGKILL`, `flock` contention, concurrent `put_if_absent`, and symlink-escape tests).
  - Delete `rattle/metrics_store/native_ffi/{disk.rs,driver.rs,object_store.rs,mod.rs}` (including the fake `"LIST"`/`"DELETE_PREFIX"` `HttpObjectStore`), removing `"metrics_store"` from `WITH_NATIVE_FFI` in `tests/crates.mjs`.
  - Update `rattle/metrics_store/README.md` and `rattle/metrics_server/README.md` to document the single unified driver and `calls_named [...]` syscall closure.
- **4. Verification:**
  - Run differential crash, `SIGKILL`, fault-injection, and ranged-read tests across the unified Rattle driver before deleting the Rust driver.
  - Regenerate and publish MIR across `metrics_store`, `metrics_server_core`, `metrics_server`, and any shared Linux crate; pass `nix develop --command just ci --all`.

## Required

- [Ranged footer and page reads for metrics_store](/quest/m3/store-ranged-block-reads.md) - settles the `MB04` ranged footer/page contract that the unified Rattle driver and Linux persistence layer must implement

## Related

- [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md) - plugs S3 object transport directly into this unified Rattle store driver
- [Prove metrics_store reader-lease safety with std::algebra PCM tokens](/quest/m4/store-pcm-reader-lease-proofs.md) - post-unification Tier-B formal proof quest for `metrics_store`
- [Port metrics_store tests and crash/HA simulator to native Rattle](/quest/m5/native-rattle-tests-store.md) - migrates the store test harness off Rust once this unified Rattle driver ships

## Closes

- [Port metrics_store local disk and LocalFs I/O to Rattle std::fs::logged](https://github.com/moq-dev/metrics/issues/94)

## Hosts

- linux - Rattle proving, MIR regeneration, and `std::os::linux` / `std::fs::logged` I/O tests require Linux
- x86_64 - verifies `metrics_server` integration against the unified driver

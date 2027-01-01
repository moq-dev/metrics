# [S] Delete metrics_store_linux, deduplicate zstd FFI, and collapse tests/sim

## Goal

Remove dead and duplicated storage/simulation scaffolding exposed by the 2027-01-01 audit: delete the unused 34-line `rattle/metrics_store_linux` crate and its `HOLDS_LOCKS` guard carve-out, deduplicate `rattle/metrics_store/native_ffi/zstd.rs` onto `rattle/metrics_block/ffi/zstd.rs`, and collapse `tests/sim.rs` + `tests/sim/world.rs` into `tests/metrics_store.rs` sharing `tests/metrics_store/world.rs` while fixing its simulator defects so all crash and HA checks run under `just test`.

Non-goals: unifying `rattle/metrics_store/native_ffi/driver.rs` with `rattle/metrics_server/src/{store,disk,compaction}.rt` (tracked in [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md)), or changing `metrics_store`'s sans-IO `Engine` or `BlockCache` (tracked in [Fix metrics_store clock/admit bugs, O(N) dedup DoS, BlockCache eviction, and native_ffi edges](/quest/m2/store-durability-and-cache-hardening.md)).

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Delete `rattle/metrics_store_linux` and `HOLDS_LOCKS` now:** `metrics_store_linux` is 34 LOC of unused `RwLock<BlockCache>` code (`metrics_server/src/store.rt:81` uses leveled `Mutex<BlockCache, Leveled>` directly) that keeps `HOLDS_LOCKS` alive in `tests/crates.mjs:10` and forces a 1-line fake `.mjs` stub (rejected: keeping it as an empty placeholder until `m4`).
- ✅ **Collapse `tests/sim` into `tests/metrics_store.rs` sharing one `world.rs`:** `tests/sim.rs` + `tests/sim/world.rs` (2,002 LOC) duplicates `tests/metrics_store/world.rs` (606 LOC), skips `just test` (`tags = ["sim"]`), never faults `world_b`, and has a vacuous per-chunk dedup check (rejected: maintaining a parallel simulator harness; reverting `#104` outright before extracting its unique HA/recovery-crash coverage).

- **Delete `rattle/metrics_store_linux` and `HOLDS_LOCKS`:**
  - Remove `rattle/metrics_store_linux/`, `tests/metrics_store_linux.rs`, `tests/metrics_store_linux.mjs`, `[tests.test-store-linux]` from `quest.toml`, its `justfile` entry (if any), and its table row in `README.md`.
  - Remove `HOLDS_LOCKS` from `tests/crates.mjs:10` and its self-test cases so non-OS crates have zero lock-carve-out escape hatches.
- **Deduplicate `zstd` Rust FFI:**
  - Remove `rattle/metrics_store/native_ffi/zstd.rs` (which missed `#110`'s `MAX_PAGE_BYTES`, empty-slice, and `ZSTD_getFrameContentSize` pre-alloc checks) and reuse `rattle/metrics_block/ffi/zstd.rs` (keeping `rattle/metrics_server/native_ffi/seam.c` as the C image seam).
  - Verify hostile `raw_len` / empty-input refusal in `tests/metrics_store.rs`.
- **Collapse `tests/sim` into `tests/metrics_store.rs` and fix simulator bugs:**
  - Fold the genuinely unique crash, recovery-crash, clock-jump, and HA dual-push scenarios from `tests/sim.rs` into `tests/metrics_store.rs` reusing `tests/metrics_store/world.rs` (deleting `tests/sim.rs`, `tests/sim/world.rs`, `[tests.test-sim]` in `quest.toml`, and the manual `just sim` recipe in `justfile:23-56`).
  - Fix all four verified defects while migrating:
    - Move `seen` (`BTreeSet`) **outside** the per-chunk loop (`tests/sim.rs:732-763`) so duplicate timestamps are actually checked across chunks/blocks rather than vacuously per chunk.
    - Inject faults on **both** `world_a` and `world_b` during HA failover (`tests/sim.rs:1255-1335` previously passed `Fault::None` to `world_b` on every step) and increase fault density beyond 3 faults per 24-step seed.
    - Fix `reopen_after_crash` (`tests/sim.rs:155-214`) so it stops discarding successful opens and mutating world state across 5 redundant retries.
    - Drive HA alert failover from actual store query output instead of hardcoded synthetic `EvaluatedSeries` (`tests/sim.rs:839-993`), or remove the disconnected synthetic alert copy if already covered by `tests/metrics_alert.rs`.
- **Verification:**
  - Pass `nix develop --command just ci --all` (confirming `tests/crates.mjs --self-test` passes without `HOLDS_LOCKS` and the collapsed crash/HA simulation tests run under `just test`).

## Related

- [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md) - will later move the collapsed crash/HA simulator onto the unified Rattle store driver
- [Gate x86-64 test-server in merge queue and close crates.mjs/quest.toml guard gaps](/quest/m3/ci-x86-server-gate-and-guard-fixes.md) - also edits `tests/crates.mjs` and `quest.toml`

## Hosts

- linux - deletes a Rattle crate and runs full native Rust/wasm32 CI

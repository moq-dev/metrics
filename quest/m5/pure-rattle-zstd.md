# [M] Replace libzstd Rust and C FFI with pure-Rattle RFC 8878 Zstandard

## Goal

Replace `rattle/metrics_block/ffi/zstd.rs` (73 LOC) and the `libzstd` C wrappers in `rattle/metrics_server/native_ffi/seam.c` (`metrics_zstd_bound`, `metrics_zstd_compress`, `metrics_zstd_decompress`) with the shared proven pure-Rattle RFC 8878 Zstandard codec from `kixel-ai/snek`, removing `"metrics_block"` from `WITH_NATIVE_FFI` in `tests/crates.mjs`, removing `pkgs.zstd` from `flake.nix`, and enabling zero-FFI Zstd block compression and decompression inside `snek js` wasm32 builds (`tests/metrics_block.mjs`).

Non-goals: replacing OpenSSL TLS in `rattle/metrics_server/native_ffi/seam.c`, changing the `metrics_block` on-disk `Codec::Zstd` wire/block format, or porting `tests/metrics_block.rs` off Rust (tracked in [Port metrics_block and metrics_compact test suites to native Rattle](/quest/m5/native-rattle-tests-block-compact.md)).

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Adopt shared upstream pure-Rattle Zstandard (`kixel-ai/snek#939`) rather than keeping `ffi/zstd.rs` or writing a repo-private copy:** `rattle/metrics_block/ffi/zstd.rs` is the sole reason `metrics_block` stays in `WITH_NATIVE_FFI`, `flake.nix` pins `pkgs.zstd`, and `tests/metrics_block.mjs` falls back to Node's `node:zlib`; sharing a proven `zstd` crate in `kixel-ai/snek` eliminates both Rust and C `libzstd` seams across `metrics_block`, `metrics_store`, `metrics_server`, and `snek` (`.rpkg.zst`) without duplicating a general-purpose codec (rejected: keeping `ffi/zstd.rs` permanently; implementing a private zstd codec inside `moq-dev/metrics`).

- **Adopt pure-Rattle Zstandard in `metrics_block` and `metrics_server`:**
  - Bump `flake.lock` to pin the `kixel-ai/snek` revision providing the shared proven RFC 8878 `zstd` crate (`[external]` / workspace pin per `snek` conventions).
  - Wire pure-Rattle `zstd::compress` and `zstd::decompress` (preserving `MAX_PAGE_BYTES`, empty-input rejection, strict frame-content-size pre-allocation check, exact `raw_len` validation for block pages, and bounded `decompress_bounded(stored, max_bytes)` for HTTP `Content-Encoding: zstd` ingest) into `rattle/metrics_block` and `rattle/metrics_server/src/zstd.rt`.
  - Keep `#![never_panics]`, `#![total]`, and `("", no_more)` + function-level `fallible_allocations` on `rattle/metrics_block`.
- **Delete Rust and C `libzstd` FFI seams:**
  - Delete `rattle/metrics_block/ffi/zstd.rs` and remove `"metrics_block"` from `WITH_NATIVE_FFI` in `tests/crates.mjs`.
  - Remove `metrics_zstd_bound`, `metrics_zstd_compress`, `metrics_zstd_decompress`, and `#include <zstd.h>` from `rattle/metrics_server/native_ffi/seam.c`, `rattle/metrics_server/src/foreign.rt`, `rattle/metrics_server/metrics_server.verdict.axioms`, and the `-lzstd` / `zstd.dev` flags from `flake.nix` (`imageCc` and `pkgs.zstd`).
  - If `kixel-ai/rattle#244` (`LANDLOCK_CREATE_RULESET_VERSION`) has also landed in the pinned Rattle toolchain, drop the Landlock version probe helper from `seam.c` in the same cleanup.
  - Update `tests/metrics_block.mjs` to exercise pure-WASM Zstd block round-trips directly without `node:zlib`, and update any still-present Rust callers (`tests/metrics_block.rs`, `tests/metrics_store/world.rs`, `rattle/metrics_block/bench/block.rs` if this quest lands before their `m5` native-Rattle rewrites) to call the pure-Rattle `metrics_block` Zstd API instead of `ffi/zstd.rs`.
- **Verification:**
  - Verify bit-exact wire compatibility with reference `libzstd` frames (existing golden fixtures and hostile/corrupt/oversized/unknown-size zstd frames).
  - Run `just bench-block` and `just soak` before and after to record compression ratio and scan throughput honestly.
  - Regenerate and publish MIR across `metrics_block` and all affected downstream crates; pass `nix develop --command just ci --all`.

## Waiting

- kixel-ai/snek: shared proven pure-Rattle RFC 8878 Zstandard codec crate ([kixel-ai/snek#939](https://github.com/kixel-ai/snek/issues/939)) merged and pinned in `flake.lock`

## Required

- [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md) - deletes `rattle/metrics_store/native_ffi/driver.rs` before `rattle/metrics_block/ffi/zstd.rs` and `pkgs.zstd` are removed

## Related

- [Accelerate metrics_block digests, zstd reuse, flat arenas, and multi-posting selection](/quest/m3/perf-block-codec-and-digests.md) - pure-Rattle Zstandard should preserve reusable compression/decompression contexts when retiring `libzstd`
- [Model Landlock ABI version query (LANDLOCK_CREATE_RULESET_VERSION) in std::os::linux without C FFI](https://github.com/kixel-ai/rattle/issues/244) - companion `seam.c` shrink once pinned Rattle supports Landlock ABI version probing natively
- [Rewrite metrics_block and metrics_live benchmarks in native Rattle](/quest/m5/native-rattle-benchmarks.md) - consumes pure-Rattle Zstandard in `bench-block`
- [Port metrics_block and metrics_compact test suites to native Rattle](/quest/m5/native-rattle-tests-block-compact.md) - runs `metrics_block` tests natively with zero FFI

## Hosts

- linux - Rattle proving, MIR regeneration, and `metrics_server` integration checks require Linux
- x86_64 - verifies `metrics_server` native executable build without `libzstd`

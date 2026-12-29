# [S] Parameterize justfile crate test pipeline and file upstream snek issues

## Goal

Eliminate copy-pasted per-crate build/test recipes in `justfile` by parameterizing `just test` across all Rattle workspace crates, and file concrete upstream `kixel-ai/snek` issues for the binding friction discovered across `metrics_wire`, `metrics_query`, and `metrics_ring`.

Non-goals: changing any Rattle crate's wire format or API, or modifying `kixel-ai/snek` directly.

## Plan

- **Parameterized `justfile`:**
  - Replace repeated 8-line per-crate `snek fetch` / `snek rs emit` / `rustc` / `snek js` / `mir2llvm-web` / `node` blocks in `justfile` with one shared helper recipe (`test-crate <crate> <test_base> [flags]`) invoked by `just test` for each crate.
  - Ensure `just check` and `just test` remain identical in coverage across Linux and macOS (Rust, WasmGC, and LLVM wasm32).
- **Upstream `kixel-ai/snek` issue filing (per `AGENTS.md`):**
  - Search `kixel-ai/snek` first to avoid duplicates, then file concrete issues with `moq-dev/metrics` crate/PR citations, use-cases, and current workarounds for:
    1. Multi-crate shared Rust/WASM bindings so downstream crates (e.g. `metrics_ring`) do not need to re-export upstream crate (`metrics_wire`) methods in their own `snek.toml`.
    2. Ergonomic borrowed `&T` handle methods and flat typed-array/buffer returns across `mir2rs` and `snek js` / `mir2llvm-web` (removing consume-by-value workarounds and per-field getter boilerplate).
- **Verification:**
  - Run `just check` and `just test` end-to-end on the parameterized `justfile`.

## Related

- [Proven hot ring and per-prefix cardinality bounds (metrics_ring)](/quest/m1/hot-ring-and-cardinality.md) - adds `metrics_ring` to `justfile` in PR #9
- [Zero-divergence Rust (mir2rs) and browser WASM (snek js) SDKs](/quest/m4/rust-and-wasm-sdks.md) - benefits directly from single-module WASM and flat-buffer ergonomics

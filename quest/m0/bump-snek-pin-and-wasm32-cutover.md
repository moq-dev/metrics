# [S] Bump snek pin to Rattle Wave-1 intrinsics and native mir2llvm snek js

## Goal

Bump `flake.lock`'s `rattle2` (`snek`) input from `96245de5` (Rattle `3237c149`) to current `kixel-ai/snek` `main` (Rattle `02de178b`+ with PR `#586` Wave-1 stdlib intrinsics, PR `#592` native `mir2llvm` `snek js`, and PR `#651` cache concurrency/pruning), remove the temporary `mir2llvm-web` override in `flake.nix` and dual-target WasmGC test scaffolding, add fast proof-iteration recipes to `justfile`, and regenerate and publish the matching MIR packages for all existing crates on Linux.

Non-goals: rewriting existing crate logic to use new intrinsics (owned by downstream quests such as `/quest/m2/block-codec-and-index.md`) or bumping unrelated Nix inputs beyond `rattle2`.

## Plan

- **Pin bump & native `snek js` cutover (`flake.nix`, `flake.lock`, `justfile`, `tests/`):**
  - Update `rattle2` in `flake.lock` to a `kixel-ai/snek` `main` commit including `snek#586`, `snek#592`, and `snek#651` (also switching the flake input URL to `github:kixel-ai/snek` if clean, or keeping the existing `rattle2` input name to minimize Nix diff churn — prefer minimal diff unless needed).
  - Delete the temporary `mir2llvm-web` `overrideAttrs` hack and `RATTLE2` env var from `flake.nix`, and delete the `.tmp/crates/<crate>/web/rattle` symlink staging branch from `tests/crates.mjs` (keeping its `[tests.*]` coverage & transitive dependency validator).
  - Simplify `just test-crate` to invoke `snek js --out "$out/wasm32" ${3:+"$3"} "$crate"` directly (dropping the deleted WasmGC pass), and update `tests/{smoke,core,sketch,metrics_wire,ring,metrics_query}.mjs` plus `README.md`, `CONTRIBUTING.md`, and crate READMEs to test the single `snek js` (`mir2llvm` wasm32) package (exercising `api.arena(...)` where appropriate).
- **Fast proof-iteration recipes (`justfile`, `CONTRIBUTING.md`):**
  - Add lightweight `just` helpers wrapping `snek`'s built-in fast proof diagnostics: `check-proof` (`snek check`), `lookup` (`snek lookup`), and `explain` (`snek explain`) so contributors iterate on failing obligations in seconds with `--only PREFIX` instead of running full `snek prove`.
- **MIR regeneration & verification:**
  - Regenerate all committed `rattle/*/mir/` packages on Linux with `quest gate snek prove --write`, upload missing packages to `https://mir.moq.dev` with `quest gate snek upload`, and verify `nix develop --command just ci --all` (Rust `mir2rs` + `mir2llvm` wasm32 + `snek prove --check` + `snek upload --check`).

## Related

- [Immutable columnar block codec and per-block bitmap postings (metrics_block)](/quest/m2/block-codec-and-index.md) - consumes `carryless_mul`, `core::simd::sha256`, `funnel_shl`/`funnel_shr`, `bit_deposit`/`bit_extract`, and `core::hint::prefetch` unlocked by this pin
- [Tighten zero-alloc Allows.antt policies and layout/hot-path hardening across m0/m1 crates](/quest/m0/zero-alloc-allows-and-layout-hardening.md) - both rewrite `rattle/*/mir/*.sha256`, so whichever lands second merges `main` and reruns `snek prove --write` + `snek upload`
- [Zero-divergence Rust (mir2rs) and browser WASM (snek js) SDKs](/quest/m4/rust-and-wasm-sdks.md) - builds directly on native `snek js` multi-crate `library.toml` support

## Hosts

- linux - regenerating MIR hashes and proving the bumped stdlib require x86-64 or ARM64 Linux

# [M] Prove metrics_store reader-lease safety with std::algebra PCM tokens

## Goal

Close the Tier-B formal proof on `rattle/metrics_store`'s runtime reader-lease table after `metrics_store` and `moq-metrics` (`rattle/metrics_server`) have integrated and stabilized their reader APIs: pair active block reader handles with zero-cost `std::algebra` PCM ghost tokens (`Halves`/auth algebra) so MIR mechanically proves that every live reader handle is represented in the lease table passed to `metrics_compact`'s retention pruner and can never have an in-use block deleted underneath it.

Non-goals: implementing the runtime reader-lease table, `do { ... } finally { ... }` lease cleanup, or 3-tier range query evaluation (already shipped in `rattle/metrics_store`), or weakening any Tier-A guarantee (`#![never_panics]`, `#![total]`, `no_more`, `Grant` containment).

## Plan

Decided 2026-12-30 (maintainer, `/quest-plan`):
- ✅ **Defer `metrics_store`'s `std::algebra` PCM reader-lease proof from `m2` to `m4`:** Under the two-tier pre-1.0 proof bar, Tier-A safety (`#![never_panics]`, `#![total]`, `no_more`, `Grant` containment, `do ... finally` lease release, and deterministic simulation) ships on `m2`'s critical path while multi-thousand-line PCM proof towers wait until `metrics_store`'s reader API survives `metrics_server` integration (rejected: blocking `m2`/`m3` on PCM proofs).

- **PCM ghost-token lease invariant (`rattle/metrics_store/`):**
  - Model the reader-lease table's per-`BlockHash` reference counts with an authoritative/fragment `std::algebra` PCM (`Halves`/counting auth algebra) where acquiring a lease mints a linear ghost fragment held inside the reader handle and `do { ... } finally { ... }` consumes the fragment on release.
  - Prove that whenever a reader handle holds a valid lease token for `hash`, the lease table passed to `metrics_compact`'s retention pruner contains `hash` with a positive count, connecting directly to `metrics_compact`'s proven lease-safe pruning postcondition so no live reader can observe a pruned block.
  - Keep all existing `#![never_panics]`, `#![total]`, and function-level `("", no_more)` / `fallible_allocations` policies intact, with zero runtime overhead for the ghost tokens.
- **Verification:**
  - Document the newly proven claim in `rattle/metrics_store/README.md`'s `<!-- proven -->` table.
  - Regenerate and publish MIR (`nix develop --command quest gate snek prove --write --affected metrics_store`, `nix develop --command snek upload`) and pass `nix develop --command just ci --all`.

## Required

- [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md) - stabilizes `metrics_store`'s unified sans-IO driver and `MB04` ranged reader-lease APIs before writing the Tier-B PCM proof tower

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux

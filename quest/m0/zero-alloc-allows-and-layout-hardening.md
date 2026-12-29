# [S] Tighten zero-alloc Allows.antt policies and layout/hot-path hardening across m0/m1 crates

## Goal

Upgrade the four foundational Rattle crates already settled on `main` (`metrics_core`, `metrics_sketch`, `metrics_wire`, and `metrics_ring`) from blanket `("", fallible_allocations)` effect policies to granular per-prefix **`no_more`** zero-allocation proofs on all pure math, lookup, validation, and read paths (keeping allocating and heap-freeing paths on `fallible_allocations`), while applying zero-cost layout/codegen attributes (`#[repr(transparent)]`, `#[repr(u8)]`, `#[cold]`), `impl Model` / `NAME-fields` / `ExactClone` cleanup, `PREFIX-default_tactic` scoping, and 1-`refl` finite table proofs (`native.Bool.eq_of_all_below`).

Non-goals: changing public wire/track byte formats, breaking public Rust/WASM API signatures, touching `metrics_query` while `/quest/m1/query-v2-and-shared-core.md` (which removes `valid_scope`'s `Vec` allocation and adds `Plan::matches_labels`) is in flight, or proving `metrics_sketch`'s real-number error bounds (`/quest/m0/sketch-real-analysis-and-error-proofs.md`) or `metrics_ring`'s conservation theorems (`/quest/m1/ring-conservation-and-bounds-proofs.md`).

## Plan

- **Granular `no_more` zero-allocation proofs (`rattle/metrics_{core,sketch,wire,ring}/specs/Allows.antt`):**
  - Keep `fallible_allocations` on every function/prefix that allocates **or frees** heap storage (Rattle defines `no_more` as zero heap operations, including deallocation on `Drop` — so `Scope::parse`, `encode_varint`, `put_varint`, `ExpHistogram::{observe, merge, sub_delta, downscale, fold_zero, from_runs}`, `HotRing::{new, ingest, sweep, reclaim, end}`, `Slab::remove`, and `Batch::{encode, decode, push_*}` stay on `fallible_allocations`).
  - Tighten pure read/math/lookup prefixes to `no_more` (proving zero heap allocation/free, zero waits/wakes, zero syscalls, and zero panics — start by setting `""` to `no_more` under `snek check` to verify the maximal non-heap set):
    - `metrics_core`: `number::*`, `varint::{zigzag, unzigzag, get_varint, decode_varint}`, `scope::{valid_text, depth, boundary_prefix, at_boundary, Scope::as_str, ScopeSelector::prefix, ScopeSelector::matches}`.
    - `metrics_sketch`: `mapping::*`, `exp::{new, lookup, quantile, bump, sum_runs, validate, read_run}` and all getters.
    - `metrics_ring`: `emitter::*`, `limits::*`, `seed::*`, `read::*`, `ring::{new, get, get_mut, push, pop}`, and `slab::{first, after, get, get_mut, touch, resolve, used_from}` (read/lookup paths only; leave `table::{sweep, reclaim, end}` and `slab::remove` on `fallible_allocations` since eviction drops `Series` and `end` can grow point rings).
    - `metrics_wire`: `Batch` read-only accessors and `DecodeBudget` arithmetic.
- **Layout, hot-path codegen, & proof hygiene (`src/`, `proofs/`):**
  - Mark `metrics_core::Finite` `#[repr(transparent)]`, tight tag enums (`ScopeKind`, `PointKind`, `StreamKind`, `BatchStatus`) `#[repr(u8)]`, and overflow/error/shedding slow paths `#[cold]`.
  - Keep the plain byte-scanning loops in `metrics_core/src/scope.rt` (`depth`) and `metrics_ring/src/prefix.rt` (`segment_end`) rather than looping `core::slice::words::find_byte` (which must also skip escaped `\/` and slows down ~17× on delimiter-heavy peer input per `snek`'s `rattle/GUIDE.md`).
  - Add `impl Model` + `NAME-fields` / `ExactClone` on core value types (`Finite`, `Scope`, `BucketRun`), add `native.Bool.eq_of_all_below` 1-`refl` proofs for finite byte/ASCII/escape tables in `metrics_core`, and adopt `PREFIX-default_tactic` scoping in `metrics_wire`/`metrics_sketch`.
- **Verification:**
  - Regenerate MIR hashes on Linux with `quest gate snek prove --write`, verify `just prove` and `just test` (Rust and WebAssembly), and update each crate's `<!-- proven -->` table in `rattle/metrics_{core,sketch,wire,ring}/README.md` to document the proven `no_more` zero-allocation boundaries.

## Related

- [Bump snek pin to Rattle Wave-1 intrinsics and native mir2llvm snek js](/quest/m0/bump-snek-pin-and-wasm32-cutover.md) - both rewrite `rattle/*/mir/*.sha256`, so whichever lands second merges `main` and reruns `snek prove --write` + `snek upload`
- [Revise metrics_query to AST/track v2 on metrics_core and drop Tier-1 regex](/quest/m1/query-v2-and-shared-core.md) - once landed, `metrics_query` can adopt the same `no_more` policy on `Plan::{authorize, matches_scope, matches_labels}` in a small follow-up
- [Prove metrics_sketch real-number bucket mapping and quantile error bounds](/quest/m0/sketch-real-analysis-and-error-proofs.md) - builds on `no_more` in `metrics_sketch::mapping`
- [Reshape metrics_ring with pooled overflow, string interning, unified histograms, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - preserves `no_more` on read and lookup paths

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux

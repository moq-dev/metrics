# [S] Cross-crate OOM-injection and byte-mutation verification harness

## Goal

Build a shared Rust adversarial test harness (`tests/common/`) and wire it across existing translated Rattle crates (`metrics_core`, `metrics_sketch`, `metrics_wire`, `metrics_query`, `metrics_ring`, `metrics_alert`, plus `metrics_block` and `metrics_promql` as they land) so every unproven `mir2rs`/`snek js`/host-allocator boundary is systematically tested under exhaustive fail-at-Nth-allocation OOM injection, structured byte-mutation/truncation fuzzing, and cross-target Rust-vs-wasm32 parity.

Non-goals: multi-node crash/clock/HA simulation over Tier 2/Tier 3 storage (`/quest/m2/deterministic-crash-and-ha-simulator.md`) or adding Cargo workspace manifests at the repo root (tests stay standalone `rustc --test` binaries invoked by `just test-crate`).

## Plan

Decided 2026-12-29 (maintainer, `/quest-plan`):
- ✅ **Split single-crate OOM/mutation harness (`[S]`, runs now) from `m2` crash/HA simulator (`[M]`):** Today only `metrics_sketch` and `metrics_alert` test injected OOM failures, and PR #54's byte-mutation harness immediately caught a real `verify` closing-magic bug. Factoring one shared harness across all crates now compounds verification immediately without blocking on `m2` storage crates (rejected: keeping ad-hoc per-crate LCG loops; bundling everything into one `[L]` quest).

- **Shared fail-at-Nth & counting `GlobalAlloc` module (`tests/common/alloc.rs`):**
  - Consolidate the counting allocator (`tests/ring.rs`) and fail-at-Nth OOM injector (`tests/sketch.rs`, `tests/metrics_alert.rs`) into one reusable module included by crate test binaries (`#[path = "common/alloc.rs"] mod alloc;`).
  - Sweep failure counts `0..N` across every allocating entry point (`Scope::parse`, `Grant::parse`, `ExpHistogram::{observe,merge,downscale,fold_zero}`, `Batch::{push_sample,push_event,encode,decode}`, `parse_authorized`/`decode_plan`/`decode_track`, `HotRing::{new,ingest,sweep}`, `Evaluator::{new,tick,replay_firing}`, `DispatchQueue::enqueue`, plus `metrics_block`/`metrics_promql` if already on `main`), asserting:
    - Zero aborts or panics on any failure point.
    - Clean typed allocation errors (for pre-v2 `HotRing::ingest`, which currently commits dedup before applying samples and returns `IngestReport` drops, verify zero panics/aborts and zero leaked bytes on drop now and leave an explicit hook enabled by `/quest/m1/ring-reshape-and-live-hooks.md` once `IngestOutcome::Backpressure` lands).
    - Zero leaked bytes (counting allocator returns to pre-call baseline on drop).
    - **Unchanged-on-failure state** for every transactional mutating API (`push_sample`, `push_event`, `observe`, `merge`, `tick`, `enqueue`, plus `HotRing::ingest` once ring v2 lands).
- **Structured byte-mutation, truncation, & differential-oracle module (`tests/common/fuzz.rs`):**
  - Provide a deterministic seeded PRNG mutator (fast default iteration count in gate CI, scalable via `METRICS_FUZZ_ITERS` for deep overnight sweeps, printing the reproducing seed on failure) applying prefix truncations, single/multi-bit flips, trailing-byte extensions, length-prefix amplification, and varint boundary mutations across golden frames, plans, and blocks.
  - Assert every mutated input either returns a typed error or decodes to a value that re-encodes and round-trips identically, and verify matching Rust (`mir2rs`) and wasm32 (`snek js`) digests across a shared adversarial corpus.
- **Verification & diff-scoped CI wiring:**
  - Add `"tests/common/**"` to `paths` for every `[tests.test-*]` task in `quest.toml` that includes `tests/common/` (and enforce that coverage in `tests/crates.mjs` so edits to `tests/common/` always trigger every consuming crate suite in diff-scoped CI).
  - Keep gate CI runtime fast on default budgets, verify `just test` passes across Rust and wasm32, and run a high-iteration `METRICS_FUZZ_ITERS=50000` pass before landing.

## Related

- [Deterministic crash, clock-jump, and HA simulation harness (tests/sim)](/quest/m2/deterministic-crash-and-ha-simulator.md) - extends adversarial verification to Tier 2/3 crash recovery, compaction, and HA failover
- [Rewrite metrics_ring v2: pooled overflow, string interning, fail-closed auth/dedup, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - exercises this shared harness on `HotRing` v2

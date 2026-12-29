# [S] Enforce proof-policy and repo-hygiene rules mechanically in CI

## Goal

Promote `AGENTS.md`'s proof-policy and repository-hygiene rules from prose into the fast mechanical `[tests.crate-coverage]` gate (`tests/crates.mjs`, `phase = "fast"`) so `unrestricted` allowances, fail-open blanket `fallible_allocations`, missing `#![never_panics]`/`#![total]`, missing `<!-- proven -->` README tables, stray root `Cargo.toml` files, and bespoke/unpinned `justfile` recipes fail CI immediately before merge.

Non-goals: refactoring `metrics_wire` (`/quest/m0/wire-typed-series-and-strict-schema.md`), `metrics_ring` (`/quest/m1/ring-reshape-and-live-hooks.md`), or `metrics_promql` (`/quest/m4/promql-evaluator-core.md`) inside this PR, or running the Rattle prover inside `tests/crates.mjs`.

## Plan

Decided 2026-12-29 (maintainer, `/quest-plan`):
- ✅ **Strict fast gate with explicit shrink-only grandfathering for pre-rewrite `metrics_wire` and `metrics_ring`:** PR #39 merged 10 `unrestricted` entries, a stray root `Cargo.toml`, and a duplicate `test-alert` recipe; PR #38 and draft PR #48 (`metrics_promql`) shipped blanket `[("", fallible_allocations)]`. Enforcing fail-closed `("", no_more)` immediately on all pure crates while temporarily grandfathering only `metrics_wire` and `metrics_ring` (and failing if a grandfathered crate already passes `no_more` or no longer exists) stops regressions at PR time without blocking `main` (rejected: baseline gate deferring `no_more` enforcement; keeping rules in prose/review).

- **Extend `tests/crates.mjs` mechanical checks:**
  - **Zero `unrestricted` allowances:** inspect every `rattle/*/specs/Allows.antt` (stripping `--` line comments) and fail if `unrestricted` appears anywhere.
  - **Fail-closed `("", no_more)` default on pure/sans-IO crates:** require every crate in `rattle/*` to have `specs/Allows.antt` with `("", no_more)` in `allowances`, except:
    - An explicit OS-facing crate allowlist (initially empty; future OS I/O libraries and binaries such as `metrics_store`, `metrics_server`, and `metrics_agent`) whose `Allows.antt` must declare `calls_named` and zero `unrestricted`.
    - An explicit shrink-only grandfather list strictly limited to `["metrics_wire", "metrics_ring"]`. Fail if any crate in the grandfather list already satisfies `("", no_more)` or no longer exists so the entry is deleted in the same PR that flips the crate.
  - **Mandatory crate attributes:** verify every pure/sans-IO crate's `src/lib.rt` and `src/main.rt` declare both `#![never_panics]` and `#![total]` (OS-facing crates in the allowlist still require `#![never_panics]`).
  - **`<!-- proven -->` README documentation:** verify every `rattle/*/README.md` contains a non-empty `<!-- proven -->` ... `<!-- /proven -->` block with at least one Markdown table row (`|`).
  - **Repo & `justfile` hygiene:**
    - Fail if a root `Cargo.toml` exists (prevents PR #39's regression and `kixel-ai/quest#2904` cache-key pollution).
    - Fail if `justfile` defines bespoke per-crate `test-<crate>:` recipes duplicating `just test-crate` (excluding `test-crate` itself and `test`), or invokes unpinned `nix build` / `nixpkgs#` commands (tools must be pinned in `flake.nix`).
- **Update `quest.toml` triggers:**
  - Expand `[tests.crate-coverage]` `paths` to include `rattle/*/specs/Allows.antt`, `rattle/*/src/lib.rt`, `rattle/*/src/main.rt`, `rattle/*/README.md`, `justfile`, and `Cargo.toml` so every relevant edit runs this fast check automatically.
- **Verification:**
  - Add negative self-tests (e.g. a small fixture check or `node tests/crates.mjs --self-test` run in `[tests.crate-coverage]`) confirming each failure mode triggers cleanly, and pass `nix develop .#check --command just check`.

## Required

- [Prune dead metrics_smoke crate and stale quest references](/quest/m0/prune-metrics-smoke-and-stale-refs.md) - deletes `metrics_smoke` rather than grandfathering its missing `Allows.antt` and `#![total]`
- [Polish metrics_core hot-path/layout gaps, tighten metrics_query Allows.antt, and drop stray test-alert recipe](/quest/m1/core-and-query-zero-alloc-polish.md) - removes `justfile`'s stray `test-alert` recipe and flips `metrics_query` to `("", no_more)`

## Related

- [Enforce typed series groups, non-negative counters, and strict schema in metrics_wire](/quest/m0/wire-typed-series-and-strict-schema.md) - flips `metrics_wire` to `("", no_more)` and removes it from the grandfather list
- [Rewrite metrics_ring v2: pooled overflow, string interning, fail-closed auth/dedup, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - flips `metrics_ring` to `("", no_more)` and removes it from the grandfather list
- [Proven PromQL parser, bounded NFA regex matcher, and vector evaluator (metrics_promql)](/quest/m4/promql-evaluator-core.md) - must flip to `("", no_more)` and pin `prometheus.cli` in `flake.nix` to satisfy this gate

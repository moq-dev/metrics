# [S] Enforce proof-policy and repo-hygiene rules mechanically in CI

## Goal

Promote `AGENTS.md`'s proof-policy and repository-hygiene rules from prose into the fast mechanical `[tests.crate-coverage]` gate (`tests/crates.mjs`, `phase = "fast"`) so `unrestricted` allowances, fail-open blanket `fallible_allocations`, missing `#![never_panics]`/`#![total]`, missing `<!-- proven -->` README tables, stray root `Cargo.toml` files, and bespoke/unpinned `justfile` recipes fail CI immediately before merge.

Non-goals: refactoring `metrics_wire` (`/quest/m0/wire-typed-series-and-strict-schema.md`), `metrics_ring` (`/quest/m1/ring-reshape-and-live-hooks.md`), or `metrics_promql` (`/quest/m4/promql-evaluator-core.md`) inside this PR, or running the Rattle prover inside `tests/crates.mjs`.

## Plan

Decided 2026-12-29 (maintainer, `/quest-plan`):
- ✅ **Strict fast gate with explicit shrink-only grandfathering for pre-rewrite `metrics_wire` and `metrics_ring`:** PR #39 merged 10 `unrestricted` entries, a stray root `Cargo.toml`, and a duplicate `test-alert` recipe; PR #38 and draft PR #48 (`metrics_promql`) shipped blanket `[("", fallible_allocations)]`. Enforcing fail-closed `("", no_more)` immediately on all pure crates while temporarily grandfathering only `metrics_wire` and `metrics_ring` (and failing if a grandfathered crate already passes `no_more` or no longer exists) stops regressions at PR time without blocking `main` (rejected: baseline gate deferring `no_more` enforcement; keeping rules in prose/review).

Decided 2026-12-30 (maintainer, `/quest-plan`):
- ✅ **Unblock this gate from PR `#47`, temporarily grandfather `metrics_query` until `#47` lands, ban module-wide `fallible_allocations` overrides, and clean up `test-alert`/`test-block`/`test-compact` immediately:** While this quest waited behind paused PR `#47`, PRs `#54` and `#60` added bespoke `test-block`/`test-compact` `justfile` recipes and bypassed fail-closed `("", no_more)` via 14 module-wide `("mod", fallible_allocations)` entries in each crate (28 total, leaving only 1 function proven `no_more` in `metrics_compact`). Unblocking this quest now, temporarily adding `metrics_query` to the shrink-only `no_more` grandfather list (removed when PR `#47` flips `metrics_query` to `("", no_more)`), deleting all remaining stray `test-<crate>` recipes here, and banning module-wide `fallible_allocations` prefixes (with shrink-only grandfathering for `metrics_block`/`metrics_compact`) stops drift before `metrics_ring` v2, `metrics_live`, `metrics_store`, and `metrics_promql` land (rejected: staying blocked behind PR `#47`; checking only for the string `("", no_more)`).

- **Clean up stray `justfile` recipes (`justfile`, `rattle/metrics_{block,compact}/README.md`):**
  - Remove any remaining bespoke `test-alert` (plus its dangling duplicate comment, if PR `#47` has not already dropped it), `test-block`, and `test-compact` recipes from `justfile` (keeping `test`, `test-crate`, and `bench-block`), and update `rattle/metrics_block/README.md` and `rattle/metrics_compact/README.md` `## Checks` lines to reference `just test-crate ...`.
- **Extend `tests/crates.mjs` mechanical checks:**
  - **Zero `unrestricted` allowances:** inspect every `rattle/*/specs/Allows.antt` (stripping `--` line comments) and fail if `unrestricted` appears anywhere.
  - **Fail-closed `("", no_more)` default on pure/sans-IO crates:** require every crate in `rattle/*` to have `specs/Allows.antt` with `("", no_more)` in `allowances`, except:
    - An explicit OS-facing crate allowlist (initially empty; future OS I/O libraries and binaries such as `metrics_store`, `metrics_server`, and `metrics_agent`) whose `Allows.antt` must declare `calls_named` and zero `unrestricted`.
    - An explicit shrink-only grandfather list strictly limited to `["metrics_query", "metrics_wire", "metrics_ring"]` (omitting any crate already flipped to `("", no_more)` when this runs, and failing if a grandfathered crate already satisfies `("", no_more)` or no longer exists so PR `#47`, PR `#53`, and `ring-reshape` each drop their entry in the same PR that flips the crate).
  - **No module-wide `fallible_allocations` overrides on pure crates:** inspect every `("prefix", fallible_allocations)` entry in every pure crate's `specs/Allows.antt` and fail if `prefix` lacks a `::` separator (i.e. exempts an entire module or crate rather than naming specific allocating/dropping items), except an explicit shrink-only grandfather list strictly limited to `["metrics_block", "metrics_compact"]` (plus crates already in the `no_more` grandfather list). Fail if any grandfathered crate no longer has module-wide `fallible_allocations` entries so `/quest/m2/block-and-compact-boundary-hardening.md` removes them cleanly.
  - **Mandatory crate attributes:** verify every pure/sans-IO crate's `src/lib.rt` and `src/main.rt` declare both `#![never_panics]` and `#![total]` (OS-facing crates in the allowlist still require `#![never_panics]`).
  - **`<!-- proven -->` README documentation:** verify every `rattle/*/README.md` contains a non-empty `<!-- proven -->` ... `<!-- /proven -->` block with at least one Markdown table row (`|`).
  - **Repo & `justfile` hygiene:**
    - Fail if a root `Cargo.toml` exists (prevents PR `#39`'s regression and `kixel-ai/quest#2904` cache-key pollution).
    - Fail if `justfile` defines bespoke per-crate `test-<crate>:` recipes duplicating `just test-crate` (excluding `test-crate` itself and `test`), or invokes unpinned `nix build` / `nixpkgs#` commands (tools must be pinned in `flake.nix`).
- **Update `quest.toml` triggers:**
  - Expand `[tests.crate-coverage]` `paths` to include `rattle/*/specs/Allows.antt`, `rattle/*/src/lib.rt`, `rattle/*/src/main.rt`, `rattle/*/README.md`, `justfile`, and `Cargo.toml` so every relevant edit runs this fast check automatically.
- **Verification:**
  - Add negative self-tests (e.g. a small fixture check or `node tests/crates.mjs --self-test` run in `[tests.crate-coverage]`) confirming each failure mode (including module-wide `fallible_allocations` prefixes) triggers cleanly, and pass `nix develop .#check --command just check`.

## Related

- [Polish metrics_core hot-path/layout gaps, tighten metrics_query Allows.antt, and drop stray test-alert recipe](/quest/m1/core-and-query-zero-alloc-polish.md) - flips `metrics_query` to `("", no_more)` and removes it from the grandfather list
- [Enforce typed series groups, non-negative counters, and strict schema in metrics_wire](/quest/m0/wire-typed-series-and-strict-schema.md) - flips `metrics_wire` to `("", no_more)` and removes it from the grandfather list
- [Rewrite metrics_ring v2: pooled overflow, string interning, fail-closed auth/dedup, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - flips `metrics_ring` to `("", no_more)` and removes it from the grandfather list
- [Harden metrics_block and metrics_compact with typed core boundaries and function-level Allows.antt](/quest/m2/block-and-compact-boundary-hardening.md) - removes module-wide `fallible_allocations` overrides from `metrics_block` and `metrics_compact` and removes them from the grandfather list
- [Proven PromQL parser, bounded NFA regex matcher, and vector evaluator (metrics_promql)](/quest/m4/promql-evaluator-core.md) - requires this gate before landing so `metrics_promql` ships with function-level `("", no_more)` and pinned `prometheus.cli`

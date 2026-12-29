# [S] Prune dead metrics_smoke crate and stale quest references

## Goal

Delete the bootstrap-only `rattle/metrics_smoke` crate (`increment(u8) -> u16`), its Rust/wasm32 test wrappers, and its `[tests.test-smoke]` CI task now that real crates exercise the full proof and codegen pipeline, update `README.md` and `CONTRIBUTING.md` examples to use `metrics_core`, and clean any remaining stale references to deleted quests.

Non-goals: modifying any production Rattle crate's behavior or adding the mechanical CI policy gate (`/quest/m1/mechanical-proof-and-hygiene-gate.md`).

## Plan

Decided 2026-12-29 (maintainer, `/quest-plan`):
- ✅ **Delete `rattle/metrics_smoke` outright instead of maintaining or grandfathering it:** Six production crates (`metrics_core`, `metrics_sketch`, `metrics_wire`, `metrics_ring`, `metrics_query`, `metrics_alert`) already gate `snek prove`, `mir2rs`, and `snek js`; keeping `metrics_smoke` (which lacks `specs/Allows.antt` and crate-level `#![total]`) only adds CI noise and special cases (rejected: keeping `metrics_smoke` around as a minimal example).

- **Delete dead smoke crate & tests:**
  - Remove `rattle/metrics_smoke/`, `tests/smoke.rs`, `tests/smoke.mjs`, and `[tests.test-smoke]` from `quest.toml`.
- **Update docs & clean stale quest references:**
  - Remove the `metrics_smoke` row from `README.md`.
  - Update `CONTRIBUTING.md` (`just check-proof` and `just explain` examples) to reference `metrics_core` instead of `metrics_smoke`.
  - Remove any remaining stale plain-text references to deleted quests (such as `/quest/m4/alert-engine-core.md` in `quest/m4/promql-compat-and-alerts.md` if still present).
- **Verification:**
  - Run `nix develop --command just ci --all` on Linux (including `quest check`, `[tests.crate-coverage]`, `[tests.prove]`, and `[tests.published]`).

## Related

- [Enforce proof-policy and repo-hygiene rules mechanically in CI](/quest/m1/mechanical-proof-and-hygiene-gate.md) - gates every remaining crate cleanly without grandfathering `metrics_smoke`

## Hosts

- linux - verifying `[tests.prove]` and `[tests.published]` after deleting a Rattle crate requires Linux

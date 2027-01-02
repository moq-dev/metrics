# [S] Move full proofs off main once published packages are tied to their sources

## Goal

`main` merges no longer run the full `snek prove --check`, and still can't land source that nobody proved: `[tests.published]` fails unless the published package was made from exactly the committed sources. The nightly and release-gate run keeps proving all 17 crates from scratch.

Non-goals: weakening any proof, spec or `Allows.antt`, or moving any other check ([Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate](/quest/m3/ci-trim-main-merge-queue.md)).

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` vision update `kixel-ai/quest#3220`):
- ✅ **Move the full proof run (140–366 s on ARM64) to nightly and release-gate, but only after `snek` closes the gap in `snek upload --check`** (rejected: accepting the gap until the next nightly; proving affected crates on every merge, which still costs minutes for a core crate).

The gap, reproduced on `metrics_ring` in a throwaway clone: the check refuses changed source, and source with an edited `mir/sources.sha256`, since `mir/rpkg.sha256` lists that file's digest. But it passes once the digest in `mir/rpkg.sha256` is edited too, with the old package and unproved source.

Steps:
- Bump the `snek` pin to a version whose `upload --check` requires a receipt that ties each package to its sources. Upload receipts for the current packages.
- Repeat the three edits above and confirm that each one fails `[tests.published]`. Record the output in `## Validation`.
- Move `[tests.prove]` to `tier = "release-gate"`, and keep `[tests.published]` in `gate` and `just prove` as it is.
- Have `tests/crates.mjs` require `[tests.published]` in `gate` and `[tests.prove]` in `release-gate`, each with a self-test case.
- Update `CONTRIBUTING.md` and any crate README that says the merge queue proves every crate.
- Pass `nix develop --command just ci --all --no-cache` on ARM64 and record the time before and after.

## Waiting

- kixel-ai/snek: release an `upload --check` that requires a source receipt ([snek#1075](https://github.com/kixel-ai/snek/issues/1075)); check that the issue is closed and the fix is in a release
- kixel-ai/dotfiles: admit `nightly.yml` to the async runners ([dotfiles#2319](https://github.com/kixel-ai/dotfiles/issues/2319)) and confirm a green `prove` in a `workflow_dispatch` run on `main`

## Required

- [Add async nightly.yml and release-gate workflow for proofs, --o3, wasm32 parity, deep fuzz, and soak](/quest/m3/ci-nightly-and-release-gate.md) - runs the full proof first

## Related

- [Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate](/quest/m3/ci-trim-main-merge-queue.md) - edits the same tasks and guards
- [Canonicalize crate deps order and tighten quest.toml gate reservations](/quest/m3/ci-canonical-deps-and-gate-reservations.md) - shortens `prove` while it stays on `main`

## Hosts

- linux - times the ARM64 gate and repeats the forged edits

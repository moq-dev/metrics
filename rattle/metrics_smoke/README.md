# Rattle smoke test

`metrics_smoke` is a minimal Rattle crate that verifies the end-to-end proof and codegen pipeline.
`increment` widens a `u8` to `u16` before adding one so `255` yields `256` without overflow; `main` calls it so Rattle retains it in the MIR.

## Proven vs. tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| `metrics_smoke` never panics and `increment` terminates with the exact successor of every byte. | **Proven** by Rattle for the MIR of [src/main.rt](src/main.rt) with the pinned standard library. |
| The generated Rust and both JavaScript bindings return that successor. | **Tested** on all 256 inputs in [Rust](../../tests/smoke.rs) and [Node.js](../../tests/smoke.mjs). |
<!-- /proven -->

The proof ends at MIR and uses no allocation, network, storage, or foreign-function allowances. Translation (`mir2rs`, `snek js`, `mir2llvm`) and target runtimes are tested, not proven.

## Checks

Run `just prove` on Linux to verify the proof and committed MIR hashes, and `just test` to test the generated Rust (`mir2rs`), WasmGC (`snek js`), and LLVM wasm32 (`mir2llvm-web`) targets.
While `flake.lock` predates [the upstream wasm32 switch](https://github.com/kixel-ai/snek/issues/568), the Nix shell builds `mir2llvm-web` separately.

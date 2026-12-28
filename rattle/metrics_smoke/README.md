# Rattle smoke test

`increment` widens a byte to 16 bits before adding one. The largest input, 255, must yield 256.
The program calls it from `main` so Rattle includes it in the MIR.

<!-- proven -->
| Claim | How we know |
| --- | --- |
| `metrics_smoke` never panics and `increment` terminates with the exact successor of every byte. | **Proven** by Rattle for the MIR of [this program](src/main.rt) with the pinned standard library. |
| The generated Rust and both JavaScript bindings return that successor. | **Tested** on all 256 inputs in [Rust](../../tests/smoke.rs) and [Node.js](../../tests/smoke.mjs). |
<!-- /proven -->

`just prove` checks the proof and hashes on Linux. `just test` uses that same MIR for `mir2rs`, `snek js` (WasmGC) and `mir2llvm` (wasm32).
Until [the upstream switch](https://github.com/kixel-ai/rattle2/issues/568), the Nix shell builds the wasm32 generator separately.
The proof ends at MIR. It covers neither translation nor the compilers and runtimes that execute the generated code.

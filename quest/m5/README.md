# m5: zero-Rust completion — pure-Rattle zstd, native Rattle tests & benchmarks, and Rust toolchain retirement

## Goal

Eliminate every remaining hand-written `.rs` file in `moq-dev/metrics` (FFI shims, benchmarks, and contract/OOM/fuzz/crash test harnesses) by adopting pure-Rattle RFC 8878 Zstandard and native Rattle test/benchmark execution via `snek`, removing `rustc`/`rustfmt` from dev and CI gates, and enforcing zero permanent Rust in `tests/crates.mjs` while preserving `snek rs materialize` for publishing generated Rust crates where external consumers need them.

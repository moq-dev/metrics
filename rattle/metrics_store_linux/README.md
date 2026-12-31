# Shared block cache

`metrics_store_linux` has the [`BlockCache`](../metrics_store/README.md) of `metrics_store` behind a `std::sync::RwLock`, for servers whose threads share one. It does no I/O. The files of the store are written by the Rust in [native_ffi](../metrics_store/native_ffi), until [issue 94](https://github.com/moq-dev/metrics/issues/94) moves them here.

`get` takes the lock for writing, since it notes when a block was last used.

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Nothing here panics or has undefined behavior. | **Proven** by Rattle for the MIR of [src](src). |
| `new` ends. | **Proven.** The other methods wait for a lock and are `#[partial]`, so they end only if other threads let go of it. |
| The cache stays within its budget while threads share it. | **Tested** with threads that insert and look up at once. |
<!-- /proven -->

Rattle's `std::sync` doesn't promise that a lock never allocates, so [Allows.antt](specs/Allows.antt) allows the methods here `allocations` rather than only fallible ones. The cache's own allocations are fallible, as `metrics_store` proves.

`just test-crate metrics_store_linux metrics_store_linux --native-only` runs the tests.

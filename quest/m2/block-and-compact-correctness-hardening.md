# [M] Fix metrics_compact planner/retention/rollup bugs and metrics_block validation, rounding, and O(P^2) page-scan bugs

## Goal

Fix the verified high- and medium-severity correctness, starvation, validation, rounding, and quadratic-DoS bugs in `rattle/metrics_compact` and `rattle/metrics_block` (plus their specs and `ffi/zstd.rs`) so Tier 2/3 storage and background compaction never starve merges, corrupt sums or rounded integers, accept duplicate cross-page events or inconsistent footers, or suffer $O(P^2)$ / decompression-bomb DoS.

Non-goals: changing the on-disk block magic/version unnecessarily beyond canonicality/validation tightening, or adding `metrics_store` query-layer features.

## Plan

- **`metrics_compact` planner, retention, and rollup fixes (`rattle/metrics_compact/src/{plan,retain,rollup,merge,samples}.rt`):**
  - **Fix permanent merge starvation (`plan.rt:198, 206-218, 359-362`):** blocks sized in `(limits.bytes / fanout, limits.bytes)` can never accumulate `fanout` inputs under `limits.bytes`, so `add_task` drops every batch forever. Emit a merge task when `inputs.len() >= 2` and the batch was cut by `more > limits.bytes` (or cap eligible merge input size explicitly at `limits.bytes / fanout` and document the target block-size invariant).
  - **Fix partially overlapping `is_own` merge poison (`plan.rt:185-221`):** track `picked: Provenance` per open merge batch in `plan_merges` and skip blocks where `picked.shares_with(&block.provenance)` (matching `plan_rollup` at `plan.rt:158`) so two partially overlapping `is_own` blocks cannot poison an entire `(tier, partition, level)` group with repeated `CompactError::Partial`.
  - **Fix late gauge/event dedup bypass (`plan.rt:253-270`):** in `Catalog::known`, drop the global `self.is_own(at)` filter and select all overlapping `Raw` blocks where `done.covers(&block.provenance)` (deduplicating exact-duplicate provenances locally within the covered subset) so a stranded superset raw block shadowing a rolled-up raw block cannot cause late gauge/event double-counting.
  - **Fix stranded-block retention leak (`retain.rt:159-174`):** recognize stranded `Raw` (`minutes.shares_with(sources) && !minutes.covers(sources)`) and stranded `OneMinute` blocks so they can be pruned once their own tier's retention expires without waiting for `hour_ms` (or forever when `hour_ms == u64::MAX`) and without pinning covered `OneMinute` blocks.
  - **Reject forged `IntRollup.sum` at block decode without breaking commutative-monoid associativity:** keep `merge_ints`'s proven associative `wrapping_add` (`rollup.rt:116-128`, `proofs/Rollup.antt` `merged-assoc`) intact — fewer than `2^64` valid `i64` samples can never overflow `i128` — and instead reject impossible sums at decode time in `metrics_block`'s `IntRollup::is_possible` (`(count as i128) * (min as i128) <= sum <= (count as i128) * (max as i128)`) so forged blocks cannot feed impossible sums into compaction.
  - **Strengthen `specs/Retain.antt` (`MayGo`) and harden `Merger`/`Samples`:** tighten `MayGo` (`specs/Retain.antt:46-50`) to eliminate the trivial `window_ms = 0` witness and prove no-resurrection (`!any_of(visible, &block.replaces)`); replace the linear head scan in `Merger::next` (`merge.rt:220-252`) with a min-heap / tournament selection ($O(C \log H)$); validate `resets` and `start_ms <= ts_ms` eagerly in `Samples::push` (`samples.rt:37-62`).
- **`metrics_block` validation, rounding, $O(P^2)$ index, and `ffi/zstd.rs` fixes (`rattle/metrics_block/src/{build,scaled,index,select,page,block,columns,chunk,bindings}.rt`, `ffi/zstd.rs`):**
  - **Reject cross-page duplicate `EventKey`s (`build.rt:98, 329-343`):** enforce strictly ascending `EventKey` across all sorted events before splitting into event pages, returning `BlockError::NonCanonical` on duplicates regardless of `page_items`.
  - **Fix `Values::rounded` / `nearest` (`scaled.rt:38-44, 84-93`):** for `|scaled| >= 2^52` (`4503599627370496.0`), cast directly without adding `±0.5` (fixing +1/-1 corruption on odd integers in `[2^52, 2^53)`); for `|scaled| < 2^52`, compare exact `frac = scaled - (trunc as f64)` against `±0.5` (fixing `0.5 - ulp/2` mis-rounding to `1`).
  - **Tighten hostile footer, chunk, and column validation:**
    - `index.rt:81-95` & `specs/Index.antt:102-107`: reject overlapping same-series chunks (`last.last_ms >= next.first_ms`), enforce `Codec::Raw => stored_len == raw_len`, require `page.items > 0` and monotonic `EventSpan` scopes on event pages, and validate `postings` against `headers` (or filter matched headers against `query.labels` in `select.rt:201-212`).
    - `columns.rt:130-163, 418-421` & `specs/Columns.antt:47-56, 111`: reject non-canonical `get_changed` (even `change`, `change == 0`, or shifted-out high bits), non-canonical `Starts::get` tags / zero deltas, and non-canonical `Ids::get` `same == false` with equal value.
    - `chunk.rt:338-405` & `specs/Chunk.antt`: enforce `latest.start_ms <= Some(latest.ts_ms)` in `Chunk::is_valid`.
    - `bindings.rt:33-53`: include per-element container/struct overhead in `Index::decoded_heap_bytes` so cache admission does not underestimate heap use by ~10x on tiny strings.
  - **Eliminate $O(P^2)$ page scanning (`block.rt:147-156`, `page.rt:114-152`):** precompute `page_offsets` and `granule_starts` prefix sums on `Index` creation/open so `Index::extent`, `Index::granule`, `Index::chunks`, and `Index::place` run in $O(1)$ / $O(\log P)$.
  - **Harden `ffi/zstd.rs:20-55`:** reject `raw_len > MAX_PAGE_BYTES` and `stored.is_empty()`, check `ZSTD_getFrameContentSize(stored)` before allocating, and check `room == 0` in `compress`.
- **Verification:**
  - Add direct unit and OOM-sweep tests for `metrics_compact::Samples` (currently zero tests) plus regression tests in `tests/metrics_compact.rs` and `tests/metrics_block.rs` (and wasm32 parity suites) covering every bug above: merge starvation at `(bytes/fanout, bytes)`, overlapping `is_own` merge batches, stranded-superset late dedup, stranded-block pruning, impossible `IntRollup.sum` decode rejection, cross-page duplicate `EventKey`, `Values::rounded` on `2^52 + 1` / `-(2^52 + 1)` / `0.5 - ulp/2`, hostile footer/column inputs, and `ffi/zstd.rs` edge cases.
  - Regenerate and upload MIR for `metrics_block`, `metrics_compact`, and affected downstream crates; pass `nix develop --command just ci`.

## Related

- [Fix metrics_store clock/admit bugs, O(N) dedup DoS, BlockCache eviction, and native_ffi edges](/quest/m2/store-durability-and-cache-hardening.md) - shares `zstd` FFI guard and consumes `metrics_block`/`metrics_compact`
- [Deterministic crash, clock-jump, and HA simulation harness (tests/sim)](/quest/m2/deterministic-crash-and-ha-simulator.md) - validates compaction and retention invariants under seeded histories

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux

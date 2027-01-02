# [M] Finish flat block arenas and portable digest and scan throughput

## Goal

Finish the format-neutral MB04 work from [#184](https://github.com/moq-dev/metrics/pull/184). Keep byte-for-byte compatibility and all existing Rattle proofs. The outstanding targets on the frozen `just bench-block` are ≤0.8 ms to open 40,000 series, ≥180 M samples/s on one core, and ≥420 MB/s for portable SHA-256.

## Plan

Decided 2027-01-02. `Maintainer:` selected the full hot-path physics suite in `/quest-plan`. `Orchestrator:` split format-neutral codec, digest and arena work from the MB05 format bump. [#184](https://github.com/moq-dev/metrics/pull/184) keeps the original targets open for the arena and throughput work. It preserves the wire format and implements the CRC speedup with 16 slices after eight narrowly missed the target.

- Agent: Keep the local SHA implementation for [#164](https://github.com/moq-dev/metrics/issues/164). Five alternating portable runs on Intel Core Ultra 7 270K Plus put the shared crate at `dcf2993c369e` at 423 MB/s (422–427) versus local 325 (324–328) after #183. This meets the speed threshold but the shared crate lacks `core::simd::sha256` rounds. Recheck both adoption conditions if the pin changes.
- Agent: Small label lists already sort in place. In the pinned Rattle library, `core/src/slice/sort/stable.rt` returns zero from `spare_len` and calls `insertion_sort` through length 20. `Slots::try_with_capacity(0)` leaves the empty vector unallocated.

- Ask the maintainer whether the server proof may assume that libzstd initializes the entire prefix it reports on success. Writing into uninitialized slots requires that assumption. [The implementation in #184 at 6fec4c84](https://github.com/moq-dev/metrics/commit/6fec4c84d23ea14e3cc9a90c481a5e25ec34d7cf) saved 30.0 ms (19.6%) over 1,024 round trips of 1 MiB of zeros with workspace reuse on both sides. Five alternating pairs on Intel Core Ultra 7 270K Plus took 152.8 ms (151.2–154.9) with zero-fill and 122.8 ms (120.5–131.2) with slots.
- Replace the dictionary's individual strings with one UTF-8 arena and u32 offsets. Store header labels in a single `Vec<LabelId>` with spans. Preserve branded dictionary lookups, lexicographic ordering by label contents, and the ability to read header and page slices in the store and compactor. Account for the actual capacities in `decoded_heap_bytes`. Check allocations on the 40,000-series fixture, where opening still makes 45,036 allocation calls.
- Combine header decoding, validation and construction of the uncertain-header directory. Order, scope and disjointness already share a walk. Preserve the `valid_index`, directory, page, column and `Sealed` proofs, including hostile counts and malformed postings. Exercise the existing allocation refusal, heap-limit, differential and wasm32 tests.
- Improve portable `core::simd::sha256` lowering and page decoding. On Intel Core Ultra 7 270K Plus the 1,040,958-byte footer alone took 3.19 ms to hash. Verifying stored pages took 11.19 ms and decoding pre-decompressed chunks took 19.13 ms. The scan target allows 13.33 ms overall. Do not skip authentication. Recheck the ≥1,500 MB/s native goal when [SHA instructions become available](https://github.com/kixel-ai/snek/issues/869).
- Keep only measured gains over at least five alternating gated pairs, with median and range. A separate precision pass for decimal columns and skipping the unused tail schedule groups both lost their first comparisons. Preserve minimal bit-exact precision and fallible allocation if revisiting them.
- Regenerate and publish affected MIR and run `nix develop --command just ci`.

## Closes

- [Use the shared SHA-256 implementation if it meets the adoption criteria](https://github.com/moq-dev/metrics/issues/164)

## Related

- [Upgrade blocks to MB05 with compressed delta footers and selective chunk decoding](/quest/m3/perf-block-mb05-footer-and-selective-decode.md) - separate format change

## Hosts

- linux - Rattle proofs, MIR and benchmarks

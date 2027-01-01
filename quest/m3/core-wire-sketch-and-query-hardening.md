# [S] Fix metrics_wire, metrics_sketch, metrics_core, and metrics_query validation, DoS, and proof-claim gaps

## Goal

Close the verified validation, memory-amplification, edge-case math, README proof-claim, and test-coverage gaps across the four foundational crates (`rattle/metrics_wire`, `rattle/metrics_sketch`, `rattle/metrics_core`, and `rattle/metrics_query`) before exposing them in `moq-metrics` (`m3`) and the Rust/WASM SDKs (`m4`).

Non-goals: changing wire v4 or query v3 formats incompatibly for valid inputs, or discharging the deferred codec-level v4 encode/decode inverse proof.

## Plan

- **`metrics_wire` validation, DoS hardening, and proof-table honesty (`rattle/metrics_wire/`):**
  - **Validate dictionary entries (`codec.rt:696-708`):** require `valid_text(&text, MAX_SCOPE_BYTES)` inside `get_dictionary` so empty strings, NUL bytes, and Unicode control characters are rejected on decode (matching `README.md:13` and `dictionary.rt:2`'s NUL-free assumption); reject unreferenced dictionary entries if canonicality requires all entries be used (or document/enforce consistently).
  - **Reject invalid `Temporality` on `EndOfSeries` (`model.rt:198-206, 272-293`):** reject `Temporality::Delta { .. }` (including `window_ms: 0`) in `MetricSample::new` for `SampleValue::EndOfSeries` (requiring `new_typed` as the doc comment already states) and remove dead `Temporality::check`.
  - **Eliminate ~5,000x truncated-frame memory amplification (`codec.rt:211-708`):** check `count <= (data.len() - *at) / MIN_WIRE_BYTES_PER_ITEM` (returning `WireError::Truncated`) before calling `try_reserve_exact(count)` in `get_runs`, `get_labels`, `get_points`, `get_fields`, `get_groups`, `get_events`, and `get_dictionary`; cap `get_runs` inside `get_histogram` (`codec.rt:346-358`) by `cap.get() as usize` rather than `MAX_HISTOGRAM_RUNS`.
  - **Fix `README.md:61` `<!-- proven -->` overclaim and prune ~500 lines of dead specs:** add Tier-A `ghost valid` invariants (`RunId { value != 0 }`, `Label` peer-key confinement, `Labels`/`Event` bounds) and failure-immutability `ensures { result ≡ Err e → self.new ≡ self.old }` on `Labels::insert`, `Event::insert_field`, `Batch::push_sample`, and `Batch::push_event` — or update `README.md:61` to match what MIR actually proves — and delete dead `specs/Records.antt`, `specs/Wire.antt`, unused `specs/Values.antt:1-236`, and stale `ghost` imports (`codec.rt:7-15`, `model.rt:5-6`, `dictionary.rt:8`).
  - **Clean up allocations, error codes, and `Allows.antt`:** validate `parse_scope` (`model.rt:113-118`) via `Scope::parse` and validate `labels`/`(kind, value)` before allocating `scope`/`name` in `MetricSample::new*`; avoid double allocations in `get_labels`/`get_fields` and duplicate binary searches in `get_groups`/`get_points`; align `Event::validate` (`model.rt:643`) to `WireError::Limit`, document or tighten `-0.0` float counter canonicalization (`codec.rt:390`), drop dead `EndOfSeriesPoint.start_ms` (`model.rt:370`), prune unnecessary `impl-PartialEq`/`SamplePoint::impl-Drop` entries from `specs/Allows.antt`, and return `Some(Ok(decoded))` in `cases::round_trip` (`cases.rt:55-68`).
- **`metrics_sketch` edge-case & parity fixes (`rattle/metrics_sketch/`):**
  - **Fix `combine` empty-sum overflow (`exp.rt:662-663`):** check `if count_total == 0 { Finite::zero() }` **before** `Finite::new(sum).ok_or(SketchError::Overflow)?` so `sub_delta` with equal counts and `a.sum = f64::MAX, b.sum = -f64::MAX` canonicalizes to `+0.0` as `README.md:16` promises instead of returning `Overflow`.
  - Validate slices in `ExpHistogram::from_runs` (`exp.rt:111-125`) before copying so malformed inputs under OOM return `InvalidRuns`/`InvalidBounds` instead of `Allocation`; remove `exp::ExpHistogram::impl-PartialEq` from `specs/Allows.antt:10`; fix stale `Finite` prose in `README.md:36`.
- **`metrics_core` & `metrics_query` polish (`rattle/metrics_core/`, `rattle/metrics_query/`):**
  - `metrics_core`: strengthen `NonNegativeFinite::new` (`number.rt:55-63`) with `ensures accepts` + value relation, connect `SeededState::epoch` (`hash.rt:139-145`) to `specs::Sip::epoch`, add failure-immutability `ensures` to `put_varint`, align `main.rt`/`lib.rt` exports (`valid_scope`, `encode_varint`, `Varint`), and document `scope::at_boundary`'s valid-scope-prefix precondition (keeping it public on `&str` so `metrics_ring/src/place.rt:467` stays zero-alloc).
  - `metrics_query`: fix `parse_scope` (`parse.rt:121-125`) falling back to `Exact` (or clearly disallowing unescaped `"overflow("` in scopes) so valid `Exact` scopes like `"overflow(foo"` are not stolen; reject `"0."`/`"1."` in `parse_quantile` (`parse.rt:260-266`); guard `out.len() >= max` before pushing `''` in `Tokens::quoted` (`parse.rt:176-186`); enforce or document pipeline stage ordering (`parse.rt:38-102` vs `README.md:18`); propagate grant-confinement / structural-bound `ensures` on `decode_plan`, `decode_track`, `parse_authorized`, `Plan::new`, and `canonical_bytes`/`track_name`.
- **Verification:**
  - Fix the vacuous `None == None` OOM immutability checks for `Labels::insert` and `Event::push_field` in `tests/metrics_wire.rs:629-666`; add `quantile` to `metrics_sketch`'s 1,000-script Rust↔wasm32 parity corpus; add OOM malformed-input and SipHash parity tests in `tests/core.{rs,mjs}` plus regression tests for every bug above.
  - Regenerate and upload MIR for affected crates and pass `nix develop --command just ci`.

## Related

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - exposes wire and query parsing to network peers
- [Zero-divergence browser and JS WASM SDK (`metrics_sdk` and `@moq/metrics`)](/js/metrics/README.md) - compiles `metrics_core`, `metrics_wire`, `metrics_sketch`, and `metrics_query` to wasm32
- [Zero-divergence Rust emitter and query SDK (moq-metrics-client)](/quest/m4/rust-client-sdk.md) - wraps these foundation crates for Rust callers

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux

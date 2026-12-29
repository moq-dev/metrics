# [M] Deterministic crash, clock-jump, and HA simulation harness (tests/sim)

## Goal

Build a deterministic, seeded simulation harness (`tests/sim/`) that drives the sans-IO `metrics_ring`, `metrics_live`, `metrics_block`, `metrics_compact`, `metrics_store`, and `metrics_alert` cores under synthetic `SIGKILL` crashes, stalled `fsync`s, clock jumps, partial Tier 3 compactions, asymmetric dual-push HA shedding, and active/standby alert failovers against an in-memory reference oracle — verifying operational blast-radius containment before assembling and deploying `moq-metrics`.

Non-goals: single-crate OOM-injection and byte-mutation testing (`/quest/m1/cross-crate-oom-and-mutation-harness.md`), live OS socket/relay soak testing (`/quest/m3/native-server-and-http.md`, `/quest/m3/moq-query-tracks.md`), or adding Cargo workspace manifests at the repo root.

## Plan

Decided 2026-12-29 (maintainer, `/quest-plan`):
- ✅ **Add a deterministic seeded storage/HA simulator ahead of `moq-metrics` server deployment:** Fault classes across `m2`/`m3` (`SIGKILL` mid-flush or mid-recovery, stalled `fsync` ambiguous retries, crash-superseded Tier 3 `replaces` blocks, `ClockJump` leaps, dual-push asymmetric shedding, and primary/standby alert failover) are subtle and expensive to reproduce via live integration tests alone. A deterministic virtual clock + virtual FS + virtual `ObjectStore` simulator finds and reproduces bugs by seed in milliseconds (rejected: relying only on ad-hoc per-crate integration tests).

- **Deterministic fault-injecting simulation environment (`tests/sim/`):**
  - Single-threaded seeded driver controlling:
    - **Virtual clock:** monotonic ticks, jitter, out-of-order late arrivals, and sudden `CollectorTime` leaps exercising `IngestOutcome::ClockJump` pause/flush/`advance_clock`/resume.
    - **Crash-capable virtual filesystem:** implement the thin panic-free `DiskOps` / `LogStore` seam specified in `/quest/m2/object-store-cold-tier.md` to inject torn writes, un-`fsync`ed temp files and directory renames dropped on simulated `SIGKILL`, stalled/failing `fsync` after `DurableFrameLog` append (verifying no definite shed is emitted without durable truncation/tombstone), and repeated crashes mid-recovery across outages longer than `hot_window`.
    - **Fault-injecting `ObjectStore`:** delayed deletes leaving superseded `replaces` rollup inputs visible alongside compacted outputs, transient read/write errors, and conditional-create (`If-None-Match: *`) races.
    - **Dual-push HA & alert failover topology:** two independent collector instances with asymmetric load shedding (node A ACKs while node B sheds) and active/standby `metrics_alert` primary heartbeat loss/rejoin.
- **Reference oracle & invariant checks (verified after every seed):**
  - **Exact Delta conservation (mode-aware):** under `DurabilityMode::DurableFrameLog`, total acknowledged integer counter increases and histogram observation counts across Tier 3 + Tier 2 + Tier 1 (including overflow folding, crash recovery, and `raw` → `1m` → `1h` rollups) match the brute-force reference oracle identically; under `DurabilityMode::HaMicroBlockOnly`, verify single-node `SIGKILL` loss is strictly bounded to at most one unsealed flush window while the surviving HA peer preserves the full acknowledged stream.
  - **Zero fake cumulative spikes:** restarts, unknown-start scrapes, tombstone evictions, and historical backfills never double-count or fabricate increases.
  - **Crash-safe `replaces` & boundary handoff:** no double-counting of superseded rollup inputs and zero duplicate or skipped timestamps across Tier 3 → Tier 2 → Tier 1 → `metrics_live` handoff.
  - **Per-tenant fault isolation & `DataQuality` honesty:** Tenant A's overflow, cardinality shedding, or mixed-kind writes never degrade Tenant B's `DataQuality` or Delta totals.
  - **HA alerting delivery & failover bounds:** on deduping webhooks (`DedupKey`: PagerDuty, incident.io), verify exact single incident identity across primary/standby failover; on non-deduping webhooks (e.g. Discord), verify zero lost incidents, zero duplicate pages for incidents with `fired_at <= last_primary_heartbeat`, and at most one bounded duplicate only for incidents delivered after `last_primary_heartbeat` before a primary crash (matching `Evaluator::replay_firing`'s settled contract).
- **CI integration & verification:**
  - Add a fast gate task in `quest.toml` (e.g. 64 seeds by default, scalable via `METRICS_SIM_SEEDS` for deep overnight runs, printing the failing seed and event trace on any mismatch) and run a 1,000-seed sweep before landing.

## Required

- [Unified 3-tier range query reader and live handoff (metrics_store)](/quest/m2/three-tier-range-reader.md) - completes the sans-IO 3-tier storage, compaction, and live-handoff stack driven by the simulator

## Related

- [Cross-crate OOM-injection and byte-mutation verification harness](/quest/m1/cross-crate-oom-and-mutation-harness.md) - sibling single-crate adversarial harness
- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - inherits verified crash-recovery and `ClockJump` behavior
- [Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI](/quest/m4/promql-compat-and-alerts.md) - shares deterministic alert HA failover scenarios

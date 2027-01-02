# [M] Remember what retention expired so a backward restart never answers it as empty

## Goal

After a restart under an earlier wall clock, a query over data that retention already deleted gives `ResolutionUnavailable` instead of an empty answer that looks exact. Everything still stored stays queryable, also after a run on a far-future clock.

Non-goals: changing retention windows or when a block may go, recovering expired data, or changing the block, log, flush or checkpoint formats.

## Plan

Decided 2027-01-01 (orchestrator, `/quest-import`) and 2027-01-02 (`Orchestrator:`, `/quest-plan` advice from `claude-opus-5-6` on per-tenant isolation):
- ✅ **Record the time spans that retention really expired, per tenant and per tier, and refuse a tier whose spans overlap the range.** `RetentionHorizons` comes from the wall clock alone, so a clock that went back reopens a range whose blocks are gone. `is_lacking` (`rattle/metrics_store/src/tiers.rt`) skips a rollup that starts before the cutoff, as it has to: in steady state such a rollup has sources that expired on time. Tracking expired spans **per tenant** (`<tenant>/expired` beside each tenant's tier directories, plus a separate file for the root partition) matches the per-tenant block/compaction/`prune` layout so one tenant's stranded or far-future-clock block never causes `ResolutionUnavailable` for another tenant's intact history. Rejected:
  - Checking those rollups too: it refuses valid queries at every ordinary cutoff.
  - A cutoff from the newest clock or checkpoint seen: after a far-future clock it hides data that is still there.
  - One monotonic floor per tier: expiring a single block written under a far-future clock refuses everything until real time catches up.
  - Time ranges for each source in the rollups' provenance, without new state: adjacent cursors are joined into one stretch, and a range per flush would undo that. The hour tier also has no coarser block that could show a gap.
  - One global expired-span list (or bounded per-tenant table with a global overflow bucket): breaks tenant isolation by letting one tenant's bad clock or stranded block refuse another tenant's intact history.
- ✅ **Keep each tenant's spans in one preallocated two-slot file (`<tenant>/expired`), written before the first delete.** `Log::replace` needs free space for its staged copy, and on a full disk expiry is what makes room, so that would deadlock. Preallocating with explicit zero-filled `write()` + `fsync()` (not sparse `ftruncate()`) before the tenant's first block ensures ext4/XFS allocate blocks upfront so expiry never allocates.

- **What counts as expired (`rattle/metrics_compact/src/retain.rt`, `rattle/metrics_store/src/compact.rt`):**
  - A tier answers from its own blocks and the finer ones. So for each block that `prune` lets go, and for the tier of that block and each coarser one, add its `[start_ms, end_ms)` to the tier only if the blocks that stay, in that tier and the finer ones, don't cover all of its sources. `prune` knows all of this already. Prove that rule against its result.
  - One rule then covers every case. A merged block has its sources in the block that replaced it, and a repeated flush in the other copy, so neither adds a span. Raw that goes while only the minutes have it adds one to raw and none to the hours, which can still be made from the minutes.
  - If a `stranded` block goes, the coarser tier really did lose some of its sources. Its span stays in that tier, inside the window too, and the range is refused.
- **The set of spans (`rattle/metrics_store/`, sans-IO):**
  - Sorted and disjoint, with a fixed limit per tier (e.g. 64). When it is full, join the two neighbors with the smallest gap, so that ordinary expiry grows one span and a far-future one stays apart.
  - Joining may only ever cover more. Prove that no recorded time is lost by an insert, a join, or a round trip through the encoding.
  - If nothing was stranded and the clock never went back, each span of a tier ends at or before its cutoff, so it refuses nothing that the cutoff allows. Prove or test that for each tier.
  - `Reader::offered` leaves out each tier that has a span overlapping the range for the queried tenant (or any covered tenant on an all-scope/root read). For the root partition's own expired file: when a tenant query reads root only as an aside, lower `DataQuality` instead of refusing (matching `is_lacking`'s existing root-aside skip). For this check alone a live range ends at the `now_ms` of the query. Its history has no such end today and shouldn't get one here: samples stamped slightly ahead are in the ring before the cut, and `poll` would not give them again. Without the end in this check, one span from a far-future clock would refuse every live query until real time gets there.
- **The per-tenant file (the unified Linux persistence layer):**
  - Store `<tenant>/expired` beside each tenant's tier directories (and a separate file for the root partition). `Objects::open` and `list_tenant` descend only into tier directories, so listings already ignore this file.
  - Two 4 KiB slots (8 KiB per tenant; 3 tiers × 64 spans × 16 B = 3 KiB fits comfortably) with a generation and a CRC-32C, preallocated via explicit zero-filled `write()` + `fsync()` (never sparse `ftruncate()`) before the tenant's first block is published. Write the older slot in place and sync it before deleting; update the in-memory spans under the lock that removes the listing entry, then sync the record, then unlink (fitting [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md)'s off-lock `expire()`). The newest valid slot counts.
  - Keep `<tenant>/expired` even after the tenant's last block expires; only explicit tenant deletion ([Expose tenant deletion, live TLS certificate reload, and HA prefix failover verification](/quest/m3/server-ops-tenant-delete-and-tls-reload.md)) removes it.
  - Two damaged slots fail the start, like a damaged checkpoint. On upgrade, existing tenants without the file get one on open, failing loudly with the total bytes needed if there is no room. The error names the file, the bytes it needs, and the way out: free that much, or remove a damaged file and so give up its record. Never fall back to deleting without a record, or to running with expiry off, which fills the disk.
  - State the assumption that overwriting allocated blocks needs no free space. It doesn't hold on copy-on-write filesystems such as Btrfs and ZFS, so say what happens there.
- **Tier 3:** a collector that restarts with an empty data directory over a populated bucket has lost `<tenant>/expired`. Whichever of this quest and [Tier 3 S3](/quest/m3/server-tier3-s3.md) lands second keeps a per-tenant copy **outside** the listed tenant block prefix under a reserved percent-prefixed path that no encoded tenant segment can collide with (e.g. `<tier3-prefix>/%expired/<tenant>`, matching `%root`, with tenant enumeration skipping `%expired/` so flat object listings under `<tier3-prefix>/<tenant>/` or root discovery never offer non-block keys to `Reader::offer`), makes it durable before deleting objects there, and removes it on explicit tenant deletion.
- **Verification:**
  - The reproducer in the issue, for raw, minute and hour ranges, in the shared driver and against the compiled server.
  - Crash between recording and deleting, right after deleting without a flush, and in the middle of writing a slot.
  - Two corrections in a row, with expiry between them.
  - A week on a clock one year ahead, with expiry there, then a restart at the right time: current data answers at once, for ranges and for `follow`.
  - A full disk: expiry still records, deletes and makes room.
  - Steady state at the exact cutoff of each tier, and a merge that replaces blocks without expiring any, refuse nothing new.
  - A raw window shorter than an hour, and hour rollups that a full disk held up past the raw window: once the hour block exists it answers, also after the minutes have expired.
  - A stranded block that expires in tenant A: its range is refused in the tier that lost sources for tenant A, while tenant B's intact history in the same time range continues to answer cleanly (and root-aside expiry lowers `DataQuality` without refusing tenant B), plus a Tier 3 query test (both tenant-scoped and root-scoped) after the remote `%expired/<tenant>` copy exists verifying object listing and tenant discovery never fail on it.
  - Let the restarts in `tests/metrics_store/pair.rs` also go back in time, checked against its plain list of what was sent and what expired.
  - Regenerate and publish MIR; pass `nix develop --command just ci` and the native server suite.

## Required

- [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md) - leaves one driver and one persistence layer to add this to, instead of two

## Related

- [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md) - deletes expired objects too, and restarts from a bucket alone
- [Expose tenant deletion, live TLS certificate reload, and HA prefix failover verification](/quest/m3/server-ops-tenant-delete-and-tls-reload.md) - removes `<tenant>/expired` on explicit tenant deletion
- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - sequences off-lock `expire()` with in-memory span updates under the listing lock

## Closes

- [metrics_store: a backward restart reports expired raw history as exactly empty](https://github.com/moq-dev/metrics/issues/135)

## Hosts

- linux - Rattle proving, MIR regeneration and the persistence tests require Linux
- x86_64 - runs the compiled server

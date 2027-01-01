//! Seeded crash, clock, rollup and alert-HA simulation.
//!
//! This is a host-level test binary rather than another Rattle crate.  It links
//! the generated `metrics_store` and `metrics_alert` libraries exactly as the
//! normal suites do, while keeping all I/O in `tests/sim/world.rs`.
#![allow(dead_code)]

#[path = "metrics_store/world.rs"]
mod fixture;
#[path = "../rattle/metrics_store/native_ffi/mod.rs"]
mod native_ffi;
#[path = "sim/world.rs"]
mod sim_world;

use fixture::{Frame, HOUR, MINUTE, NOW, SECOND, Stored, small, system};
use metrics_alert::{
    AlertAction, AlertHaMode, AlertRule, Comparator, DataQuality, EvaluatedSeries, Evaluator,
    Finite, HaAction, HaState, OnIncompleteData,
};
use metrics_block::Resolution;
use metrics_store::{
    AggregateOp, CompactConfig, DurabilityMode, Grant, Plan, QueryKind, RateOp, ScopeKind,
    ScopeSelector, StoreError, StreamId, TimeRange, WindowSpec, authorize_plan,
};
use metrics_wire as wire;
use native_ffi::driver::{AppendOutcome, StoreDriver};
use sim_world::{Fault, FaultWorld};
use std::collections::{BTreeMap, BTreeSet};

const QUALITY_OVERFLOW_FOLDED: u8 = 1;
const QUALITY_CARDINALITY_SHED: u8 = 4;
const QUALITY_TYPE_MISMATCH_SKIPPED: u8 = 16;

#[derive(Clone, Copy, Debug)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }

    fn one_in(&mut self, chances: u64) -> bool {
        self.below(chances) == 0
    }
}

#[derive(Default, Debug)]
struct Oracle {
    counts: BTreeMap<(String, String), u64>,
    cumulative: BTreeMap<(String, String), u64>,
    points: BTreeMap<(String, String, u64), u64>,
    events: BTreeSet<(String, String, u64, u64, u128, u64)>,
}

impl Oracle {
    fn delta(&mut self, scope: &str, metric: &str, count: u64) {
        *self
            .counts
            .entry((scope.to_owned(), metric.to_owned()))
            .or_default() += count;
    }

    fn cumulative(&mut self, scope: &str, metric: &str, value: u64) {
        self.cumulative
            .insert((scope.to_owned(), metric.to_owned()), value);
    }

    fn point(&mut self, scope: &str, metric: &str, timestamp: u64, value: u64) {
        *self
            .points
            .entry((scope.to_owned(), metric.to_owned(), timestamp))
            .or_default() += value;
    }

    fn totals(&self) -> BTreeMap<(String, String), u64> {
        let mut totals = self.counts.clone();
        for (key, value) in &self.cumulative {
            *totals.entry(key.clone()).or_default() += value;
        }
        totals
    }
}

fn fault_for(step: u64, rng: &mut Rng) -> Option<(&'static str, Fault)> {
    if step % 7 != 3 {
        return None;
    }
    Some(match rng.below(14) {
        0 => ("log.append", Fault::Torn),
        1 => ("log.append", Fault::Fsync),
        2 => ("log.append", Fault::CrashEmpty),
        3 => ("log.append", Fault::Crash),
        4 => ("log.append", Fault::CrashWhole),
        5 => ("object.put", Fault::CrashEmpty),
        6 => ("object.put", Fault::Crash),
        7 => ("object.put", Fault::CrashWhole),
        8 => ("object.put", Fault::Transient),
        9 => ("object.put", Fault::Race),
        10 => ("log.replace.flush", Fault::Fsync),
        11 => ("log.replace.flush", Fault::Crash),
        12 => ("log.replace.checkpoint", Fault::Torn),
        _ => ("log.replace.checkpoint", Fault::Crash),
    })
}

fn config(mode: DurabilityMode) -> metrics_store::StoreConfig {
    let mut config = small(mode);
    // The simulator deliberately fills a small ring so that every run exercises
    // both the hot-to-flush handoff and recovery of a partially written segment.
    config.max_points_per_series = 1100;
    config.max_events_per_scope = 1100;
    config
}

fn seed_words(seed: u64, node: u64) -> (u64, u64) {
    let mut value = seed
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(node.wrapping_mul(0xd1b5_4a32_d192_ed03));
    let next = |value: &mut u64| {
        *value = value.wrapping_add(0x9e37_79b9_7f4a_7c15).rotate_left(17) ^ 0xa076_1d64_78bd_642f;
        *value
    };
    let key0 = next(&mut value) | 1;
    let key1 = next(&mut value) | 1;
    (key0, key1)
}

fn open(
    world: &FaultWorld,
    mode: DurabilityMode,
    now_ms: u64,
    keys: (u64, u64),
) -> Result<StoreDriver, String> {
    world.recover();
    world.arm([Fault::None]);
    StoreDriver::open_with_backend_seed(
        Box::new(world.clone()),
        Box::new(world.clone()),
        config(mode),
        1 << 20,
        now_ms,
        keys.0,
        keys.1,
    )
    .map_err(|error| format!("open failed: {error}"))
}

fn reopen_after_crash(
    world: &FaultWorld,
    mode: DurabilityMode,
    now_ms: u64,
    keys: (u64, u64),
    trace: &mut Vec<String>,
) -> Result<StoreDriver, String> {
    // Recovery is itself crashable.  Retry a bounded, deterministic sequence of
    // starts to cover repeated outages without masking a permanent corruption.
    for attempt in 0..5 {
        world.recover();
        let target = match attempt {
            0 => Some(("log.read", Fault::Crash)),
            1 => Some(("log.truncate", Fault::Crash)),
            2 => Some(("object.put", Fault::Crash)),
            3 => Some(("log.replace.checkpoint", Fault::Crash)),
            _ => None,
        };
        if let Some((operation, fault)) = target {
            world.arm_for(operation, fault);
        } else {
            world.arm([Fault::None]);
        }
        match StoreDriver::open_with_backend_seed(
            Box::new(world.clone()),
            Box::new(world.clone()),
            config(mode),
            1 << 20,
            now_ms,
            keys.0,
            keys.1,
        ) {
            Ok(driver) => {
                if world
                    .state()
                    .files
                    .keys()
                    .any(|name| name.ends_with(".tmp"))
                {
                    return Err("recovery left a staged .tmp file".into());
                }
                if let Some((operation, fault)) = target {
                    let marker = format!("{operation}:{fault:?}");
                    if !world.state().trace.iter().any(|entry| entry == &marker) {
                        trace.push(format!(
                            "reopen:attempt={attempt}:target-not-reached={marker}"
                        ));
                        continue;
                    }
                }
                trace.push(format!("reopen:attempt={attempt}"));
                return Ok(driver);
            }
            Err(error) => trace.push(format!("reopen:error={error}")),
        }
    }
    Err("recovery did not converge".into())
}

fn send(
    world: &FaultWorld,
    driver: &mut Option<StoreDriver>,
    mode: DurabilityMode,
    keys: (u64, u64),
    now_ms: &mut u64,
    previous_ms: u64,
    source: &[u8],
    frame: &[u8],
    trace: &mut Vec<String>,
    loss_bound: Option<(u64, u64)>,
    mut prior_loss: Option<&mut u64>,
    restarted: &mut bool,
) -> Result<(), String> {
    for attempt in 0..24 {
        if driver.is_none() {
            *restarted = true;
            *driver = Some(reopen_after_crash(world, mode, *now_ms, keys, trace)?);
        }
        let result = driver
            .as_mut()
            .expect("opened above")
            .append(*now_ms, source, frame);
        trace.push(format!("append:{attempt}:{result:?}"));
        match result {
            AppendOutcome::Committed | AppendOutcome::Duplicate => return Ok(()),
            AppendOutcome::Refused(StoreError::ClockJump) => {
                let driver_ref = driver.as_mut().expect("driver remains open");
                driver_ref
                    .flush(previous_ms)
                    .map_err(|error| format!("clock flush: {error}"))?;
                driver_ref.advance_clock(*now_ms);
                trace.push(format!("clock-jump:flush:{previous_ms}:advance:{now_ms}"));
            }
            AppendOutcome::Ambiguous | AppendOutcome::Refused(StoreError::Backpressure) => {
                if world.is_down() {
                    drop(driver.take());
                }
            }
            AppendOutcome::Refused(error) => return Err(format!("append refused: {error:?}")),
        }
        if world.is_down() {
            if let Some((acknowledged, bound)) = loss_bound {
                let persisted = stored(world).events.len() as u64;
                let total_loss = acknowledged.saturating_sub(persisted);
                let previous_loss = prior_loss.as_ref().map(|value| **value).unwrap_or(0);
                let loss = total_loss.saturating_sub(previous_loss);
                if loss > bound {
                    return Err(format!(
                        "single-node SIGKILL lost {loss}, unsealed-window bound {bound}"
                    ));
                }
                trace.push(format!("ha-loss-bound:lost={loss}:bound={bound}"));
                if let Some(prior_loss) = prior_loss.as_mut() {
                    **prior_loss = total_loss;
                }
            }
            drop(driver.take());
            *restarted = true;
            *now_ms = now_ms.saturating_add(2 * HOUR);
            *driver = Some(reopen_after_crash(world, mode, *now_ms, keys, trace)?);
        }
    }
    Err("append did not converge".into())
}

fn hist(count: u64) -> wire::SampleValue {
    let mut value = wire::ExpHistogram::new(
        wire::Scale::new(3).unwrap(),
        wire::BucketLimit::new(160).unwrap(),
    );
    value
        .observe(wire::Finite::new(1.5).unwrap(), count)
        .unwrap();
    wire::SampleValue::Histogram(value)
}

fn frame(batch: u64, now_ms: u64, count: u64, cumulative: u64, old: bool) -> Vec<u8> {
    let timestamp = if old {
        now_ms.saturating_sub(2 * MINUTE)
    } else {
        now_ms
    };
    Frame::new(0xfeed, batch)
        .delta(timestamp, "tenant-a", "hits", count)
        .delta(timestamp, "tenant-b", "hits", count + 1)
        .sample(
            timestamp,
            "tenant-a",
            "observations",
            &[("kind", "latency")],
            wire::SeriesKind::DeltaHistogram { window_ms: 1000 },
            None,
            hist(count),
        )
        .total(now_ms, "tenant-a", "requests", cumulative, Some(NOW))
        .event(batch, timestamp, "tenant-a", "batch")
        .encode()
}

fn stored(world: &FaultWorld) -> Stored {
    Stored::read(&world.state().objects)
}

fn compact_config() -> CompactConfig {
    CompactConfig {
        raw_ms: 3 * HOUR,
        minute_ms: 12 * HOUR,
        hour_ms: 60 * HOUR,
        ..CompactConfig::new()
    }
}

fn query_metric(
    driver: &mut StoreDriver,
    scope: &str,
    name: &str,
    now_ms: u64,
) -> Result<u64, String> {
    let selector = ScopeSelector::new(ScopeKind::Recursive, scope)
        .map_err(|error| format!("selector: {error:?}"))?;
    let kind = QueryKind::Metrics {
        name: name.to_owned(),
        rate: RateOp::Increase { window_ms: HOUR },
        aggregate: AggregateOp::Sum,
        group_by: Vec::new(),
        topk: None,
    };
    let plan = Plan::new(
        selector,
        kind,
        Vec::new(),
        WindowSpec {
            every_ms: HOUR,
            staleness_ms: 5 * HOUR,
        },
    )
    .map_err(|error| format!("plan: {error:?}"))?;
    let plan =
        authorize_plan(plan, Grant::root()).map_err(|error| format!("authorize: {error:?}"))?;
    let start = NOW - NOW % HOUR - 4 * HOUR;
    let end = (now_ms / HOUR + 2) * HOUR;
    let range = TimeRange::closed(start, end).ok_or_else(|| "empty query range".to_owned())?;
    let frame = driver
        .query(plan, range, compact_config(), now_ms)
        .map_err(|error| format!("query: {error}"))?;
    let mut total = 0;
    for series in 0..frame.series_count() {
        for point in 0..frame.point_count(series).unwrap_or(0) {
            total += frame
                .point_integer(series, point)
                .or_else(|| {
                    frame
                        .point_histogram(series, point)
                        .ok()
                        .flatten()
                        .map(|histogram| histogram.count())
                })
                .unwrap_or_default();
        }
    }
    Ok(total)
}

struct LiveCursor {
    id: StreamId,
    seen: BTreeSet<(String, u64)>,
    total: u64,
    observed_live: bool,
}

fn read_live_frame(
    frame: &metrics_store::RangeFrame,
    seen: &mut BTreeSet<(String, u64)>,
) -> Result<u64, String> {
    let mut total = 0;
    for series in 0..frame.series_count() {
        let scope = frame.series_scope(series).unwrap_or("").to_owned();
        let metric = frame.series_metric(series).unwrap_or("").to_owned();
        for point in 0..frame.point_count(series).unwrap_or(0) {
            let timestamp = frame
                .point(series, point)
                .ok_or_else(|| "missing live point".to_owned())?
                .ts_ms;
            let key = (format!("{scope}/{metric}"), timestamp);
            if !seen.insert(key.clone()) {
                return Err(format!(
                    "duplicate live handoff timestamp {scope}/{metric}@{timestamp}"
                ));
            }
            let value = frame
                .point_integer(series, point)
                .or_else(|| {
                    frame
                        .point_histogram(series, point)
                        .ok()
                        .flatten()
                        .map(|histogram| histogram.count())
                })
                .unwrap_or_default();
            total += value;
        }
    }
    Ok(total)
}

fn check_live_handoff(
    driver: &mut StoreDriver,
    now_ms: u64,
    oracle: &Oracle,
    cursor: &mut Option<LiveCursor>,
) -> Result<(), String> {
    let selector = ScopeSelector::new(ScopeKind::Recursive, "tenant-a")
        .map_err(|error| format!("live selector: {error:?}"))?;
    let plan = Plan::new(
        selector,
        QueryKind::Metrics {
            name: "hits".into(),
            rate: RateOp::Increase { window_ms: HOUR },
            aggregate: AggregateOp::Sum,
            group_by: Vec::new(),
            topk: None,
        },
        Vec::new(),
        WindowSpec {
            every_ms: HOUR,
            staleness_ms: 5 * HOUR,
        },
    )
    .map_err(|error| format!("live plan: {error:?}"))?;
    let plan =
        authorize_plan(plan, Grant::root()).map_err(|error| format!("live auth: {error:?}"))?;
    let start = NOW - NOW % HOUR - HOUR;
    if cursor.is_none() {
        let id = driver
            .subscribe(plan, TimeRange::live(start), compact_config(), now_ms)
            .map_err(|error| format!("subscribe: {error}"))?;
        let first = driver
            .next_frame(id, now_ms)
            .map_err(|error| format!("live history frame: {error}"))?
            .ok_or_else(|| "live subscription had no history frame".to_owned())?;
        let mut seen = BTreeSet::new();
        let total = read_live_frame(&first, &mut seen)?;
        *cursor = Some(LiveCursor {
            id,
            seen,
            total,
            observed_live: false,
        });
    } else if let Some(cursor) = cursor.as_mut() {
        if let Some(frame) = driver
            .next_frame(cursor.id, now_ms)
            .map_err(|error| format!("live frame: {error}"))?
        {
            cursor.total += read_live_frame(&frame, &mut cursor.seen)?;
            cursor.observed_live = true;
            // Increase windows can aggregate several raw points into one
            // timestamp.  The oracle therefore checks timestamp identity at
            // this boundary, while the exact values are checked by the full
            // range query after the probe and compaction checks below.
            for (series, timestamp) in &cursor.seen {
                if series == "tenant-a/hits"
                    && !oracle
                        .points
                        .contains_key(&("tenant-a".into(), "hits".into(), *timestamp))
                {
                    return Err(format!(
                        "live handoff timestamp missing from oracle: {series}@{timestamp}"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn query_totals(
    driver: &mut StoreDriver,
    now_ms: u64,
) -> Result<BTreeMap<(String, String), u64>, String> {
    let mut totals = BTreeMap::new();
    for (scope, metric) in [
        ("tenant-a", "hits"),
        ("tenant-a", "observations"),
        ("tenant-a", "requests"),
        ("tenant-b", "hits"),
    ] {
        totals.insert(
            (scope.to_owned(), metric.to_owned()),
            query_metric(driver, scope, metric, now_ms)?,
        );
    }
    Ok(totals)
}

fn saw_nonzero_ha_loss(trace: &[String]) -> bool {
    trace.iter().any(|event| {
        let Some(value) = event.strip_prefix("ha-loss-bound:lost=") else {
            return false;
        };
        value
            .split(':')
            .next()
            .and_then(|value| value.parse::<u64>().ok())
            > Some(0)
    })
}

fn edge_frame(batch: u64, timestamp_ms: u64, value: u64, start_ms: Option<u64>) -> Vec<u8> {
    Frame::new(0xbeef, batch)
        .total(timestamp_ms, "tenant-a", "edge_requests", value, start_ms)
        .encode()
}

fn exercise_cumulative_edges(
    world: &FaultWorld,
    driver: &mut Option<StoreDriver>,
    mode: DurabilityMode,
    keys: (u64, u64),
    source: &[u8],
    now_ms: u64,
    trace: &mut Vec<String>,
) -> Result<u64, String> {
    let first_ms = now_ms;
    let second_ms = first_ms.saturating_add(SECOND);
    let reset_ms = second_ms.saturating_add(3 * SECOND);
    let append = |driver: &mut StoreDriver, at: u64, batch: u64, value: u64, start: Option<u64>| {
        match driver.append(at, source, &edge_frame(batch, at, value, start)) {
            AppendOutcome::Committed | AppendOutcome::Duplicate => Ok(()),
            other => Err(format!("edge append {batch}: {other:?}")),
        }
    };

    let store = driver
        .as_mut()
        .ok_or_else(|| "collector missing before cumulative edge checks".to_owned())?;
    append(store, first_ms, 1, 10, Some(first_ms))?;
    append(store, second_ms, 2, 20, Some(first_ms))?;
    store
        .flush(second_ms)
        .map_err(|error| format!("edge flush: {error}"))?;
    let before_backfill = query_metric(store, "tenant-a", "edge_requests", second_ms)?;
    if before_backfill != 20 {
        return Err(format!(
            "cumulative baseline mismatch before backfill: {before_backfill}"
        ));
    }
    drop(driver.take());
    let reopened = reopen_after_crash(world, mode, second_ms, keys, trace)?;
    *driver = Some(reopened);

    let backfill = edge_frame(3, first_ms.saturating_add(500), 15, Some(first_ms));
    let outcome = driver.as_mut().expect("reopened above").ingest_historical(
        second_ms.saturating_add(SECOND),
        source,
        &backfill,
    );
    if !matches!(outcome, AppendOutcome::Committed | AppendOutcome::Duplicate) {
        return Err(format!("historical backfill: {outcome:?}"));
    }
    let after_backfill = query_metric(
        driver.as_mut().expect("reopened above"),
        "tenant-a",
        "edge_requests",
        second_ms.saturating_add(SECOND),
    )?;
    if after_backfill != before_backfill {
        return Err(format!(
            "historical backfill fabricated cumulative increase: before={before_backfill}, after={after_backfill}"
        ));
    }

    let unknown_ms = second_ms.saturating_add(2 * SECOND);
    append(
        driver.as_mut().expect("reopened above"),
        unknown_ms,
        4,
        20,
        None,
    )?;
    append(
        driver.as_mut().expect("reopened above"),
        reset_ms,
        5,
        3,
        Some(reset_ms),
    )?;
    let final_ms = reset_ms.saturating_add(SECOND);
    append(
        driver.as_mut().expect("reopened above"),
        final_ms,
        6,
        4,
        Some(reset_ms),
    )?;
    driver
        .as_mut()
        .expect("reopened above")
        .flush(final_ms)
        .map_err(|error| format!("edge final flush: {error}"))?;
    let total = query_metric(
        driver.as_mut().expect("reopened above"),
        "tenant-a",
        "edge_requests",
        final_ms,
    )?;
    if total != 24 {
        return Err(format!(
            "cumulative reset/unknown-start mismatch: expected 24, got {total}"
        ));
    }
    if stored(world)
        .of("edge_requests")
        .map(|chunk| chunk.resets)
        .sum::<u64>()
        == 0
    {
        return Err("cumulative reset was not recorded".to_owned());
    }
    trace.push(format!(
        "cumulative-edges:backfill={before_backfill}:unknown=0:reset=3:final={total}"
    ));
    Ok(final_ms)
}

fn isolation_frame(batch: u64, timestamp_ms: u64) -> Vec<u8> {
    let mut frame = Frame::new(0xcafe, batch)
        .delta(timestamp_ms, "tenant-a", "mixed", 1)
        .gauge(timestamp_ms, "tenant-a", "mixed", 12)
        .delta(timestamp_ms, "tenant-b", "mixed", 1)
        .delta(timestamp_ms, "tenant-b", "overflow", 1);
    for series in 0..64u64 {
        let id = series.to_string();
        frame = frame.sample(
            timestamp_ms,
            "tenant-a",
            "overflow",
            &[("id", &id)],
            wire::SeriesKind::DeltaCounterInt { window_ms: 1000 },
            None,
            wire::SampleValue::Counter(wire::CounterValue::Integer(1)),
        );
    }
    frame.encode()
}

fn query_quality(
    driver: &mut StoreDriver,
    scope: &str,
    name: &str,
    now_ms: u64,
) -> Result<BTreeMap<String, u8>, String> {
    let selector = ScopeSelector::new(ScopeKind::Recursive, scope)
        .map_err(|error| format!("quality selector: {error:?}"))?;
    let kind = QueryKind::Metrics {
        name: name.to_owned(),
        rate: RateOp::Increase { window_ms: HOUR },
        aggregate: AggregateOp::Sum,
        group_by: Vec::new(),
        topk: None,
    };
    let plan = Plan::new(
        selector,
        kind,
        Vec::new(),
        WindowSpec {
            every_ms: HOUR,
            staleness_ms: 5 * HOUR,
        },
    )
    .map_err(|error| format!("quality plan: {error:?}"))?;
    let plan =
        authorize_plan(plan, Grant::root()).map_err(|error| format!("quality auth: {error:?}"))?;
    let range = TimeRange::closed(NOW - NOW % HOUR - 4 * HOUR, (now_ms / HOUR + 2) * HOUR)
        .ok_or_else(|| "quality query range is empty".to_owned())?;
    let frame = driver
        .query(plan, range, compact_config(), now_ms)
        .map_err(|error| format!("quality query: {error}"))?;
    let mut quality = BTreeMap::new();
    for at in 0..frame.quality_count() {
        quality.insert(
            frame.quality_scope(at).unwrap_or("").to_owned(),
            frame
                .quality_at(at)
                .map(|quality| quality.bits())
                .unwrap_or(0),
        );
    }
    Ok(quality)
}

fn assert_store_invariants(
    seed: u64,
    mode: DurabilityMode,
    world_a: &FaultWorld,
    world_b: &FaultWorld,
    oracle: &Oracle,
    trace: &[String],
    queried_a: &BTreeMap<(String, String), u64>,
    queried_b: &BTreeMap<(String, String), u64>,
) -> Result<(), String> {
    let a = stored(world_a);
    let b = stored(world_b);
    let expected = oracle.totals();
    if mode.has_log() && queried_a != &expected {
        return Err(format!(
            "seed {seed}: {mode:?} exact queried totals expected {expected:?}, got {queried_a:?}\ntrace={trace:?}"
        ));
    }
    // Both HA nodes receive the acknowledged stream after replication.  A
    // failed collector may temporarily lag, but its surviving peer must retain
    // the same exact Delta totals.
    if mode.has_log() && queried_a != queried_b {
        return Err(format!(
            "seed {seed}: durable HA totals diverged\ntrace={trace:?}"
        ));
    }
    if !mode.has_log() && queried_b != &expected {
        return Err(format!(
            "seed {seed}: surviving HA peer lost acknowledged stream\ntrace={trace:?}"
        ));
    }
    for (name, snapshot) in [("a", &a), ("b", &b)] {
        for chunk in snapshot.chunks.iter() {
            // A superseded block can be visible beside its replacement while a
            // delayed delete is in flight. Check each generation internally,
            // while the exact query totals below verify that the reader does
            // not count both generations.
            let mut seen = BTreeSet::new();
            let resolution = match chunk.resolution {
                Resolution::Raw => 0,
                Resolution::OneMinute => 1,
                Resolution::OneHour => 2,
            };
            for timestamp in &chunk.times {
                if !seen.insert((
                    resolution,
                    chunk.scope.clone(),
                    chunk.metric.clone(),
                    chunk.labels.clone(),
                    format!("{:?}", chunk.kind),
                    *timestamp,
                )) {
                    return Err(format!(
                        "seed {seed}: {name} duplicate raw timestamp\ntrace={trace:?}"
                    ));
                }
            }
        }
        // A delayed delete may expose both generations temporarily.  Every
        // generation must still carry a valid import hash, and the hash set is
        // retained as the stable identity used by the oracle.
        if snapshot
            .imports
            .values()
            .flatten()
            .any(|(high, low)| *high == 0 && *low == 0)
        {
            return Err(format!(
                "seed {seed}: invalid replaces import\ntrace={trace:?}"
            ));
        }
        // Quality is scoped by the block's tenant.  A degraded tenant cannot
        // annotate another tenant's data.
        for (_, scope, _) in &snapshot.quality {
            let tenant = scope.split('/').next().unwrap_or(scope);
            if !tenant.is_empty()
                && tenant != "tenant-a"
                && tenant != "tenant-b"
                && tenant != "%root"
            {
                return Err(format!(
                    "seed {seed}: unscoped quality {scope}\ntrace={trace:?}"
                ));
            }
        }
    }
    if a.events.values().any(|count| *count > 1) || b.events.values().any(|count| *count > 1) {
        return Err(format!(
            "seed {seed}: duplicate event a={:?} b={:?} expected={:?}\ntrace={trace:?}",
            a.events, b.events, oracle.events
        ));
    }
    Ok(())
}

fn assert_event_identities(
    seed: u64,
    mode: DurabilityMode,
    world_a: &FaultWorld,
    world_b: &FaultWorld,
    oracle: &Oracle,
    trace: &[String],
) -> Result<(), String> {
    let actual = |world: &FaultWorld| {
        stored(world)
            .events
            .iter()
            .filter(|(_, count)| **count == 1)
            .map(|(key, _)| key.clone())
            .collect::<BTreeSet<_>>()
    };
    let a = actual(world_a);
    let b = actual(world_b);
    if (mode.has_log() && (a != oracle.events || b != oracle.events))
        || (!mode.has_log() && b != oracle.events)
    {
        return Err(format!(
            "seed {seed}: event identity mismatch a={a:?} b={b:?} expected={:?}\ntrace={trace:?}",
            oracle.events
        ));
    }
    Ok(())
}

fn finite(value: f64) -> Finite {
    Finite::from_bits(value.to_bits()).expect("finite test value")
}

fn check_alert_failover(seed: u64) -> Result<(), String> {
    let mut rng = Rng::new(seed ^ 0xa11e_7e11_5eed_cafe);
    let timeout = 80 + rng.below(120);
    let first_at = 10 + rng.below(40);
    let heartbeat = first_at + 5 + rng.below(30);
    let resolve_at = heartbeat + 1 + rng.below(20);
    let refire_at = resolve_at + 1 + rng.below(20);
    let promotion = heartbeat + timeout + 1;
    let keep_pre_firing = rng.one_in(2);
    let series_count = 1 + rng.below(3) as u64;
    let high_series = (0..series_count)
        .map(|at| EvaluatedSeries::new(7 + at, Some(finite(12.0)), DataQuality::exact(), false))
        .collect::<Vec<_>>();
    let healthy_series = (0..series_count)
        .map(|at| EvaluatedSeries::new(7 + at, Some(finite(1.0)), DataQuality::exact(), false))
        .collect::<Vec<_>>();
    let rule = || {
        AlertRule::new(
            "simulated-high-latency",
            "query/latency",
            Comparator::Greater,
            finite(10.0),
            0,
            true,
            false,
            OnIncompleteData::Hold,
            "simulated",
            0,
        )
    };
    let mut primary = Evaluator::new(rule().map_err(|error| format!("alert rule: {error:?}"))?, 8)
        .map_err(|error| format!("primary: {error:?}"))?;
    let mut standby = Evaluator::new(
        rule().map_err(|error| format!("standby rule: {error:?}"))?,
        8,
    )
    .map_err(|error| format!("standby: {error:?}"))?;
    let primary_mode = AlertHaMode::primary("standby").map_err(|error| format!("HA: {error:?}"))?;
    let standby_mode = AlertHaMode::standby("primary").map_err(|error| format!("HA: {error:?}"))?;
    let mut primary_ha =
        HaState::new(primary_mode, timeout).map_err(|error| format!("HA: {error:?}"))?;
    let mut standby_ha =
        HaState::new(standby_mode, timeout).map_err(|error| format!("HA: {error:?}"))?;
    let mut primary_events = Vec::new();
    let mut standby_events = Vec::new();
    primary_events.extend(
        primary
            .tick(first_at, &high_series)
            .map_err(|error| format!("primary start: {error:?}"))?,
    );
    standby_events.extend(
        standby
            .tick_owned(first_at, &high_series, false)
            .map_err(|error| format!("standby start: {error:?}"))?,
    );
    primary_ha.tick(first_at);
    standby_ha.tick(first_at);
    standby_ha.receive_primary_heartbeat(first_at);
    primary_ha.tick(heartbeat);
    standby_ha.tick(heartbeat);
    standby_ha.receive_primary_heartbeat(heartbeat);
    if !keep_pre_firing {
        primary_events.extend(
            primary
                .tick(resolve_at, &healthy_series)
                .map_err(|error| format!("primary resolve: {error:?}"))?,
        );
        standby_events.extend(
            standby
                .tick_owned(resolve_at, &healthy_series, false)
                .map_err(|error| format!("standby resolve: {error:?}"))?,
        );
        // Both evaluators observe the post-heartbeat refire. The primary emits
        // it before the simulated crash, while the promoted standby may replay
        // one bounded duplicate for a non-deduplicating receiver.
        primary_events.extend(
            primary
                .tick(refire_at, &high_series)
                .map_err(|error| format!("primary refire: {error:?}"))?,
        );
        standby_events.extend(
            standby
                .tick_owned(refire_at, &high_series, false)
                .map_err(|error| format!("standby refire: {error:?}"))?,
        );
    }
    if standby_ha.tick(promotion) != HaAction::Promoted {
        return Err(format!("seed {seed}: standby did not promote"));
    }
    let replay = standby
        .replay_firing(promotion + 1, Some(heartbeat))
        .map_err(|error| format!("replay: {error:?}"))?;
    let expected_replay = usize::from(!keep_pre_firing);
    if replay.len() != expected_replay {
        return Err(format!(
            "seed {seed}: expected {expected_replay} replay events, got {}",
            replay.len(),
        ));
    }
    let started = |events: &[metrics_alert::AlertEvent]| {
        events
            .iter()
            .filter(|event| event.action() == AlertAction::Started)
            .map(|event| {
                (
                    event.fingerprint(),
                    event.incident_fingerprint(),
                    event.starts_at(),
                    event.incident_starts_at(),
                )
            })
            .collect::<BTreeSet<_>>()
    };
    let primary_started = started(&primary_events);
    let standby_started = started(&standby_events);
    let started_at = primary_started
        .iter()
        .map(|(_, _, starts_at, _)| *starts_at)
        .collect::<BTreeSet<_>>();
    let expected_starts = if keep_pre_firing {
        [first_at].into_iter().collect()
    } else {
        [first_at, refire_at].into_iter().collect()
    };
    if primary_started != standby_started || started_at != expected_starts {
        return Err(format!(
            "seed {seed}: primary/standby incident identities diverged primary={primary_started:?} standby={standby_started:?}"
        ));
    }
    let pre_identity = primary_started
        .iter()
        .find(|(_, _, starts_at, _)| *starts_at == first_at)
        .copied()
        .ok_or_else(|| format!("seed {seed}: missing pre-heartbeat incident"))?;
    if keep_pre_firing {
        if !replay.is_empty() {
            return Err(format!(
                "seed {seed}: replay duplicated pre-heartbeat incident"
            ));
        }
    } else {
        let post_identity = primary_started
            .iter()
            .find(|(_, _, starts_at, _)| *starts_at == refire_at)
            .copied()
            .ok_or_else(|| format!("seed {seed}: missing post-heartbeat incident"))?;
        let replay_identity = (
            replay[0].fingerprint(),
            replay[0].incident_fingerprint(),
            replay[0].starts_at(),
            replay[0].incident_starts_at(),
        );
        if replay_identity != post_identity || replay_identity == pre_identity {
            return Err(format!(
                "seed {seed}: post-heartbeat replay identity mismatch expected={post_identity:?} got={replay_identity:?}"
            ));
        }
    }
    let primary_key =
        metrics_alert::DedupKey::new("simulated-high-latency", pre_identity.1, pre_identity.3)
            .map_err(|error| format!("dedup key: {error:?}"))?;
    let standby_identity = standby_started
        .iter()
        .find(|identity| identity.2 == first_at)
        .copied()
        .ok_or_else(|| format!("seed {seed}: missing standby pre-heartbeat incident"))?;
    let standby_key = metrics_alert::DedupKey::new(
        "simulated-high-latency",
        standby_identity.1,
        standby_identity.3,
    )
    .map_err(|error| format!("dedup key: {error:?}"))?;
    if primary_key.token().is_none() || primary_key.token() != standby_key.token() {
        return Err(format!(
            "seed {seed}: primary/standby dedup identity diverged"
        ));
    }
    standby_ha.tick(promotion + 2);
    if standby_ha.receive_primary_heartbeat(promotion + 2) != HaAction::Yielded
        || standby_ha.active()
        || standby_ha.tick(promotion + 3) != HaAction::Suppress
    {
        return Err(format!(
            "seed {seed}: standby did not yield after primary rejoin"
        ));
    }
    Ok(())
}

fn run_seed(seed: u64, mode: DurabilityMode) -> Result<bool, String> {
    let mut trace = Vec::new();
    let world_a = FaultWorld::default();
    let world_b = FaultWorld::default();
    let result = run_seed_inner(seed, mode, &mut trace, world_a.clone(), world_b.clone());
    result
        .map(|()| saw_nonzero_ha_loss(&trace))
        .map_err(|error| {
            format!(
                "{error}\ntrace={trace:?}\nworld-a={:?}\nworld-b={:?}",
                world_a.state().trace,
                world_b.state().trace
            )
        })
}

fn run_seed_inner(
    seed: u64,
    mode: DurabilityMode,
    mut trace: &mut Vec<String>,
    world_a: FaultWorld,
    world_b: FaultWorld,
) -> Result<(), String> {
    let mut rng = Rng::new(seed);
    let keys_a = seed_words(seed, 1);
    let keys_b = seed_words(seed, 2);
    let mut a = Some(open(&world_a, mode, NOW, keys_a)?);
    let mut b = Some(open(&world_b, mode, NOW, keys_b)?);
    let source = system(0x51a7);
    let edge_source = system(0xe111);
    let mut oracle = Oracle::default();
    let mut now_ms = NOW;
    let mut cumulative = 0;
    let mut last_sealed_step = 0;
    let mut ha_loss = 0;
    let mut acknowledged_events = stored(&world_a).events.len() as u64;
    let mut pending_replication = Vec::new();
    let mut live_a = None;
    let mut live_b = None;

    let edge_a = exercise_cumulative_edges(
        &world_a,
        &mut a,
        mode,
        keys_a,
        &edge_source,
        now_ms,
        &mut trace,
    )?;
    let edge_b = exercise_cumulative_edges(
        &world_b,
        &mut b,
        mode,
        keys_b,
        &edge_source,
        now_ms,
        &mut trace,
    )?;
    now_ms = now_ms.max(edge_a).max(edge_b);

    let isolation = isolation_frame(10_000, now_ms);
    for (world, driver, keys) in [(&world_a, &mut a, keys_a), (&world_b, &mut b, keys_b)] {
        world.arm([Fault::None]);
        let previous_ms = now_ms;
        let mut restarted = false;
        send(
            world,
            driver,
            mode,
            keys,
            &mut now_ms,
            previous_ms,
            &source,
            &isolation,
            &mut trace,
            None,
            None,
            &mut restarted,
        )?;
    }
    for (name, driver) in [("a", &mut a), ("b", &mut b)] {
        let driver = driver
            .as_mut()
            .ok_or_else(|| format!("{name} disappeared during isolation check"))?;
        let tenant_a_overflow = query_quality(driver, "tenant-a", "overflow", now_ms)?;
        let tenant_b_overflow = query_quality(driver, "tenant-b", "overflow", now_ms)?;
        let tenant_a_mixed = query_quality(driver, "tenant-a", "mixed", now_ms)?;
        let tenant_b_mixed = query_quality(driver, "tenant-b", "mixed", now_ms)?;
        let degraded = QUALITY_OVERFLOW_FOLDED | QUALITY_CARDINALITY_SHED;
        let tenant_a_overflow_total = query_metric(driver, "tenant-a", "overflow", now_ms)?;
        let tenant_b_overflow_total = query_metric(driver, "tenant-b", "overflow", now_ms)?;
        let tenant_a_mixed_total = query_metric(driver, "tenant-a", "mixed", now_ms)?;
        let tenant_b_mixed_total = query_metric(driver, "tenant-b", "mixed", now_ms)?;
        if tenant_a_overflow_total != 64
            || tenant_b_overflow_total != 1
            || tenant_a_mixed_total != 1
            || tenant_b_mixed_total != 1
        {
            return Err(format!(
                "tenant isolation totals changed: A overflow={tenant_a_overflow_total}, B overflow={tenant_b_overflow_total}, A mixed={tenant_a_mixed_total}, B mixed={tenant_b_mixed_total}"
            ));
        }
        if tenant_a_overflow
            .get("tenant-a")
            .copied()
            .unwrap_or_default()
            & degraded
            == 0
        {
            return Err(format!(
                "tenant A overflow was not marked degraded: {tenant_a_overflow:?}"
            ));
        }
        if tenant_b_overflow.values().any(|bits| *bits != 0)
            || tenant_b_mixed.values().any(|bits| *bits != 0)
        {
            return Err(format!(
                "tenant B quality degraded by tenant A on {name}: overflow={tenant_b_overflow:?}, mixed={tenant_b_mixed:?}"
            ));
        }
        if tenant_a_mixed
            .values()
            .all(|bits| bits & QUALITY_TYPE_MISMATCH_SKIPPED == 0)
        {
            return Err(format!(
                "tenant A mixed-kind quality missing: {tenant_a_mixed:?}"
            ));
        }
    }
    trace.push("tenant-isolation:overflow-and-mixed-kind".into());

    for step in 0..24u64 {
        let step_start_ms = now_ms;
        let jitter = 100 + rng.below(5 * SECOND);
        now_ms = now_ms.saturating_add(jitter);
        if step == 8 {
            now_ms = now_ms.saturating_add(HOUR);
            trace.push(format!("clock:leap:{now_ms}"));
        }
        let count = 1 + rng.below(4);
        cumulative += count;
        let old = step % 5 == 2;
        let bytes = frame(step + 1, now_ms, count, cumulative, old);
        oracle.delta("tenant-a", "hits", count);
        let timestamp = if old {
            now_ms.saturating_sub(2 * MINUTE)
        } else {
            now_ms
        };
        oracle.point("tenant-a", "hits", timestamp, count);
        oracle.delta("tenant-b", "hits", count + 1);
        oracle.delta("tenant-a", "observations", count);
        oracle.cumulative("tenant-a", "requests", cumulative);
        oracle.events.insert((
            "tenant-a".into(),
            "batch".into(),
            if old {
                now_ms.saturating_sub(2 * MINUTE)
            } else {
                now_ms
            },
            0x51a7,
            0xfeed,
            step + 1,
        ));
        acknowledged_events = acknowledged_events.saturating_add(1);

        let injected_fault = fault_for(step, &mut rng).map(|(operation, fault)| {
            if !mode.has_log()
                && operation == "log.append"
                && matches!(fault, Fault::Crash | Fault::CrashEmpty | Fault::CrashWhole)
            {
                ("log.replace.flush", fault)
            } else {
                (operation, fault)
            }
        });
        if let Some((operation, fault)) = injected_fault {
            world_a.arm_for(operation, fault);
            trace.push(format!("fault:a:{step}:{operation}:{fault:?}"));
        } else {
            world_a.arm([Fault::None]);
        }
        let mut restarted_a = false;
        send(
            &world_a,
            &mut a,
            mode,
            keys_a,
            &mut now_ms,
            step_start_ms,
            &source,
            &bytes,
            &mut trace,
            (!mode.has_log()).then_some((
                acknowledged_events,
                step.saturating_sub(last_sealed_step) + 1,
            )),
            (!mode.has_log()).then_some(&mut ha_loss),
            &mut restarted_a,
        )?;
        if restarted_a {
            live_a = None;
        }
        if let Some((operation, _)) = injected_fault
            && (operation == "object.put" || operation.starts_with("log.replace."))
        {
            let result = a.as_mut().map(|driver| driver.flush(now_ms));
            if let Some(Err(error)) = result {
                trace.push(format!("targeted-{operation}-fault:{error}"));
                if !mode.has_log() && world_a.is_down() {
                    let persisted = stored(&world_a).events.len() as u64;
                    let total_loss = acknowledged_events.saturating_sub(persisted);
                    let loss = total_loss.saturating_sub(ha_loss);
                    let bound = step.saturating_sub(last_sealed_step) + 1;
                    if loss > bound {
                        return Err(format!(
                            "single-node SIGKILL lost {loss}, unsealed-window bound {bound}\ntrace={trace:?}"
                        ));
                    }
                    trace.push(format!("ha-loss-bound:lost={loss}:bound={bound}"));
                    ha_loss = total_loss;
                }
                if world_a.is_down() {
                    drop(a.take());
                    live_a = None;
                    now_ms = now_ms.saturating_add(2 * HOUR);
                    a = Some(reopen_after_crash(
                        &world_a, mode, now_ms, keys_a, &mut trace,
                    )?);
                } else {
                    world_a.arm([Fault::None]);
                    a.as_mut()
                        .ok_or_else(|| "collector disappeared during flush retry".to_owned())?
                        .flush(now_ms)
                        .map_err(|error| format!("fault retry flush: {error}"))?;
                }
            }
        }

        // Node B may shed its local ingest under pressure, while the HA
        // replication path still retries the same immutable batch.  This keeps
        // the peer's acknowledged stream complete without changing the oracle.
        let shed_b = rng.one_in(3);
        if shed_b {
            trace.push(format!("node-b:shed:{step}"));
            pending_replication.push(bytes.clone());
        } else {
            for pending in std::mem::take(&mut pending_replication) {
                trace.push(format!("node-b:ha-replicate:{step}"));
                world_b.arm([Fault::None]);
                let mut restarted_b = false;
                send(
                    &world_b,
                    &mut b,
                    mode,
                    keys_b,
                    &mut now_ms,
                    step_start_ms,
                    &source,
                    &pending,
                    &mut trace,
                    None,
                    None,
                    &mut restarted_b,
                )?;
                if restarted_b {
                    live_b = None;
                }
            }
            world_b.arm([Fault::None]);
            let mut restarted_b = false;
            send(
                &world_b,
                &mut b,
                mode,
                keys_b,
                &mut now_ms,
                step_start_ms,
                &source,
                &bytes,
                &mut trace,
                None,
                None,
                &mut restarted_b,
            )?;
            if restarted_b {
                live_b = None;
            }
        }

        if step % 6 == 5 || (!mode.has_log() && step % 4 == 3) {
            for (world, driver) in [(&world_a, &mut a), (&world_b, &mut b)] {
                if let Some(driver) = driver {
                    world.arm([Fault::None]);
                    let flushed = if mode.has_log() {
                        driver
                            .tick(now_ms)
                            .map_err(|error| format!("tick: {error}"))?
                    } else {
                        driver
                            .flush(now_ms)
                            .map_err(|error| format!("flush: {error}"))?
                    };
                    if !mode.has_log() && flushed {
                        last_sealed_step = step + 1;
                        trace.push(format!(
                            "ha-seal:{step}:events={}",
                            stored(world).events.len()
                        ));
                    }
                    let is_a = std::ptr::eq(world, &world_a);
                    if (is_a || pending_replication.is_empty()) && (mode.has_log() || !is_a) {
                        let actual = query_totals(driver, now_ms)?;
                        let expected = oracle.totals();
                        let delta_keys = [
                            ("tenant-a", "hits"),
                            ("tenant-a", "observations"),
                            ("tenant-b", "hits"),
                        ];
                        if delta_keys.iter().any(|(scope, metric)| {
                            actual.get(&(scope.to_string(), metric.to_string()))
                                != expected.get(&(scope.to_string(), metric.to_string()))
                        }) {
                            return Err(format!(
                                "mid-run oracle mismatch for {}: expected {expected:?}, got {actual:?}",
                                if is_a { "a" } else { "b" }
                            ));
                        }
                    }
                    // A standby that is intentionally shedding has not yet
                    // received the queued immutable batches.  Start or poll
                    // its cursor once HA replication has caught up.
                    if is_a || pending_replication.is_empty() {
                        let cursor = if is_a { &mut live_a } else { &mut live_b };
                        check_live_handoff(driver, now_ms, &oracle, cursor)?;
                    }
                }
            }
        }
    }

    for pending in std::mem::take(&mut pending_replication) {
        trace.push("node-b:ha-replicate:drain".into());
        world_b.arm([Fault::None]);
        let previous_ms = now_ms;
        let mut restarted_b = false;
        send(
            &world_b,
            &mut b,
            mode,
            keys_b,
            &mut now_ms,
            previous_ms,
            &source,
            &pending,
            &mut trace,
            None,
            None,
            &mut restarted_b,
        )?;
    }

    if let (Some(driver), Some(cursor)) = (a.as_mut(), live_a.take()) {
        driver.unsubscribe(cursor.id);
    }
    if let (Some(driver), Some(cursor)) = (b.as_mut(), live_b.take()) {
        driver.unsubscribe(cursor.id);
    }

    for (world, driver) in [(&world_a, &mut a), (&world_b, &mut b)] {
        world.arm([Fault::None]);
        if let Some(driver) = driver {
            driver
                .flush(now_ms + 3 * HOUR)
                .map_err(|error| format!("final flush: {error}"))?;
        }
    }
    if let Some(driver) = a.as_mut() {
        driver.advance_clock(now_ms + 3 * HOUR);
        if live_a.is_none() {
            check_live_handoff(driver, now_ms + 3 * HOUR, &oracle, &mut live_a)?;
        }
    }
    if let Some(driver) = b.as_mut() {
        driver.advance_clock(now_ms + 3 * HOUR);
        if live_b.is_none() {
            check_live_handoff(driver, now_ms + 3 * HOUR, &oracle, &mut live_b)?;
        }
    }
    // Append one final immutable batch after both subscriptions exist.  This
    // forces a later live frame even when a crash happened on the last normal
    // checkpoint, so the history/live boundary is checked in every seed.
    let probe_now = now_ms + 3 * HOUR + SECOND;
    let probe = Frame::new(0xd00d, seed)
        .delta(probe_now, "tenant-a", "hits", 1)
        .encode();
    oracle.delta("tenant-a", "hits", 1);
    oracle.point("tenant-a", "hits", probe_now, 1);
    let mut probe_clock = probe_now;
    for (name, world, driver, keys, cursor) in [
        ("a", &world_a, &mut a, keys_a, &mut live_a),
        ("b", &world_b, &mut b, keys_b, &mut live_b),
    ] {
        world.arm([Fault::None]);
        let mut restarted = false;
        send(
            world,
            driver,
            mode,
            keys,
            &mut probe_clock,
            now_ms + 3 * HOUR,
            &source,
            &probe,
            &mut trace,
            None,
            None,
            &mut restarted,
        )?;
        if restarted {
            *cursor = None;
            return Err(format!("seed {seed}: final live probe restarted collector"));
        }
        driver
            .as_mut()
            .ok_or_else(|| "collector missing after live probe".to_owned())?
            .flush(probe_now)
            .map_err(|error| format!("probe flush: {error}"))?;
        driver
            .as_mut()
            .expect("driver flushed above")
            .advance_clock(probe_now + SECOND);
        check_live_handoff(
            driver.as_mut().expect("driver opened above"),
            probe_now + SECOND,
            &oracle,
            cursor,
        )?;
        let expected = if mode.has_log() || name == "b" {
            oracle
                .counts
                .get(&("tenant-a".into(), "hits".into()))
                .copied()
                .unwrap_or_default()
        } else {
            query_metric(
                driver.as_mut().expect("driver opened above"),
                "tenant-a",
                "hits",
                probe_now + SECOND,
            )?
        };
        let actual = cursor
            .as_ref()
            .map(|cursor| cursor.total)
            .unwrap_or_default();
        if actual != expected {
            return Err(format!(
                "live handoff total mismatch after probe: expected {expected}, got {actual}"
            ));
        }
    }
    for (name, cursor) in [("a", &live_a), ("b", &live_b)] {
        if cursor.as_ref().is_none_or(|cursor| !cursor.observed_live) {
            return Err(format!(
                "seed {seed}: {name} live subscription never delivered a later frame"
            ));
        }
    }
    let mut queried_a = BTreeMap::new();
    let mut queried_b = BTreeMap::new();
    for (key, driver) in [(&mut queried_a, &mut a), (&mut queried_b, &mut b)] {
        let driver = driver
            .as_mut()
            .ok_or_else(|| "collector did not reopen".to_owned())?;
        *key = query_totals(driver, probe_now)?;
    }
    assert_event_identities(seed, mode, &world_a, &world_b, &oracle, &trace)?;
    for (name, world, driver, baseline) in [
        ("a", &world_a, &mut a, &queried_a),
        ("b", &world_b, &mut b, &queried_b),
    ] {
        world.arm_for("object.delete", Fault::DelayedDelete);
        let expected_visible = if mode.has_log() || name == "b" {
            oracle.totals()
        } else {
            baseline.clone()
        };
        if let Some(driver) = driver {
            let compacted = driver
                .compact(Some("tenant-a"), compact_config(), probe_now + 3 * HOUR)
                .map_err(|error| format!("compaction: {error}"))?;
            trace.push(format!(
                "compact:written={}:deleted={}",
                compacted.written, compacted.deleted
            ));
            world.show_deleted();
            let visible = query_totals(driver, probe_now + 3 * HOUR)?;
            if visible != expected_visible {
                return Err(format!(
                    "seed {seed}: visible superseded rollups changed totals for {name}\ntrace={trace:?}"
                ));
            }
        }
        let deleted_keys = world
            .state()
            .deleted
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();
        world.purge_deleted();
        world.drain_delayed_deletes();
        {
            let state = world.state();
            if deleted_keys
                .iter()
                .any(|key| state.objects.contains_key(key) || state.deleted.contains_key(key))
            {
                return Err(format!(
                    "seed {seed}: delayed-delete purge left superseded objects for {name}\ntrace={trace:?}"
                ));
            }
        }
        if let Some(driver) = driver {
            let after = query_totals(driver, probe_now + 3 * HOUR)?;
            if after != expected_visible {
                return Err(format!(
                    "seed {seed}: purged rollups changed totals for {name}\ntrace={trace:?}"
                ));
            }
        }
    }
    assert_store_invariants(
        seed, mode, &world_a, &world_b, &oracle, &trace, &queried_a, &queried_b,
    )?;
    check_alert_failover(seed)
}

fn seeds() -> u64 {
    let count = std::env::var("METRICS_SIM_SEEDS")
        .ok()
        .map(|value| {
            value
                .parse::<u64>()
                .expect("METRICS_SIM_SEEDS must be a number")
        })
        .unwrap_or(64);
    assert!(count > 0, "METRICS_SIM_SEEDS must be greater than zero");
    count
}

#[test]
fn deterministic_crash_and_ha_sweep() {
    let mut saw_ha_loss = false;
    for seed in 0..seeds() {
        for mode in [
            DurabilityMode::DurableFrameLog,
            DurabilityMode::HaMicroBlockOnly { ha_confirmed: true },
        ] {
            match run_seed(seed, mode) {
                Ok(loss) => saw_ha_loss |= !mode.has_log() && loss,
                Err(error) => panic!("seed {seed} {mode:?}: {error}"),
            }
        }
    }
    assert!(
        saw_ha_loss,
        "HA sweep never observed nonzero single-node loss"
    );
}

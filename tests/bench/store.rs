//! Frozen benchmarks for metrics_store ingest, direct ring reads, startup recovery, and BlockCache.
#[path = "../common/alloc.rs"]
mod alloc;

use metrics_store::*;
use metrics_wire as wire;
use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::{Duration, Instant};

const NOW: u64 = 1_700_000_000_000;
const SECOND: u64 = 1_000;
const MINUTE: u64 = 60 * SECOND;
const ZSTD_LEVEL: u8 = 3;

fn system_source(id: u64) -> Vec<u8> {
    FrameSource::new(id, Grant::root(), PrincipalRole::System, Labels::empty())
        .encode()
        .unwrap()
}

fn make_plan(prefix: &str, metric: &str, preds: Vec<LabelPredicate>) -> AuthorizedPlan {
    let sel = ScopeSelector::new(ScopeKind::Recursive, prefix).unwrap();
    let plan = Plan::new(
        sel,
        QueryKind::Metrics {
            name: metric.into(),
            rate: RateOp::Increase { window_ms: SECOND },
            aggregate: AggregateOp::Sum,
            group_by: vec![],
            topk: None,
        },
        preds,
        WindowSpec {
            every_ms: SECOND,
            staleness_ms: 5 * MINUTE,
        },
    )
    .unwrap();
    authorize_plan(plan, Grant::root()).unwrap()
}

fn store_config(max_series: u32, max_coverage_bytes: u64) -> StoreConfig {
    let mut c = StoreConfig::new(DurabilityMode::DurableFrameLog);
    c.max_ring_bytes = 512 << 20;
    c.max_series = max_series;
    c.max_series_per_scope = max_series;
    c.max_children_per_prefix = 1024;
    c.max_points_per_series = 4096;
    c.max_events_per_scope = 4096;
    c.max_coverage_bytes = max_coverage_bytes;
    c.flush_ms = 60 * SECOND;
    c.window_ms = 15 * MINUTE;
    c
}

fn encode_frame(run_id: u128, batch_id: u64, build: impl FnOnce(&mut wire::Batch)) -> Vec<u8> {
    let mut batch = wire::Batch::new(wire::RunId::new(run_id).unwrap(), batch_id);
    build(&mut batch);
    batch.encode().unwrap()
}

fn push_total(
    batch: &mut wire::Batch,
    ts: u64,
    scope: &str,
    name: &str,
    labels: wire::Labels,
    value: u64,
    start: Option<u64>,
) {
    batch
        .push_sample(
            wire::MetricSample::new_typed(
                ts,
                scope,
                name,
                labels,
                wire::SeriesKind::CumulativeCounterInt,
                start,
                wire::SampleValue::Counter(wire::CounterValue::Integer(value)),
            )
            .unwrap(),
        )
        .unwrap();
}

fn push_delta(
    batch: &mut wire::Batch,
    ts: u64,
    scope: &str,
    name: &str,
    labels: wire::Labels,
    value: u64,
) {
    batch
        .push_sample(
            wire::MetricSample::new_typed(
                ts,
                scope,
                name,
                labels,
                wire::SeriesKind::DeltaCounterInt { window_ms: 100 },
                None,
                wire::SampleValue::Counter(wire::CounterValue::Integer(value)),
            )
            .unwrap(),
        )
        .unwrap();
}

fn push_gauge(
    batch: &mut wire::Batch,
    ts: u64,
    scope: &str,
    name: &str,
    labels: wire::Labels,
    value: i64,
) {
    batch
        .push_sample(
            wire::MetricSample::new_typed(
                ts,
                scope,
                name,
                labels,
                wire::SeriesKind::GaugeInt,
                None,
                wire::SampleValue::Gauge(wire::GaugeValue::Integer(value)),
            )
            .unwrap(),
        )
        .unwrap();
}

fn push_event(batch: &mut wire::Batch, seq: u64, ts: u64, scope: &str, kind: &str) {
    batch
        .push_event(wire::Event::new(seq, ts, scope, kind, wire::Labels::empty()).unwrap())
        .unwrap();
}

/// Exact #151 workload from tests/metrics_store/bench.rs::ingest_and_reopen.
fn bench_ingest_151() {
    let mut config = store_config(256, 64 << 20);
    config.max_ring_bytes = 64 << 20;
    let src = system_source(1);
    let mut input = Vec::new();
    for i in 0..128u64 {
        let mut e = Envelope::new(&src).unwrap();
        for j in 0..2u64 {
            let batch_id = i * 2 + j + 1;
            let bytes = encode_frame(1, batch_id, |b| {
                push_event(b, batch_id, NOW, "a", "open");
                for k in 0..128u64 {
                    let at = NOW + batch_id;
                    let name = format!("s{k}");
                    if k % 4 == 0 {
                        push_total(
                            b,
                            at,
                            "a",
                            &name,
                            wire::Labels::empty(),
                            at - NOW,
                            Some(NOW - 1000),
                        );
                    } else {
                        push_delta(b, at, "a", &name, wire::Labels::empty(), k + 1);
                    }
                }
            });
            e.push_frame(&bytes).unwrap();
        }
        input.push(e);
    }
    let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
    let alloc_before = alloc::allocations();
    let mut bytes = 0usize;
    let mut stored = 0u64;
    let start = Instant::now();
    for e in &input {
        let rec = engine.prepare(NOW, e).unwrap();
        bytes += rec.len();
        let sum = engine.commit_append().unwrap();
        stored += sum.stored as u64;
        black_box(rec);
    }
    let elapsed = start.elapsed();
    let allocs = alloc::allocations() - alloc_before;
    assert_eq!(stored, 32768);
    println!(
        "ingest_151 ns/sample={:.2} bytes={} alloc/sample={:.2}",
        elapsed.as_nanos() as f64 / 32768.0,
        bytes,
        allocs as f64 / 32768.0,
    );
}

/// 10,000 series (75% cumulative, 12.5% delta, 12.5% gauge), 10 batches/tick × 50 ticks (5s @ 10Hz).
fn build_10k_envelopes(ticks: u64, series: u64, batches_per_tick: u64) -> Vec<(u64, Envelope)> {
    let src = system_source(1);
    let per_batch = series / batches_per_tick;
    let mut out = Vec::with_capacity(ticks as usize);
    let mut batch_id = 0u64;
    for tick in 0..ticks {
        let ts = NOW + tick * 100;
        let mut env = Envelope::new(&src).unwrap();
        for b in 0..batches_per_tick {
            batch_id += 1;
            let base = b * per_batch;
            let bytes = encode_frame(1, batch_id, |batch| {
                for j in 0..per_batch {
                    let idx = base + j;
                    let mut labels = wire::Labels::empty();
                    labels.insert("host", &format!("h{:04}", idx)).unwrap();
                    labels
                        .insert("region", if idx % 2 == 0 { "us-east" } else { "us-west" })
                        .unwrap();
                    let scope = "tenant/app";
                    match idx % 8 {
                        0 => push_delta(batch, ts, scope, "reqs", labels, 10),
                        1 => push_gauge(batch, ts, scope, "temp", labels, (tick as i64) + 1),
                        _ => push_total(
                            batch,
                            ts,
                            scope,
                            "bytes",
                            labels,
                            (tick + 1) * 100,
                            Some(NOW - 1000),
                        ),
                    }
                }
            });
            env.push_frame(&bytes).unwrap();
        }
        out.push((ts, env));
    }
    out
}

fn bench_ingest_10k(with_live: bool) {
    let series = 10_000u64;
    let ticks = if with_live { 15u64 } else { 25u64 };
    let batches_per_tick = 10u64;
    let envelopes = build_10k_envelopes(ticks, series, batches_per_tick);
    let config = store_config(16_384, 256 << 20);
    let mut engine = Engine::new(config, 11, 22, NOW).unwrap();
    if with_live {
        let auth = make_plan("tenant", "bytes", vec![]);
        let id = engine
            .follow(auth, TimeRange::live(NOW), CompactConfig::new(), NOW)
            .unwrap();
        engine.offered(id).unwrap();
        assert!(engine.plan_reads(id).unwrap());
        let _ = engine.take_history(id).unwrap();
    }

    let mut prep_dur = Duration::ZERO;
    let mut commit_dur = Duration::ZERO;
    let mut bytes = 0usize;
    let mut stored = 0u64;
    let alloc_before = alloc::allocations();
    // Warm up tick 0 (initial series creation), measure steady-state ticks 1..ticks.
    let (ts0, ref env0) = envelopes[0];
    let rec0 = engine.prepare(ts0, env0).unwrap();
    black_box(rec0);
    stored += engine.commit_append().unwrap().stored as u64;
    let alloc_steady = alloc::allocations();

    for (ts, env) in &envelopes[1..] {
        let t0 = Instant::now();
        let rec = engine.prepare(*ts, env).unwrap();
        let t1 = Instant::now();
        bytes += rec.len();
        let sum = engine.commit_append().unwrap();
        let t2 = Instant::now();
        prep_dur += t1 - t0;
        commit_dur += t2 - t1;
        stored += sum.stored as u64;
        black_box(rec);
    }
    let allocs = alloc::allocations() - alloc_steady;
    let _ = alloc_before;
    let steady_samples = (ticks - 1) * series;
    assert_eq!(stored, ticks * series);
    let label = if with_live {
        "ingest_10k_live"
    } else {
        "ingest_10k"
    };
    println!(
        "{label} total_ns/sample={:.2} prepare_ns/sample={:.2} commit_ns/sample={:.2} bytes={} alloc/sample={:.2}",
        (prep_dur + commit_dur).as_nanos() as f64 / steady_samples as f64,
        prep_dur.as_nanos() as f64 / steady_samples as f64,
        commit_dur.as_nanos() as f64 / steady_samples as f64,
        bytes,
        allocs as f64 / steady_samples as f64,
    );
}

fn bench_ring_query() {
    let series = 10_000u64;
    let ticks = 5u64; // 50,000 unflushed samples
    let envelopes = build_10k_envelopes(ticks, series, 10);
    let config = store_config(16_384, 256 << 20);
    let mut engine = Engine::new(config, 31, 42, NOW).unwrap();
    let mut last_ts = NOW;
    for (ts, env) in &envelopes {
        let _ = engine.prepare(*ts, env).unwrap();
        engine.commit_append().unwrap();
        last_ts = *ts;
    }
    let range = TimeRange::closed(NOW, last_ts + 1).unwrap();
    let compact = CompactConfig::new();

    // Narrow: 1 exact series out of 10,000
    let run_query = |engine: &mut Engine,
                     name: &str,
                     make_preds: fn() -> Vec<LabelPredicate>,
                     iters: u32,
                     expected_series: usize| {
        let mut total_dur = Duration::ZERO;
        let alloc_before = alloc::allocations();
        for _ in 0..iters {
            let auth = make_plan("tenant", "bytes", make_preds());
            let t0 = Instant::now();
            let id = engine.open_query(auth, range, compact, last_ts).unwrap();
            engine.offered(id).unwrap();
            assert!(engine.plan_reads(id).unwrap());
            assert!(engine.wants_page(id).is_none());
            let frame = engine.take_history(id).unwrap();
            total_dur += t0.elapsed();
            assert_eq!(frame.series_count() as usize, expected_series);
            black_box(frame);
        }
        let allocs = alloc::allocations() - alloc_before;
        println!(
            "ring_query_{name} ms/query={:.3} series={} alloc/query={:.1}",
            total_dur.as_secs_f64() * 1000.0 / iters as f64,
            expected_series,
            allocs as f64 / iters as f64,
        );
    };

    run_query(
        &mut engine,
        "narrow",
        || {
            vec![LabelPredicate {
                key: "host".into(),
                op: PredicateOp::Equal("h0002".into()),
            }]
        },
        20,
        1,
    );
    run_query(
        &mut engine,
        "half",
        || {
            vec![LabelPredicate {
                key: "region".into(),
                op: PredicateOp::Equal("us-east".into()),
            }]
        },
        10,
        3750,
    );
    run_query(&mut engine, "all", Vec::new, 10, 7500);
}

struct MemLog {
    files: BTreeMap<String, Vec<u8>>,
    objects: BTreeMap<String, Vec<u8>>,
    encoder: metrics_block::ZstdEncoder,
}

impl MemLog {
    fn new() -> Self {
        Self {
            files: BTreeMap::new(),
            objects: BTreeMap::new(),
            encoder: metrics_block::ZstdEncoder::new(),
        }
    }

    fn flush(&mut self, journal: &mut Journal, engine: &mut Engine, now_ms: u64) {
        loop {
            match journal.next(engine, now_ms).unwrap() {
                Persist::Idle => return,
                Persist::Compress => {
                    let stored = self
                        .encoder
                        .compress(engine.page().unwrap(), ZSTD_LEVEL)
                        .unwrap();
                    engine.supply(stored).unwrap();
                    continue;
                }
                Persist::File => {
                    let name = journal.name().unwrap().to_owned();
                    self.files
                        .insert(name, engine.flush_file().unwrap().to_vec());
                }
                Persist::Publish { at } => {
                    let key = engine.flush_key(at).unwrap().to_owned();
                    let bytes = engine.flush_bytes(at).unwrap().to_vec();
                    self.objects.entry(key).or_insert(bytes);
                }
                Persist::Checkpoint => {
                    let name = journal.name().unwrap().to_owned();
                    self.files
                        .insert(name, engine.flush_checkpoint().unwrap().to_vec());
                }
                Persist::Retire => {
                    let name = journal.retiring().unwrap().to_owned();
                    self.files.remove(&name);
                    journal.retired(true);
                    continue;
                }
                Persist::Committed => return,
            }
            journal.persisted(engine, now_ms).unwrap();
        }
    }

    fn append(&mut self, journal: &mut Journal, engine: &mut Engine, now_ms: u64, env: &Envelope) {
        let rec = engine.prepare(now_ms, env).unwrap();
        journal.append(engine).unwrap();
        let name = journal.active().unwrap().to_owned();
        self.files.entry(name).or_default().extend_from_slice(&rec);
        journal.appended(rec.len() as u64).unwrap();
        engine.commit_append().unwrap();
    }

    fn recover(&self, config: StoreConfig, now_ms: u64) -> (Engine, usize, usize, usize) {
        let mut files = self.files.clone();
        let mut objects = self.objects.clone();
        let mut engine = Engine::new(config, 91, 92, now_ms).unwrap();
        let mut journal = Journal::new();
        let mut recovery = Recovery::new();
        for name in files.keys() {
            recovery.discover(name).unwrap();
        }
        let mut input = None;
        let mut flush_reads = 0usize;
        let mut decompresses = 0usize;
        let mut seg_reads = 0usize;
        loop {
            let action = recovery
                .advance(&mut journal, &mut engine, now_ms, input)
                .unwrap();
            input = None;
            let name = recovery.name().map(str::to_owned);
            match action {
                Reload::Discard => {
                    files.remove(name.as_deref().unwrap());
                }
                Reload::Checkpoint => {
                    input = files.get(name.as_deref().unwrap()).cloned();
                }
                Reload::File => {
                    flush_reads += 1;
                    input = Some(files.get(name.as_deref().unwrap()).unwrap().clone());
                }
                Reload::Segment => {
                    seg_reads += 1;
                    input = Some(files.get(name.as_deref().unwrap()).unwrap().clone());
                }
                Reload::Publish => {
                    let key = name.unwrap();
                    let bytes = recovery.bytes().unwrap().to_vec();
                    objects.entry(key).or_insert(bytes);
                }
                Reload::Replace => {
                    files.insert(name.unwrap(), recovery.bytes().unwrap().to_vec());
                }
                Reload::Decompress { raw_len } => {
                    decompresses += 1;
                    input = Some(
                        metrics_block::decompress(recovery.bytes().unwrap(), raw_len).unwrap(),
                    );
                }
                Reload::Truncate { len } => {
                    files
                        .get_mut(name.as_deref().unwrap())
                        .unwrap()
                        .truncate(len as usize);
                }
                Reload::Flush => {
                    let mut tmp = MemLog {
                        files,
                        objects,
                        encoder: metrics_block::ZstdEncoder::new(),
                    };
                    tmp.flush(&mut journal, &mut engine, now_ms);
                    files = tmp.files;
                    objects = tmp.objects;
                }
                Reload::Retire => {
                    let n = journal.retiring().unwrap().to_owned();
                    files.remove(&n);
                    journal.retired(true);
                }
                Reload::Done => return (engine, flush_reads, decompresses, seg_reads),
                Reload::List => unreachable!(),
            }
        }
    }
}

fn bench_recovery(evicted: bool) {
    // 36 flushes + 5s WAL (50 envelopes × 1,000 samples = 50,000 WAL samples).
    // Clean: 5,000 cumulative series × 36 flushes = 180,000 flushed series across 10 tenants.
    // Evicted: 1,000 distinct series per flush with tight Coverage budget so flush 0 is evicted.
    let series_per_flush = if evicted { 1000u64 } else { 5000u64 };
    let max_cov = if evicted { 400_000 } else { 256 << 20 };
    let config = store_config(16_384, max_cov);
    let mut mem = MemLog::new();
    let mut engine = Engine::new(config, 71, 72, NOW).unwrap();
    let mut journal = Journal::new();
    let src = system_source(1);
    let mut batch_id = 0u64;
    let mut now = NOW;

    for f in 0..36u64 {
        now = NOW + f * 5 * SECOND;
        let mut env = Envelope::new(&src).unwrap();
        let chunks = series_per_flush / 1000;
        for c in 0..chunks {
            batch_id += 1;
            let base = c * 1000;
            // Include a unique cumulative stream in flush 0 ("early_stream") that never appears in later flushes.
            let bytes = encode_frame(1, batch_id, |b| {
                if f == 0 && c == 0 {
                    push_total(
                        b,
                        now,
                        "t0/app",
                        "early_stream",
                        wire::Labels::empty(),
                        1000,
                        Some(NOW - 1000),
                    );
                }
                for j in 0..1000u64 {
                    let s = base + j;
                    let tenant = s % 10;
                    let scope = format!("t{tenant}/app");
                    // In evicted mode, rotate stream names each flush so Coverage overflows and evicts flush 0.
                    let name = if evicted {
                        format!("c_{f}_{s}")
                    } else {
                        format!("c_{s}")
                    };
                    push_total(
                        b,
                        now,
                        &scope,
                        &name,
                        wire::Labels::empty(),
                        (f + 1) * 100 + s,
                        Some(NOW - 1000),
                    );
                }
            });
            env.push_frame(&bytes).unwrap();
        }
        mem.append(&mut journal, &mut engine, now, &env);
        mem.flush(&mut journal, &mut engine, now);
    }

    // 5 seconds of WAL (50 envelopes × 1,000 samples = 50,000 samples)
    for w in 0..50u64 {
        now += 100;
        let mut env = Envelope::new(&src).unwrap();
        batch_id += 1;
        let bytes = encode_frame(1, batch_id, |b| {
            for s in 0..1000u64 {
                let tenant = s % 10;
                let scope = format!("t{tenant}/app");
                let name = if evicted {
                    format!("w_{s}")
                } else {
                    format!("c_{s}")
                };
                push_total(
                    b,
                    now,
                    &scope,
                    &name,
                    wire::Labels::empty(),
                    10_000 + (w + 1) * 10 + s,
                    Some(NOW - 1000),
                );
            }
        });
        env.push_frame(&bytes).unwrap();
        mem.append(&mut journal, &mut engine, now, &env);
    }

    let flush_files = mem.files.keys().filter(|k| k.ends_with(".flush")).count();
    let wal_bytes: usize = mem
        .files
        .iter()
        .filter(|(k, _)| k.ends_with(".log"))
        .map(|(_, v)| v.len())
        .sum();
    let flush_bytes: usize = mem
        .files
        .iter()
        .filter(|(k, _)| k.ends_with(".flush"))
        .map(|(_, v)| v.len())
        .sum();
    assert_eq!(flush_files, 36);

    let iters = 3u32;
    let mut best = Duration::MAX;
    let mut total = Duration::ZERO;
    let mut stats = (0, 0, 0);
    for _ in 0..iters {
        let t0 = Instant::now();
        let (mut recovered, fr, dc, sr) = mem.recover(config, now + 100);
        let d = t0.elapsed();
        total += d;
        best = best.min(d);
        stats = (fr, dc, sr);
        // Verify early_stream continuation does not spike!
        let mut env = Envelope::new(&src).unwrap();
        let bytes = encode_frame(1, batch_id + 1, |b| {
            push_total(
                b,
                now + 100,
                "t0/app",
                "early_stream",
                wire::Labels::empty(),
                1050,
                Some(NOW - 1000),
            );
        });
        env.push_frame(&bytes).unwrap();
        let _ = recovered.prepare(now + 100, &env).unwrap();
        recovered.commit_append().unwrap();
        let auth = make_plan("t0", "early_stream", vec![]);
        let id = recovered
            .open_query(
                auth,
                TimeRange::closed(now + 100, now + 101).unwrap(),
                CompactConfig::new(),
                now + 100,
            )
            .unwrap();
        recovered.offered(id).unwrap();
        assert!(recovered.plan_reads(id).unwrap());
        let frame = recovered.take_history(id).unwrap();
        assert_eq!(frame.series_count(), 1);
        assert_eq!(
            frame.point_integer(0, 0),
            Some(50),
            "early_stream must increase by 50, not spike to 1050"
        );
        black_box(recovered);
    }
    let label = if evicted {
        "recovery_evicted"
    } else {
        "recovery_clean"
    };
    println!(
        "{label} ms={:.2} best_ms={:.2} flush_files={} flush_bytes={} wal_bytes={} flush_reads={} decompresses={} seg_reads={}",
        total.as_secs_f64() * 1000.0 / iters as f64,
        best.as_secs_f64() * 1000.0,
        flush_files,
        flush_bytes,
        wal_bytes,
        stats.0,
        stats.1,
        stats.2,
    );
}

fn bench_cache() {
    let config = store_config(16_384, 256 << 20);
    let mut mem = MemLog::new();
    let mut engine = Engine::new(config, 51, 52, NOW).unwrap();
    let mut journal = Journal::new();
    let src = system_source(1);
    let mut batch_id = 0u64;
    // Create 10 blocks for tenant "t0", each with 1,000 series.
    for b_idx in 0..10u64 {
        let ts = NOW + b_idx * 10 * SECOND;
        let mut env = Envelope::new(&src).unwrap();
        batch_id += 1;
        let bytes = encode_frame(1, batch_id, |b| {
            for s in 0..1000u64 {
                let mut labels = wire::Labels::empty();
                labels.insert("host", &format!("h{:04}", s)).unwrap();
                push_delta(b, ts, "t0/app", "reqs", labels, 1);
            }
        });
        env.push_frame(&bytes).unwrap();
        mem.append(&mut journal, &mut engine, ts, &env);
        mem.flush(&mut journal, &mut engine, ts);
    }
    let mut cache = BlockCache::seeded(256 << 20, 99).unwrap();
    let keys: Vec<String> = mem.objects.keys().cloned().collect();
    assert_eq!(keys.len(), 10);
    for key in &keys {
        assert!(cache.insert_block(key, &mem.objects[key]).unwrap());
    }
    let range = TimeRange::closed(NOW, NOW + 200 * SECOND).unwrap();
    let compact = CompactConfig::new();

    let iters = 100u32;
    let alloc_before = alloc::allocations();
    let mut add_dur = Duration::ZERO;
    let mut whole = Duration::ZERO;
    for _ in 0..iters {
        let auth = make_plan("t0", "reqs", vec![]);
        let begun = Instant::now();
        let id = engine
            .open_query(auth, range, compact, NOW + 200 * SECOND)
            .unwrap();
        for key in &keys {
            engine.offer(id, key).unwrap();
        }
        engine.offered(id).unwrap();
        let t0 = Instant::now();
        while engine.wants_block(id).is_some() {
            engine.add_cached(id, &mut cache).unwrap();
        }
        add_dur += t0.elapsed();
        assert!(engine.plan_reads(id).unwrap());
        while let Some(page) = engine.wants_page(id) {
            let key = engine.wants_page_of(id).unwrap().to_owned();
            let raw = metrics_block::decompress(cache.stored(&key, page.at).unwrap(), page.raw_len);
            engine.supply_page(id, &raw.unwrap()).unwrap();
        }
        assert_eq!(engine.take_history(id).unwrap().series_count(), 1000);
        whole += begun.elapsed();
    }
    let allocs = alloc::allocations() - alloc_before;
    println!(
        "cache_add us/query={:.1} whole_us/query={:.1} blocks={} alloc/query={:.1}",
        add_dur.as_secs_f64() * 1e6 / iters as f64,
        whole.as_secs_f64() * 1e6 / iters as f64,
        keys.len(),
        allocs as f64 / iters as f64,
    );
}

fn main() {
    let selected = std::env::args().nth(1);
    let run = |what: &str| selected.as_deref().is_none_or(|arg| arg == what);
    if run("ingest_151") {
        bench_ingest_151();
    }
    if run("ingest_10k") {
        bench_ingest_10k(false);
    }
    if run("ingest_10k_live") {
        bench_ingest_10k(true);
    }
    if run("ring_query") {
        bench_ring_query();
    }
    if run("recovery_clean") {
        bench_recovery(false);
    }
    if run("recovery_evicted") {
        bench_recovery(true);
    }
    if run("cache_add") {
        bench_cache();
    }
}

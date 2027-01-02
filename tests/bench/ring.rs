//! Frozen v4 workloads. The allocator also counts temporary growth during ingest.
#[path = "../common/alloc.rs"]
mod alloc;
use metrics_ring as ring;
use metrics_wire::*;
use std::hint::black_box;
use std::time::{Duration, Instant};

const WIDTH: u64 = 512;
const TICKS: u64 = 1200;
const START: u64 = 1_000_000_000;

fn time<T>(name: &str, iterations: u64, width: u64, mut op: impl FnMut() -> T) {
    drop(black_box(op()));
    let before = alloc::allocations();
    let start = Instant::now();
    for _ in 0..iterations {
        drop(black_box(op()));
    }
    let ns = start.elapsed().as_nanos() as f64 / (width * iterations) as f64;
    let allocations = (alloc::allocations() - before) as f64 / iterations as f64;
    println!("{name} ns/sample={ns:.3} alloc/op={allocations:.2}");
}

fn sketch() {
    use metrics_sketch::*;
    let make = |count| {
        let runs: Vec<_> = (0..64).map(|offset| BucketRun { offset, count }).collect();
        ExpHistogram::from_runs(
            Scale::new(3).unwrap(),
            BucketLimit::new(160).unwrap(),
            NonNegativeFinite::new(0.).unwrap(),
            0,
            &runs,
            &[],
            count * 64,
            Finite::new(64.0 * count as f64).unwrap(),
            None,
        )
        .unwrap()
    };
    let mut a = make(2);
    let b = make(1);
    time("subtract64", 100_000, 1, || {
        a.sub_delta(black_box(&b)).unwrap()
    });
    time("merge64", 100_000, 1, || a.merge(black_box(&b)).unwrap());
}

fn wire_batch(kind: SeriesKind, tick: u64, groups: u64) -> Batch {
    keyed_batch(kind, tick, (0..WIDTH).map(|i| groups - i % groups))
}

fn keyed_batch(kind: SeriesKind, tick: u64, keys: impl Iterator<Item = u64>) -> Batch {
    let mut batch = Batch::new(RunId::new(1).unwrap(), tick);
    for key in keys {
        let mut labels = Labels::empty();
        labels.insert("region", "west").unwrap();
        labels.insert("node", &format!("node-{key:04}")).unwrap();
        let count = tick + 1;
        let value = match kind {
            SeriesKind::GaugeInt => SampleValue::Gauge(GaugeValue::Integer(tick as i64)),
            SeriesKind::DeltaHistogram { .. } | SeriesKind::CumulativeHistogram => {
                let runs = std::array::from_fn::<_, 8, _>(|offset| BucketRun {
                    offset: offset as i32,
                    count,
                });
                SampleValue::Histogram(
                    ExpHistogram::from_runs(
                        Scale::new(3).unwrap(),
                        BucketLimit::new(160).unwrap(),
                        NonNegativeFinite::new(0.).unwrap(),
                        0,
                        &runs,
                        &[],
                        8 * count,
                        Finite::new((8 * count) as f64).unwrap(),
                        None,
                    )
                    .unwrap(),
                )
            }
            _ => SampleValue::Counter(CounterValue::Integer(count)),
        };
        let start = matches!(
            kind,
            SeriesKind::CumulativeCounterInt | SeriesKind::CumulativeHistogram
        )
        .then_some(START);
        batch
            .push_sample(
                MetricSample::new_typed(
                    START + tick * 100,
                    "tenant/app",
                    "value",
                    labels,
                    kind,
                    start,
                    value,
                )
                .unwrap(),
            )
            .unwrap();
    }
    batch
}

// Same values and labels as the repeated-key workload. Only the first
// sample needs metadata. Check the frame before timing either path.
fn repeated_group() -> Batch {
    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    let mut labels = Labels::empty();
    labels.insert("region", "west").unwrap();
    labels.insert("node", "node-0001").unwrap();
    let value = || SampleValue::Gauge(GaugeValue::Integer(1));
    let at = START + 100;
    let sample = MetricSample::new_typed(
        at,
        "tenant/app",
        "value",
        labels,
        SeriesKind::GaugeInt,
        None,
        value(),
    )
    .unwrap();
    let group = batch.push_series(sample).unwrap();
    for _ in 1..WIDTH {
        batch.push_point(group, at, None, value()).unwrap();
    }
    batch
}

fn wire() {
    assert_eq!(
        repeated_group().encode().unwrap(),
        wire_batch(SeriesKind::GaugeInt, 1, 1).encode().unwrap()
    );
    time("build-by-index", 1024, WIDTH, repeated_group);
    let mut keys: Vec<_> = (1..=1024u64).collect();
    let mut seed = 31u64;
    for i in (1..keys.len()).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        keys.swap(i, (seed >> 32) as usize % (i + 1));
    }
    time("build-shuffled", 128, keys.len() as u64, || {
        keyed_batch(SeriesKind::GaugeInt, 1, keys.iter().copied())
    });
    for (name, groups) in [("reverse", WIDTH), ("repeated", 1)] {
        let make = || wire_batch(SeriesKind::GaugeInt, 1, groups);
        let batch = make();
        let bytes = batch.encode().unwrap();
        time(&format!("build-{name}"), 256, WIDTH, make);
        time(&format!("encode-{name}"), 1024, WIDTH, || {
            batch.encode().unwrap()
        });
        time(&format!("decode-{name}"), 1024, WIDTH, || {
            Batch::decode(black_box(&bytes)).unwrap()
        });
    }
}

fn ingest(name: &str, kind: SeriesKind) {
    use ring::*;
    let before = alloc::live();
    let mut config = LimitsConfig::new(1 << 30, WIDTH as u32, WIDTH as u32, 4);
    config.max_points_per_series = 4096;
    let mut ring = HotRing::new(
        Limits::new(config).unwrap(),
        new_seed(1, 2).unwrap(),
        CollectorTime::new(START),
    )
    .unwrap();
    let empty = alloc::live();
    let source = Source::new(1, Grant::root(), PrincipalRole::System, Labels::empty());
    let mut elapsed = Duration::ZERO;
    let mut allocations = 0;
    for tick in 0..TICKS {
        let bytes = wire_batch(kind, tick, WIDTH).encode().unwrap();
        let batch = Batch::decode(&bytes).unwrap();
        let count = alloc::allocations();
        let start = Instant::now();
        let outcome = ring.ingest(CollectorTime::new(START + tick * 100), &source, &batch);
        if tick >= TICKS / 2 {
            elapsed += start.elapsed();
            allocations += alloc::allocations() - count;
        }
        // Leave the queue empty for the next tick so every timed ingest publishes.
        assert!(!ring.is_lagged());
        for _ in 0..WIDTH {
            assert!(matches!(ring.next_delta(), Some(IngestDelta::Point { .. })));
        }
        assert!(ring.next_delta().is_none());
        assert!(
            matches!(outcome,IngestOutcome::Committed(it) if it.stored as u64 == WIDTH),
            "{name} {tick}: {outcome:?}"
        );
    }
    assert_eq!(ring.series_count() as u64, WIDTH);
    assert_eq!(ring.stats().evicted_points, 0);
    let samples = (WIDTH * TICKS) as f64;
    let live = alloc::live();
    println!(
        "ring-{name} ns/sample={:.3} B/sample={:.3} growth-B/sample={:.3} alloc/batch={:.3}",
        elapsed.as_nanos() as f64 * 2. / samples,
        (live - before) as f64 / samples,
        (live - empty) as f64 / samples,
        allocations as f64 * 2. / TICKS as f64
    );
    black_box(&ring);
}

fn main() {
    let selected = std::env::args().nth(1);
    assert!(matches!(
        selected.as_deref(),
        None | Some("core" | "sketch" | "wire" | "ring")
    ));
    let run = |what| selected.as_deref().is_none_or(|arg| arg == what);
    if run("core") {
        time("get1", 10_000_000, 1, || {
            metrics_core::decode_varint(black_box(&[42])).unwrap()
        });
        time("put1", 2_000_000, 1, || {
            metrics_core::encode_varint(black_box(42)).unwrap()
        });
    }
    if run("wire") {
        wire();
    }
    if run("sketch") {
        sketch();
    }
    if run("ring") {
        ingest("gauge", SeriesKind::GaugeInt);
        ingest("delta", SeriesKind::DeltaCounterInt { window_ms: 100 });
        ingest("cumulative", SeriesKind::CumulativeCounterInt);
        ingest("hist-delta", SeriesKind::DeltaHistogram { window_ms: 100 });
        ingest("hist-cumulative", SeriesKind::CumulativeHistogram);
    }
}

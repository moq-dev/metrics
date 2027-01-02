//! What a sample and a tick cost with 10,000 active series and 20 or 100 views. `just bench-live` runs it.

use metrics_live::*;
use std::time::{Duration, Instant};

const START: u64 = 1_000_000_000;
const SERIES: u64 = 10_000;
const STEPS: u64 = 40;
/// Steps before anything is measured, so that the windows are full.
const WARM: u64 = 12;

const QUERIES: [&str; 20] = [
    "metrics('cdn/**', 'bytes') | rate(10s) | sum",
    "metrics('cdn/**', 'bytes') | rate(10s) | sum by (region)",
    "metrics('cdn/**', 'bytes') | rate(10s) | sum by (node)",
    "metrics('cdn/**', 'bytes') | rate(10s) | sum by (prefix(1))",
    "metrics('cdn/**', 'bytes') | rate(10s) | sum by (prefix(1)) | topk(10, value)",
    "metrics('cdn/**', 'bytes') | increase(10s) | avg by (region, node)",
    "metrics('cdn/**', 'bytes') | increase(10s) | count by (region)",
    "metrics('cdn/**', 'bytes') | increase(10s) | count_distinct(node) by (region)",
    "metrics('cdn/**', 'bytes') | rate(10s) | sum by (region) | where node == 'n1'",
    "metrics('cdn/p1/**', 'bytes') | rate(10s) | sum by (region)",
    "metrics('cdn/**', 'load') | raw | sum by (region)",
    "metrics('cdn/**', 'load') | raw | avg by (node)",
    "metrics('cdn/**', 'load') | raw | max by (region)",
    "metrics('cdn/**', 'load') | raw | min by (node)",
    "metrics('cdn/**', 'load') | raw | max by (prefix(1)) | topk(10, value)",
    "metrics('cdn/**', 'load') | delta(10s) | sum by (region)",
    "metrics('cdn/**', 'latency') | increase(10s) | histogram_quantile(0.5) by (region)",
    "metrics('cdn/**', 'latency') | increase(10s) | histogram_quantile(0.99) by (region)",
    "metrics('cdn/**', 'latency') | increase(10s) | count by (region)",
    "metrics('cdn/**', 'latency') | increase(10s) | sum by (node)",
];

struct Rng(u64);

impl Rng {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) % limit
    }
}

fn sample(rng: &mut Rng, series: u64, at: u64) -> MetricSample {
    let mut labels = Labels::empty();
    let region = ["eu", "us", "ap", "sa"][(series % 4) as usize];
    labels.insert("region", region).unwrap();
    labels
        .insert("node", &format!("n{}", series / 4 % 25))
        .unwrap();
    // 3,334 broadcasts of 100 projects, each with a counter, a gauge and a histogram.
    let broadcast = series / 3;
    let scope = format!("cdn/p{}/b{broadcast}", broadcast % 100);
    let window_ms = 1000;
    let finite = |value: u64| Finite::new(value as f64 / 8.0).unwrap();
    let (name, kind, value) = match series % 3 {
        0 => (
            "bytes",
            SeriesKind::DeltaCounterInt { window_ms },
            SampleValue::Counter(CounterValue::Integer(rng.below(1_000_000))),
        ),
        1 => (
            "load",
            SeriesKind::GaugeFloat,
            SampleValue::Gauge(GaugeValue::Float(finite(rng.below(1000)))),
        ),
        _ => {
            let runs: Vec<_> = (0..8)
                .map(|run| BucketRun {
                    offset: run * 4 + rng.below(4) as i32,
                    count: 1 + rng.below(20),
                })
                .collect();
            let total = runs.iter().map(|run| run.count).sum();
            let scale = Scale::new(3).unwrap();
            let limit = BucketLimit::new(160).unwrap();
            let zero = NonNegativeFinite::new(0.0).unwrap();
            let sum = finite(total * 8);
            let made = ExpHistogram::from_runs(scale, limit, zero, 0, &runs, &[], total, sum, None);
            (
                "latency",
                SeriesKind::DeltaHistogram { window_ms },
                SampleValue::Histogram(made.unwrap()),
            )
        }
    };
    MetricSample::new_typed(at, &scope, name, labels, kind, None, value).unwrap()
}

/// The batches of one second, in which each series has one sample.
fn step(rng: &mut Rng, sent: &mut u64, now: u64, apart: u64) -> Vec<Batch> {
    let mut batches = vec![];
    for first in (0..SERIES).step_by(500) {
        *sent += 1;
        let mut batch = Batch::new(RunId::new(1).unwrap(), *sent);
        for series in first..(first + 500).min(SERIES) {
            batch
                .push_sample(sample(rng, series, now + first / 500 * apart))
                .unwrap();
        }
        batches.push(batch);
    }
    batches
}

struct Times {
    ingest: Duration,
    apply: Duration,
    /// The advance to a second, in which the points of an earlier one expire, and the frames of all views.
    advances: Vec<Duration>,
    frames: Vec<Duration>,
    bytes: usize,
}

/// Emitters either send all through the second, or all of them at its start.
fn run(queries: &[&str], is_spread: bool) -> Times {
    let mut limits = LimitsConfig::new(1_000_000_000, 20_000, 64, 4096);
    limits.max_prefixes = 8192;
    let limits = Limits::new(limits).unwrap();
    let seed = |key| new_seed(key, 2).unwrap();
    let mut ring = HotRing::new(limits, seed(1), CollectorTime::new(START)).unwrap();
    let mut engine = Engine::new(&ring, LiveConfig::new(), seed(3)).unwrap();
    let source = Source::new(1, Grant::root(), PrincipalRole::System, Labels::empty());
    for query in queries {
        let now = CollectorTime::new(START);
        subscribe_query(&mut engine, &mut ring, now, query, Grant::root()).unwrap();
    }
    assert_eq!(engine.view_count() as usize, queries.len());
    let mut rng = Rng(7);
    let mut sent = 0;
    let mut times = Times {
        ingest: Duration::ZERO,
        apply: Duration::ZERO,
        advances: vec![],
        frames: vec![],
        bytes: 0,
    };
    for second in 0..STEPS {
        let now = START + second * 1000;
        let is_measured = second >= WARM;
        // The points of an earlier second leave the windows: those since the last batch, or all at once.
        let start = Instant::now();
        engine.advance(&mut ring, CollectorTime::new(now)).unwrap();
        let advanced = start.elapsed();
        let start = Instant::now();
        let mut bytes = 0;
        let mut last = None;
        while let Some(id) = engine.next_due(last) {
            bytes += engine.frame(id).unwrap().len();
            last = Some(id);
        }
        let framed = start.elapsed();
        let apart = if is_spread { 50 } else { 0 };
        for (index, batch) in step(&mut rng, &mut sent, now, apart).iter().enumerate() {
            let now = now + index as u64 * apart;
            let start = Instant::now();
            let outcome = ring.ingest(CollectorTime::new(now), &source, batch);
            let ingested = start.elapsed();
            assert!(matches!(outcome, IngestOutcome::Committed(it) if it.stored == 500));
            let start = Instant::now();
            engine.advance(&mut ring, CollectorTime::new(now)).unwrap();
            if is_measured {
                times.ingest += ingested;
                times.apply += start.elapsed();
            }
        }
        if is_measured {
            times.advances.push(advanced);
            times.frames.push(framed);
            times.bytes += bytes;
        }
    }
    assert_eq!(u64::from(ring.series_count()), SERIES);
    times.advances.sort();
    times.frames.sort();
    times
}

fn main() {
    let samples = ((STEPS - WARM) * SERIES) as f64;
    let ns = |time: Duration| time.as_nanos() as f64 / samples;
    let us = |time: Duration| time.as_nanos() as f64 / 1000.0;
    println!(
        "{SERIES} series, one sample a second each, {} steps",
        STEPS - WARM
    );
    println!(
        "| Views | Ingest, ns/sample | Views, ns/sample | Expiry, µs (median, worst) | Frames, µs (median, worst) | Bytes a tick |"
    );
    println!("| --- | --- | --- | --- | --- | --- |");
    let row = |name: &str, queries: &[&str], is_spread: bool| {
        let it = run(queries, is_spread);
        let (middle, last) = (it.advances.len() / 2, it.advances.len() - 1);
        println!(
            "| {name} | {:.0} | {:.0} | {:.0}, {:.0} | {:.0}, {:.0} | {} |",
            ns(it.ingest),
            ns(it.apply),
            us(it.advances[middle]),
            us(it.advances[last]),
            us(it.frames[middle]),
            us(it.frames[last]),
            it.bytes / it.frames.len(),
        );
    };
    let focused = std::env::args().any(|arg| arg == "--focused");
    if !focused {
        row("none", &[], true);
    }
    row("all 20", &QUERIES, true);
    row("all 20, every series at the same time", &QUERIES, false);
    // Keep the same subscribers per series as the 20-view run. Each extra
    // view tracks a different metric that these emitters never send.
    let extra: Vec<_> = (0..80)
        .map(|i| format!("metrics('cdn/**', 'other{i}') | rate(10s) | sum"))
        .collect();
    let mut fanout = QUERIES.to_vec();
    fanout.extend(extra.iter().map(String::as_str));
    row("all 100", &fanout, true);
    if focused {
        return;
    }
    for query in QUERIES {
        row(&format!("`{query}`"), &[query], true);
    }
}

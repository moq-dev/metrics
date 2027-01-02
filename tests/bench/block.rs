//! How small blocks get and how fast they scan. `just bench-block` runs it.

use metrics_block::*;
use std::hint::black_box;
use std::time::Instant;

const START: u64 = 1_700_000_000_000;
const LEVEL: u8 = 3;
const GRANULE_SAMPLES: u32 = 65_536;

/// Marsaglia's xorshift64*.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }

    /// From `-size` to `size`.
    fn around(&mut self, size: i64) -> i64 {
        self.below(2 * size as u64 + 1) as i64 - size
    }
}

fn reals(items: impl Iterator<Item = f64>) -> Values {
    Values::reals(items.map(|it| Finite::new(it).unwrap()).collect()).unwrap()
}

/// What one series does, over a number of samples.
type Shape = (&'static str, SeriesKind, fn(&mut Rng, usize) -> Values);

const SHAPES: [Shape; 8] = [
    (
        "requests: a counter near 1,000/s",
        SeriesKind::CounterInt,
        |rng, count| {
            let rate = 900 + rng.below(200) as i64;
            Values::Integers((0..count).map(|_| (rate + rng.around(15)) as u64).collect())
        },
    ),
    (
        "errors: a counter that mostly rests",
        SeriesKind::CounterInt,
        |rng, count| Values::Integers((0..count).map(|_| u64::from(rng.below(50) == 0)).collect()),
    ),
    (
        "cpu seconds: a float counter in ms",
        SeriesKind::CounterFloat,
        |rng, count| {
            let items = (0..count).map(|_| (400 + rng.around(20)) as f64 / 1000.0);
            Values::positives(
                items
                    .map(|it| NonNegativeFinite::new(it).unwrap())
                    .collect(),
            )
            .unwrap()
        },
    ),
    (
        "connections: a gauge that drifts",
        SeriesKind::GaugeInt,
        |rng, count| {
            let mut now = 5000;
            Values::Signed(
                (0..count)
                    .map(|_| {
                        now += rng.around(3);
                        now
                    })
                    .collect(),
            )
        },
    ),
    (
        "memory: a gauge of 4 KiB pages",
        SeriesKind::GaugeInt,
        |rng, count| {
            let mut now = 2 << 30;
            Values::Signed(
                (0..count)
                    .map(|_| {
                        if rng.below(4) == 0 {
                            now += 4096 * rng.around(20);
                        }
                        now
                    })
                    .collect(),
            )
        },
    ),
    (
        "load: a float gauge of two decimals",
        SeriesKind::GaugeFloat,
        |rng, count| {
            let mut now = 5000;
            reals((0..count).map(|_| {
                now += rng.around(10);
                now as f64 / 100.0
            }))
        },
    ),
    (
        "limit: a float gauge that rests",
        SeriesKind::GaugeFloat,
        |rng, count| {
            let value = rng.below(100) as f64;
            reals((0..count).map(|_| value))
        },
    ),
    (
        "noise: a float gauge of all 53 bits",
        SeriesKind::GaugeFloat,
        |rng, count| {
            let mut now = 0.5;
            reals((0..count).map(|_| {
                now += rng.around(1 << 40) as f64 / (1u64 << 50) as f64 / 3.0;
                now
            }))
        },
    ),
];

struct Workload {
    name: &'static str,
    series: usize,
    samples: usize,
    step_ms: u64,
    jitter_ms: i64,
    /// The labels and the scope of a series.
    named: fn(usize) -> (String, Vec<(&'static str, String)>),
}

const WORKLOADS: [Workload; 3] = [
    Workload {
        name: "fleet, 1 s for an hour",
        series: 800,
        samples: 3600,
        step_ms: 1000,
        jitter_ms: 0,
        named: |at| {
            (
                "fleet".into(),
                vec![
                    ("host", format!("host-{:04}", at / 8)),
                    ("region", format!("region-{}", at / 8 % 5)),
                ],
            )
        },
    },
    Workload {
        name: "fleet, 1 s for an hour, 5 ms jitter",
        series: 800,
        samples: 3600,
        step_ms: 1000,
        jitter_ms: 5,
        named: |at| {
            (
                "fleet".into(),
                vec![
                    ("host", format!("host-{:04}", at / 8)),
                    ("region", format!("region-{}", at / 8 % 5)),
                ],
            )
        },
    },
    Workload {
        name: "40,000 broadcasts' series, 10 s for ten minutes",
        series: 40_000,
        samples: 60,
        step_ms: 10_000,
        jitter_ms: 0,
        named: |at| {
            let broadcast = at / 8;
            let id = (broadcast as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            (
                format!("tenant-{:02}/room/{id:016x}", broadcast % 50),
                vec![("region", format!("region-{}", broadcast % 5))],
            )
        },
    },
];

const MULTI_LABEL_WORKLOAD: Workload = Workload {
    name: "40,000 broadcasts' series, two labels",
    series: 40_000,
    samples: 60,
    step_ms: 10_000,
    jitter_ms: 0,
    named: |at| {
        let broadcast = at / 8;
        let id = (broadcast as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (
            format!("tenant-{:02}/room/{id:016x}", broadcast % 50),
            vec![
                ("region", format!("region-{}", broadcast % 5)),
                ("host", format!("host-{:04}", broadcast % 100)),
            ],
        )
    },
};

fn builder(workload: &Workload, only: Option<usize>) -> (BlockBuilder, u64) {
    let rng = &mut Rng(42);
    let meta = Meta {
        resolution: Resolution::Raw,
        written: Some(WriteSpan { first: 1, last: 1 }),
        codec: Codec::Zstd,
        range: TimeRange::closed(
            START,
            START + (workload.samples as u64 + 1) * workload.step_ms,
        )
        .unwrap(),
        cursor_spans: vec![],
        import_batch_hashes: vec![],
        replaces: vec![],
    };
    let mut builder = BlockBuilder::new(meta, GRANULE_SAMPLES);
    let mut raw = 0;
    for at in 0..workload.series {
        let (metric, kind, make) = SHAPES[only.unwrap_or(at % SHAPES.len())];
        let timestamps: Vec<u64> = (0..workload.samples as u64)
            .map(|n| {
                START + n * workload.step_ms + (5 + rng.around(workload.jitter_ms.max(0))) as u64
            })
            .collect();
        let starts = if kind.is_gauge() {
            vec![]
        } else {
            vec![Some(START); workload.samples]
        };
        let chunk = Chunk::new(
            kind,
            timestamps,
            starts,
            vec![],
            make(rng, workload.samples),
            vec![],
            None,
        )
        .unwrap();
        let (scope, labels) = (workload.named)(if only.is_some() {
            at * SHAPES.len()
        } else {
            at
        });
        let labels = labels
            .into_iter()
            .map(|(key, value)| Label {
                key: key.into(),
                value,
                is_folded: false,
            })
            .collect();
        let metric = metric.split(':').next().unwrap().to_string();
        builder
            .push_series(Series {
                scope: Some(Scope::parse(&scope).unwrap()),
                class: OverflowClass::Exact,
                metric,
                labels,
                chunk,
            })
            .unwrap();
        raw += workload.samples as u64;
    }
    (builder, raw)
}

fn block(workload: &Workload, only: Option<usize>) -> (Block, u64) {
    let (builder, raw) = builder(workload, only);
    let draft = builder.build().unwrap();
    let mut encoder = ZstdEncoder::new();
    let pages = (0..)
        .map_while(|at| draft.page(at))
        .map(|raw| encoder.compress(raw, LEVEL).unwrap())
        .collect();
    (draft.seal_stored(pages).unwrap(), raw)
}

/// Adds up every sample of the pages that `wants` says, and counts them.
fn scan(index: &Index, bytes: &[u8], wants: impl Fn(usize) -> bool) -> (f64, u64) {
    let (mut sum, mut count) = (0.0, 0);
    for at in index.event_page_count()..index.page_count() {
        if !wants(at) {
            continue;
        }
        let raw_len = index.page(at).unwrap().raw_len;
        let raw = decompress(index.stored(at, bytes).unwrap(), raw_len).unwrap();
        for chunk in index.chunks(at, &raw).unwrap() {
            let len = chunk.timestamps().len();
            count += len as u64;
            for n in 0..len {
                sum += match chunk.kind() {
                    SeriesKind::CounterInt => chunk.integer(n).unwrap() as f64,
                    SeriesKind::GaugeInt => chunk.signed(n).unwrap() as f64,
                    _ => chunk.real(n).unwrap().get(),
                };
            }
        }
    }
    (sum, count)
}

/// The fastest of five runs, in seconds.
fn best<T>(mut run: impl FnMut() -> T) -> f64 {
    let once = |_| {
        let start = Instant::now();
        black_box(run());
        start.elapsed().as_secs_f64()
    };
    (0..5).map(once).fold(f64::INFINITY, f64::min)
}

/// Gorilla's bit-packed XOR (Pelkonen et al., 2015, 4.1.2), to compare with our whole bytes.
fn gorilla(values: &[f64]) -> Vec<u8> {
    let (mut out, mut room) = (vec![], 0u32);
    let mut put = |value: u64, bits: u32| {
        for at in (0..bits).rev() {
            if room == 0 {
                out.push(0u8);
                room = 8;
            }
            room -= 1;
            *out.last_mut().unwrap() |= ((value >> at & 1) as u8) << room;
        }
    };
    let mut last = values[0].to_bits();
    put(last, 64);
    let (mut lead, mut trail) = (u32::MAX, 0);
    for value in &values[1..] {
        let change = value.to_bits() ^ last;
        last = value.to_bits();
        if change == 0 {
            put(0, 1);
            continue;
        }
        let (leading, trailing) = (change.leading_zeros().min(31), change.trailing_zeros());
        if lead != u32::MAX && leading >= lead && trailing >= trail {
            put(0b10, 2);
            put(change >> trail, 64 - lead - trail);
        } else {
            (lead, trail) = (leading, trailing);
            put(0b11, 2);
            put(lead.into(), 5);
            put(u64::from(64 - lead - trail) & 63, 6);
            put(change >> trail, 64 - lead - trail);
        }
    }
    out
}

fn main() {
    // A day of minute buckets from a drifting gauge, flushed every minute.
    let mut rng = Rng(42);
    let mut level = 1000i64;
    let times: Vec<_> = (1..=1440).map(|n| START + n * 60_000 - 1).collect();
    let items = times
        .iter()
        .map(|&ts| {
            level += rng.around(3);
            IntRollup {
                min: level - 2,
                max: level + 2,
                sum: level as i128 * 60,
                count: 60,
                last: level,
                last_ts_ms: ts - 999,
                written: ts + 1,
            }
        })
        .collect();
    let chunk = Chunk::new(
        SeriesKind::GaugeIntRollup,
        times,
        vec![],
        vec![],
        Values::IntRollups(items),
        vec![],
        None,
    )
    .unwrap();
    let page = gauge_page(chunk);
    let mut encoder = ZstdEncoder::new();
    println!(
        "1440 minute gauge buckets: {} bytes, {} after zstd level {LEVEL}",
        page.len(),
        encoder.compress(&page, LEVEL).unwrap().len()
    );

    println!("bytes for each sample, with the footer, at zstd level {LEVEL}\n");
    println!("| Series | 1 s for an hour | with 5 ms jitter |");
    println!("| --- | --- | --- |");
    for (at, (name, ..)) in SHAPES.iter().enumerate() {
        let each = [0, 1].map(|n| {
            let (block, samples) = block(
                &Workload {
                    series: 100,
                    ..WORKLOADS[n]
                },
                Some(at),
            );
            block.bytes.len() as f64 / samples as f64
        });
        println!("| {name} | {:.2} | {:.2} |", each[0], each[1]);
    }

    println!("\n| Workload | Samples | Bytes a sample | Footer | Open | Scan | One label of 5 |");
    println!("| --- | --- | --- | --- | --- | --- | --- |");
    for workload in &WORKLOADS {
        let (block, samples) = block(workload, None);
        let total = block.bytes.len();
        let footer = Trailer::read(&block.bytes).unwrap().footer_len as usize;
        let open = best(|| Index::open(&block.bytes, total as u64).unwrap());
        let index = Index::open(&block.bytes, total as u64).unwrap();
        let all = best(|| scan(&index, &block.bytes, |_| true));
        assert_eq!(scan(&index, &block.bytes, |_| true).1, samples);
        let query = || Query {
            scope: None,
            class: None,
            metric: Some("load".into()),
            labels: vec![Label {
                key: "region".into(),
                value: "region-1".into(),
                is_folded: false,
            }],
            range: TimeRange::live(0),
        };
        assert!(index.select(query()).unwrap().count() > 0);
        let select = best(|| index.select(query()).unwrap());
        println!(
            "| {} | {samples} | {:.2} | {:.1}% | {:.1} ms | {:.0} M samples/s | {:.2} µs |",
            workload.name,
            total as f64 / samples as f64,
            100.0 * footer as f64 / total as f64,
            open * 1e3,
            samples as f64 / all / 1e6,
            select * 1e6,
        );
    }

    let (multi_block, _) = block(&MULTI_LABEL_WORKLOAD, None);
    let multi_index = Index::open(&multi_block.bytes, multi_block.bytes.len() as u64).unwrap();
    let multi_query = || Query {
        scope: Some(ScopeSelector::new(ScopeKind::Recursive, "tenant-01").unwrap()),
        class: None,
        metric: Some("load".into()),
        labels: vec![
            Label {
                key: "host".into(),
                value: "host-0001".into(),
                is_folded: false,
            },
            Label {
                key: "region".into(),
                value: "region-1".into(),
                is_folded: false,
            },
        ],
        range: TimeRange::live(0),
    };
    assert!(multi_index.select(multi_query()).unwrap().count() > 0);
    let multi = best(|| multi_index.select(multi_query()).unwrap());
    println!("Multi-label + scope select: {:.2} µs", multi * 1e6);

    let build_workload = &WORKLOADS[0];
    let mut builders: Vec<_> = (0..5).map(|_| builder(build_workload, None).0).collect();
    let build = best(|| builders.pop().unwrap().build().unwrap());
    println!(
        "\nBuild: {:.0} series/s ({:.1} ms for {} series)",
        build_workload.series as f64 / build,
        build * 1e3,
        build_workload.series,
    );

    let zraw: Vec<u8> = (0..1 << 20)
        .map(|at: u32| (at.wrapping_mul(0x9e37_79b9) >> 24) as u8)
        .collect();
    let zstored = encoder.compress(&zraw, LEVEL).unwrap();
    assert_eq!(decompress(&zstored, zraw.len() as u32).unwrap(), zraw);
    let zcompress = best(|| encoder.compress(&zraw, LEVEL));
    let zdecompress = best(|| decompress(&zstored, zraw.len() as u32));
    println!(
        "Zstd: compress {:.0} MB/s, decompress {:.0} MB/s, {} stored bytes",
        zraw.len() as f64 / zcompress / 1e6,
        zraw.len() as f64 / zdecompress / 1e6,
        zstored.len(),
    );

    println!(
        "\n| Floats, 100 series of 3,600 | Gorilla's bits | and zstd | XOR in whole bytes and zstd | as `Values::reals` holds them, and zstd |"
    );
    println!("| --- | --- | --- | --- | --- |");
    for at in [5, 6, 7] {
        let rng = &mut Rng(42);
        let (mut packed, mut ours, mut held) = (vec![], vec![], vec![]);
        for _ in 0..100 {
            let chunk = at_even_times(3600, SHAPES[at].2(rng, 3600));
            let floats: Vec<f64> = (0..3600).map(|n| chunk.real(n).unwrap().get()).collect();
            packed.extend(gorilla(&floats));
            let xor = Values::Reals(floats.iter().map(|it| Finite::new(*it).unwrap()).collect());
            ours.extend(value_bytes(at_even_times(3600, xor)));
            held.extend(value_bytes(chunk));
        }
        let each = |bytes: usize| bytes as f64 / 360_000.0;
        let mut small = |bytes: &[u8]| each(encoder.compress(bytes, LEVEL).unwrap().len());
        println!(
            "| {} | {:.2} | {:.2} | {:.2} | {:.2} |",
            SHAPES[at].0,
            each(packed.len()),
            small(&packed),
            small(&ours),
            small(&held)
        );
    }

    let bytes: Vec<u8> = (0..1 << 24)
        .map(|at: u32| (at.wrapping_mul(0x9e37_79b9) >> 24) as u8)
        .collect();
    let speed = |seconds: f64| bytes.len() as f64 / seconds / 1e6;
    println!(
        "\nCRC32C: {:.0} MB/s, SHA-256: {:.0} MB/s",
        speed(best(|| crc32c(&bytes))),
        speed(best(|| BlockHash::of(&bytes)))
    );
}

fn at_even_times(count: u64, values: Values) -> Chunk {
    let timestamps = (0..count).map(|at| START + 1000 * at).collect();
    Chunk::new(
        SeriesKind::GaugeFloat,
        timestamps,
        vec![],
        vec![],
        values,
        vec![],
        None,
    )
    .unwrap()
}

/// The page of a chunk of floats at even times, whose other columns take a few bytes.
fn gauge_page(chunk: Chunk) -> Vec<u8> {
    let meta = Meta {
        resolution: Resolution::Raw,
        written: Some(WriteSpan { first: 1, last: 1 }),
        codec: Codec::Raw,
        range: TimeRange::closed(START, chunk.timestamps().last().unwrap() + 1).unwrap(),
        cursor_spans: vec![],
        import_batch_hashes: vec![],
        replaces: vec![],
    };
    let mut builder = BlockBuilder::new(meta, 1);
    builder
        .push_series(Series {
            scope: Some(Scope::parse("a").unwrap()),
            class: OverflowClass::Exact,
            metric: "m".into(),
            labels: vec![],
            chunk,
        })
        .unwrap();
    builder.build().unwrap().page(0).unwrap().to_vec()
}

fn value_bytes(chunk: Chunk) -> Vec<u8> {
    let page = gauge_page(chunk);
    // The timestamps come first: one byte for each but a few.
    page[page.len().min(3600)..].to_vec()
}

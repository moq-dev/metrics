use fuzz::Rng;
use metrics_block::*;
use std::collections::{BTreeMap, BTreeSet};

#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;
#[path = "../rattle/metrics_block/ffi/zstd.rs"]
mod zstd;

const START: u64 = 1_700_000_000_000;
const END: u64 = START + 3_600_000;
const CASES: &str = include_str!("../rattle/metrics_block/mir/cases.txt");

const SELECTORS: [ScopeKind; 4] = [
    ScopeKind::Exact,
    ScopeKind::Direct,
    ScopeKind::Recursive,
    ScopeKind::Overflow,
];

fn scope(text: &str) -> Scope {
    Scope::parse(text).unwrap()
}

/// A scope, or the root for the empty text that a footer has for it.
fn scope_or_root(text: &str) -> Option<Scope> {
    (!text.is_empty()).then(|| scope(text))
}

fn selector(kind: ScopeKind, prefix: &str) -> ScopeSelector {
    ScopeSelector::new(kind, prefix).unwrap()
}

/// What a selector wants, written apart from the crate: by segments, where an escaped slash separates nothing.
fn is_wanted(kind: ScopeKind, prefix: &str, own: &str, class: OverflowClass) -> bool {
    let segments = |text: &str| -> Vec<String> {
        let mut all = vec![String::new()];
        let mut is_escaped = false;
        for it in text.chars() {
            if it == '/' && !is_escaped {
                all.push(String::new());
                continue;
            }
            is_escaped = it == '\\' && !is_escaped;
            all.last_mut().unwrap().push(it);
        }
        all
    };
    let (above, below) = (segments(prefix), segments(own));
    if own.is_empty() || !below.starts_with(&above) {
        return false;
    }
    let (deeper, folded) = (below.len() - above.len(), class != OverflowClass::Exact);
    match kind {
        ScopeKind::Exact => deeper == 0 && !folded,
        ScopeKind::Direct => deeper == usize::from(!folded),
        ScopeKind::Recursive => true,
        ScopeKind::Overflow => deeper == 0 && folded,
    }
}

/// The places that a selection has, in order.
fn listed(chosen: &Selection) -> Vec<usize> {
    let mut places = vec![];
    while let Some(at) = chosen.next(places.last().map_or(0, |it| it + 1)) {
        places.push(at);
    }
    places
}

type Buckets = Vec<(i32, u64)>;

/// A histogram's parts, by the bits of its floats.
#[derive(Clone, Debug, PartialEq)]
struct Bins {
    scale: i8,
    max_buckets: u16,
    threshold: u64,
    zeros: u64,
    positive: Buckets,
    negative: Buckets,
    sum: u64,
    bounds: Option<(u64, u64)>,
}

/// A rollup of a gauge: least, greatest, sum, count, last, its time and ordinal. Floats go by their bits.
type Gauges = (u64, u64, u128, u64, u64, u64, u64);

/// The values of a chunk as the test means them, floats by their bits.
#[derive(Clone, Debug, PartialEq)]
enum Data {
    Unsigned(Vec<u64>),
    Signed(Vec<i64>),
    Floats(Vec<u64>),
    Bins(Vec<Bins>),
    Rollups(Vec<Gauges>),
}

#[derive(Clone, Debug, PartialEq)]
struct Samples {
    kind: SeriesKind,
    timestamps: Vec<u64>,
    starts: Vec<Option<u64>>,
    resets: Vec<u64>,
    data: Data,
    ends: Vec<u64>,
    /// A total of one item, its start and its timestamp.
    latest: Option<(Data, Option<u64>, u64)>,
}

/// Names in the order that a block has them.
type Labels = BTreeSet<(String, String, bool)>;
type Key = (String, OverflowClass, String, Labels, SeriesKind, u64);

fn class_rank(class: OverflowClass) -> u8 {
    match class {
        OverflowClass::Exact => 0,
        OverflowClass::OverflowDetail => 1,
        OverflowClass::OverflowCatchAll => 2,
    }
}

const KINDS: [SeriesKind; 11] = [
    SeriesKind::CounterInt,
    SeriesKind::CounterFloat,
    SeriesKind::CumulativeInt,
    SeriesKind::CumulativeFloat,
    SeriesKind::GaugeInt,
    SeriesKind::GaugeFloat,
    SeriesKind::Histogram,
    SeriesKind::CumulativeHistogram,
    SeriesKind::GaugeIntRollup,
    SeriesKind::GaugeFloatRollup,
    SeriesKind::EventCount,
];

fn kind_rank(kind: SeriesKind) -> usize {
    KINDS.iter().position(|it| *it == kind).unwrap()
}

fn finite(bits: u64) -> Finite {
    Finite::new(f64::from_bits(bits)).expect("finite")
}

fn positive(bits: u64) -> NonNegativeFinite {
    NonNegativeFinite::new(f64::from_bits(bits)).expect("finite and not negative")
}

fn histogram(bins: &Bins) -> ExpHistogram {
    let runs = |side: &Buckets| -> Vec<BucketRun> {
        side.iter()
            .map(|&(offset, count)| BucketRun { offset, count })
            .collect()
    };
    let count = bins.zeros
        + bins
            .positive
            .iter()
            .chain(&bins.negative)
            .map(|it| it.1)
            .sum::<u64>();
    let bounds = bins
        .bounds
        .map(|(min, max)| Bounds::new(finite(min), finite(max)).ok().expect("ordered"));
    ExpHistogram::from_runs(
        Scale::new(bins.scale).ok().expect("a scale"),
        BucketLimit::new(bins.max_buckets).ok().expect("a limit"),
        positive(bins.threshold),
        bins.zeros,
        &runs(&bins.positive),
        &runs(&bins.negative),
        count,
        finite(bins.sum),
        bounds,
    )
    .ok()
    .expect("a histogram that agrees with itself")
}

fn bins(histogram: &ExpHistogram) -> Bins {
    let side = |len: usize, run: &dyn Fn(usize) -> Option<BucketRun>| -> Buckets {
        (0..len)
            .map(|at| run(at).map(|it| (it.offset, it.count)).unwrap())
            .collect()
    };
    Bins {
        scale: histogram.scale().get(),
        max_buckets: histogram.max_buckets().get(),
        threshold: histogram.zero_threshold().get().to_bits(),
        zeros: histogram.zero_count(),
        positive: side(histogram.positive_len(), &|at| histogram.positive_run(at)),
        negative: side(histogram.negative_len(), &|at| histogram.negative_run(at)),
        sum: histogram.sum().get().to_bits(),
        bounds: histogram
            .bounds()
            .map(|it| (it.min().get().to_bits(), it.max().get().to_bits())),
    }
}

fn values(data: &Data, kind: SeriesKind) -> Values {
    match data {
        Data::Unsigned(items) => Values::Integers(items.clone()),
        Data::Signed(items) => Values::Signed(items.clone()),
        Data::Floats(items) if kind == SeriesKind::GaugeFloat => {
            Values::reals(items.iter().map(|it| finite(*it)).collect()).unwrap()
        }
        Data::Floats(items) => {
            Values::positives(items.iter().map(|it| positive(*it)).collect()).unwrap()
        }
        Data::Rollups(items) if kind == SeriesKind::GaugeIntRollup => Values::IntRollups(
            items
                .iter()
                .map(
                    |&(min, max, sum, count, last, last_ts_ms, written)| IntRollup {
                        written,
                        min: min as i64,
                        max: max as i64,
                        sum: sum as i128,
                        count,
                        last: last as i64,
                        last_ts_ms,
                    },
                )
                .collect(),
        ),
        Data::Rollups(items) => Values::RealRollups(
            items
                .iter()
                .map(
                    |&(min, max, sum, count, last, last_ts_ms, written)| RealRollup {
                        written,
                        min: finite(min),
                        max: finite(max),
                        sum: finite(sum as u64),
                        count,
                        last: finite(last),
                        last_ts_ms,
                    },
                )
                .collect(),
        ),
        Data::Bins(items) => Values::Histograms(
            items
                .iter()
                .map(|it| StoredHistogram::of(&histogram(it)).unwrap())
                .collect(),
        ),
    }
}

fn chunk(samples: &Samples) -> Result<Chunk, BlockError> {
    let latest = samples
        .latest
        .as_ref()
        .map(|(data, start_ms, ts_ms)| Latest {
            total: match data {
                Data::Unsigned(items) => Total::Integer(items[0]),
                Data::Floats(items) => Total::Float(positive(items[0])),
                Data::Bins(items) => {
                    Total::Histogram(StoredHistogram::of(&histogram(&items[0])).unwrap())
                }
                Data::Signed(_) | Data::Rollups(_) => unreachable!("a gauge has no total"),
            },
            start_ms: *start_ms,
            ts_ms: *ts_ms,
        });
    Chunk::new(
        samples.kind,
        samples.timestamps.clone(),
        samples.starts.clone(),
        samples.resets.clone(),
        values(&samples.data, samples.kind),
        samples.ends.clone(),
        latest,
    )
}

/// What a chunk has, read one item at a time.
fn samples(chunk: &Chunk) -> Samples {
    let kind = chunk.kind();
    let count = chunk.timestamps().len();
    let data = match kind {
        SeriesKind::CounterInt | SeriesKind::CumulativeInt | SeriesKind::EventCount => {
            Data::Unsigned((0..count).map(|at| chunk.integer(at).unwrap()).collect())
        }
        SeriesKind::GaugeIntRollup => Data::Rollups(
            (0..count)
                .map(|at| chunk.int_rollup(at).unwrap())
                .map(|it| {
                    let (min, max, last) = (it.min as u64, it.max as u64, it.last as u64);
                    (
                        min,
                        max,
                        it.sum as u128,
                        it.count,
                        last,
                        it.last_ts_ms,
                        it.written,
                    )
                })
                .collect(),
        ),
        SeriesKind::GaugeFloatRollup => Data::Rollups(
            (0..count)
                .map(|at| chunk.real_rollup(at).unwrap())
                .map(|it| {
                    let [min, max, sum, last] =
                        [it.min, it.max, it.sum, it.last].map(|it| it.get().to_bits());
                    (
                        min,
                        max,
                        sum.into(),
                        it.count,
                        last,
                        it.last_ts_ms,
                        it.written,
                    )
                })
                .collect(),
        ),
        SeriesKind::GaugeInt => {
            Data::Signed((0..count).map(|at| chunk.signed(at).unwrap()).collect())
        }
        SeriesKind::CounterFloat | SeriesKind::CumulativeFloat | SeriesKind::GaugeFloat => {
            Data::Floats(
                (0..count)
                    .map(|at| chunk.real(at).unwrap().get().to_bits())
                    .collect(),
            )
        }
        SeriesKind::Histogram | SeriesKind::CumulativeHistogram => Data::Bins(
            (0..count)
                .map(|at| bins(&chunk.histogram(at).unwrap().unwrap()))
                .collect(),
        ),
    };
    let latest = chunk.latest_ms().map(|(start_ms, ts_ms)| {
        let total = match kind {
            SeriesKind::CumulativeInt => Data::Unsigned(vec![chunk.latest_integer().unwrap()]),
            SeriesKind::CumulativeFloat => {
                Data::Floats(vec![chunk.latest_real().unwrap().get().to_bits()])
            }
            _ => Data::Bins(vec![bins(&chunk.latest_histogram().unwrap().unwrap())]),
        };
        (total, start_ms, ts_ms)
    });
    Samples {
        kind,
        timestamps: chunk.timestamps().to_vec(),
        starts: if kind.is_gauge() {
            vec![]
        } else {
            (0..count).map(|at| chunk.start_ms(at)).collect()
        },
        resets: chunk.resets().to_vec(),
        data,
        ends: chunk.ends().to_vec(),
        latest,
    }
}

fn random_bins(rng: &mut Rng) -> Bins {
    let side = |rng: &mut Rng| -> Buckets {
        let mut at = -40;
        (0..rng.below(6))
            .map(|_| {
                at += 1 + rng.below(9) as i32;
                (at, 1 + rng.below(1 << 20))
            })
            .collect()
    };
    let (positive, negative) = (side(rng), side(rng));
    let zeros = rng.below(4);
    let is_empty = zeros == 0 && positive.is_empty() && negative.is_empty();
    let sum = if is_empty {
        0.0
    } else {
        rng.wide() as f64 / 8.0
    };
    Bins {
        scale: 2,
        max_buckets: 160,
        threshold: 0,
        zeros,
        positive,
        negative,
        sum: sum.to_bits(),
        bounds: None,
    }
}

fn random_float(rng: &mut Rng, is_gauge: bool) -> f64 {
    let size = match rng.below(4) {
        0 => rng.below(100_000) as f64 / 100.0,
        1 => rng.below(1000) as f64,
        2 => f64::from_bits(rng.next() >> 1),
        _ => 0.0,
    };
    let size = if size.is_finite() {
        size
    } else {
        f64::MIN_POSITIVE / 3.0
    };
    if is_gauge && rng.one_in(2) {
        -size
    } else {
        size
    }
}

fn random_rollup(rng: &mut Rng, is_int: bool) -> Gauges {
    let count = 1 + rng.wide() / 2;
    let last_ts_ms = rng.wide();
    if is_int {
        let mut all = [(); 3].map(|()| rng.wide() as i64);
        all.sort();
        let sum = i128::from(all[1]) * i128::from(count);
        let [min, last, max] = all.map(|it| it as u64);
        return (min, max, sum as u128, count, last, last_ts_ms, rng.wide());
    }
    let mut all = [(); 3].map(|()| random_float(rng, true));
    all.sort_by(f64::total_cmp);
    let [min, last, max] = all.map(f64::to_bits);
    let sum = random_float(rng, true).to_bits().into();
    (min, max, sum, count, last, last_ts_ms, rng.wide())
}

fn random_data(rng: &mut Rng, kind: SeriesKind, count: usize) -> Data {
    let is_decimal = rng.one_in(2);
    match kind {
        SeriesKind::GaugeIntRollup | SeriesKind::GaugeFloatRollup => Data::Rollups(
            (0..count)
                .map(|_| random_rollup(rng, kind == SeriesKind::GaugeIntRollup))
                .collect(),
        ),
        SeriesKind::CounterInt | SeriesKind::CumulativeInt | SeriesKind::EventCount => {
            Data::Unsigned((0..count).map(|_| rng.wide()).collect())
        }
        SeriesKind::GaugeInt => Data::Signed(
            (0..count)
                .map(|_| {
                    if rng.one_in(2) {
                        !rng.wide() as i64
                    } else {
                        rng.wide() as i64
                    }
                })
                .collect(),
        ),
        SeriesKind::Histogram | SeriesKind::CumulativeHistogram => {
            Data::Bins((0..count).map(|_| random_bins(rng)).collect())
        }
        _ if is_decimal => Data::Floats(
            (0..count)
                .map(|_| (rng.below(1 << 30) as f64 / 1000.0).to_bits())
                .collect(),
        ),
        _ => {
            let is_gauge = kind == SeriesKind::GaugeFloat;
            Data::Floats(
                (0..count)
                    .map(|_| random_float(rng, is_gauge).to_bits())
                    .collect(),
            )
        }
    }
}

/// Samples from `from` on.
fn random_samples(rng: &mut Rng, kind: SeriesKind, from: u64) -> Samples {
    let count = 1 + rng.below(20) as usize;
    let mut now = from;
    let timestamps: Vec<u64> = (0..count)
        .map(|_| {
            let this = now;
            now += if rng.one_in(8) {
                1 + rng.below(5000)
            } else {
                1000
            };
            this
        })
        .collect();
    let mut start = None;
    let starts = timestamps
        .iter()
        .map(|ts| {
            if rng.one_in(4) {
                start = if rng.one_in(2) {
                    None
                } else {
                    Some(ts - rng.below(100_000))
                };
            }
            start
        })
        .collect();
    let latest =
        (kind.is_cumulative() && rng.one_in(2)).then(|| (random_data(rng, kind, 1), start, now));
    let resets = if kind.is_cumulative() && rng.one_in(2) {
        (0..count).map(|_| rng.wide()).collect()
    } else {
        vec![]
    };
    Samples {
        kind,
        data: random_data(rng, kind, count),
        resets,
        starts: if kind.is_gauge() { vec![] } else { starts },
        ends: if rng.one_in(5) {
            vec![now, now + 7]
        } else {
            vec![]
        },
        timestamps,
        latest,
    }
}

/// By sequence number. They have the ends of the range, and one that no `f64` holds.
const EMITTERS: [u64; 4] = [u64::MAX, 0, 1 << 63, (1 << 53) + 1];
const SCOPES: [&str; 8] = ["a", "a-b", "a/b", "a/b/c", "a/bc", "a/b\\/c", "a\\/b", "b"];
const PREFIXES: [&str; 7] = ["a", "a/b", "a/b\\/c", "a\\/b", "b", "none", "a/b/c/d"];
const METRICS: [&str; 3] = ["load", "requests", "é"];
const REGIONS: [&str; 4] = ["eu", "us", "__other__", ""];

struct Wanted {
    series: BTreeMap<(String, u8, String, Labels, usize, u64), Samples>,
    events: Vec<(String, u64, u64, String)>,
    qualities: BTreeMap<String, u8>,
    codec: Codec,
}

fn random(seed: u64) -> Wanted {
    let rng = &mut Rng::new(seed);
    let mut series = BTreeMap::new();
    for _ in 0..rng.below(60) {
        let kind = *rng.pick(&KINDS);
        let mut labels = Labels::new();
        if rng.one_in(2) {
            labels.insert((
                "region".into(),
                rng.pick(&REGIONS).to_string(),
                rng.one_in(2),
            ));
        }
        if rng.one_in(3) {
            labels.insert(("host".into(), format!("h{}", rng.below(4)), false));
        }
        let class = rng.below(3) as u8;
        // The root has only what overflowed.
        let scope = match class != 0 && rng.one_in(4) {
            true => String::new(),
            false => rng.pick(&SCOPES).to_string(),
        };
        let metric = rng.pick(&METRICS).to_string();
        // Each part of a series starts where its last could not reach.
        let from = START + 200_000 * rng.below(10);
        series.insert(
            (scope, class, metric, labels, kind_rank(kind), from),
            random_samples(rng, kind, from),
        );
    }
    let events = (0..rng.below(20))
        .map(|seq| {
            (
                rng.pick(&SCOPES).to_string(),
                START + rng.below(1000),
                seq,
                format!("v{}", rng.below(5)),
            )
        })
        .collect();
    let qualities = (0..rng.below(4))
        .map(|_| {
            let scope = match rng.one_in(4) {
                true => "",
                false => *rng.pick(&SCOPES),
            };
            (scope.to_string(), 1 + rng.below(31) as u8)
        })
        .collect();
    Wanted {
        series,
        events,
        qualities,
        codec: if seed % 2 == 0 {
            Codec::Raw
        } else {
            Codec::Zstd
        },
    }
}

fn label(key: &str, value: &str, is_folded: bool) -> Label {
    Label {
        key: key.into(),
        value: value.into(),
        is_folded,
    }
}

fn meta(codec: Codec) -> Meta {
    Meta {
        resolution: Resolution::Raw,
        written: Some(WriteSpan { first: 1, last: 1 }),
        codec,
        range: TimeRange::closed(START, END).unwrap(),
        cursor_spans: vec![],
        import_batch_hashes: vec![],
        replaces: vec![],
    }
}

fn seal(draft: Draft, codec: Codec) -> Block {
    if codec == Codec::Raw {
        return draft.seal().unwrap();
    }
    let pages = (0..)
        .map_while(|at| draft.page(at))
        .map(|raw| zstd::compress(raw, 3).unwrap())
        .collect();
    draft.seal_stored(pages).unwrap()
}

fn build(wanted: &Wanted, seed: u64) -> Block {
    seal(builder(wanted, seed).build().unwrap(), wanted.codec)
}

fn builder(wanted: &Wanted, seed: u64) -> BlockBuilder {
    let rng = &mut Rng::new(!seed);
    let mut builder = BlockBuilder::new(meta(wanted.codec), 1 + rng.below(100) as u32);
    let mut series: Vec<_> = wanted.series.iter().collect();
    rng.shuffle(&mut series);
    for ((scope, class, metric, names, _, _), samples) in series {
        let mut labels: Vec<Label> = names
            .iter()
            .map(|(k, v, folded)| label(k, v, *folded))
            .collect();
        rng.shuffle(&mut labels);
        builder
            .push_series(Series {
                scope: scope_or_root(scope),
                class: [
                    OverflowClass::Exact,
                    OverflowClass::OverflowDetail,
                    OverflowClass::OverflowCatchAll,
                ][*class as usize],
                metric: metric.clone(),
                labels,
                chunk: chunk(samples).unwrap(),
            })
            .unwrap();
    }
    let mut events: Vec<_> = wanted.events.iter().collect();
    rng.shuffle(&mut events);
    for (scope, ts_ms, seq, value) in events {
        builder
            .push_event(Event {
                scope: self::scope(scope),
                kind: "session.end".into(),
                ts_ms: *ts_ms,
                emitter: EMITTERS[*seq as usize % 4],
                run: 5 << 90 | u128::from(seq % 3),
                seq: *seq,
                labels: vec![label("region", "us", false)],
                fields: vec![("why".into(), value.clone()), ("track".into(), "".into())],
            })
            .unwrap();
    }
    let nothing = DataQuality::from_bits(0).unwrap();
    builder
        .push_quality(scope_or_root("a/exact"), nothing)
        .unwrap();
    for (scope, bits) in &wanted.qualities {
        builder
            .push_quality(scope_or_root(scope), DataQuality::from_bits(*bits).unwrap())
            .unwrap();
        builder
            .push_quality(
                scope_or_root(scope),
                DataQuality::from_bits(*bits & 1).unwrap(),
            )
            .unwrap();
    }
    builder
}

/// The raw bytes of a page, as a reader would get them.
fn raw_page(index: &Index, at: usize, block: &[u8]) -> Vec<u8> {
    let stored = index.stored(at, block).unwrap();
    match index.codec() {
        Codec::Raw => stored.to_vec(),
        Codec::Zstd => zstd::decompress(stored, index.page(at).unwrap().raw_len).unwrap(),
    }
}

fn names(index: &Index, chunk: usize) -> Labels {
    let count = index.chunk_info(chunk).unwrap().labels;
    (0..count)
        .map(|at| index.chunk_label(chunk, at).unwrap())
        .map(|it| {
            (
                index.text(it.key).unwrap().into(),
                index.text(it.value).unwrap().into(),
                it.is_folded,
            )
        })
        .collect()
}

fn key(index: &Index, chunk: usize) -> Key {
    let info = index.chunk_info(chunk).unwrap();
    let text = |id| index.text(id).unwrap().to_string();
    (
        text(info.scope),
        info.class,
        text(info.metric),
        names(index, chunk),
        info.kind,
        info.first_ms,
    )
}

/// Every chunk of a block, in order.
fn all_chunks(index: &Index, block: &[u8]) -> Vec<Chunk> {
    (index.event_page_count()..index.page_count())
        .flat_map(|at| index.chunks(at, &raw_page(index, at, block)).unwrap())
        .collect()
}

/// The scope and the time of every event in a page.
fn event_places(index: &Index, at: usize, block: &[u8]) -> Vec<(String, u64)> {
    let events = index.events(at, &raw_page(index, at, block)).unwrap();
    (0..events.len())
        .map(|at| events.key(at).unwrap())
        .map(|key| (index.text(key.scope).unwrap().to_string(), key.ts_ms))
        .collect()
}

#[test]
fn blocks_give_back_what_went_in() {
    for seed in 0..400 {
        let wanted = random(seed);
        let block = build(&wanted, seed);
        assert_eq!(verify(&block.bytes), Ok(block.hash), "seed {seed}");

        // A reader first asks for the trailer, then for the footer.
        let total = block.bytes.len();
        let trailer = Trailer::read(&block.bytes[total - TRAILER..]).unwrap();
        assert_eq!(trailer.hash, block.hash);
        let need = trailer.footer_len as usize + TRAILER;
        assert_eq!(
            Index::open(&block.bytes[total - need + 1..], total as u64).err(),
            Some(BlockError::Truncated)
        );
        let index = Index::open(&block.bytes[total - need..], total as u64).unwrap();

        // Equal keys come in the order of the test's own map, whose strings compare as bytes too.
        let chunks = all_chunks(&index, &block.bytes);
        assert_eq!(chunks.len(), wanted.series.len(), "seed {seed}");
        assert_eq!(index.chunk_count(), chunks.len());
        let mut found = BTreeMap::new();
        let mut last = None;
        for (at, chunk) in chunks.iter().enumerate() {
            let (scope, class, metric, labels, kind, first_ms) = key(&index, at);
            let main = (scope.clone(), class_rank(class), metric.clone());
            assert!(
                last.as_ref() <= Some(&main),
                "seed {seed}: {main:?} is out of order"
            );
            last = Some(main);
            let info = index.chunk_info(at).unwrap();
            assert_eq!(chunk.span(), Some((info.first_ms, info.last_ms)));
            assert_eq!(info.samples as usize, chunk.timestamps().len());
            found.insert(
                (
                    scope,
                    class_rank(class),
                    metric,
                    labels,
                    kind_rank(kind),
                    first_ms,
                ),
                samples(chunk),
            );
        }
        assert_eq!(found, wanted.series, "seed {seed}");

        let mut happened = vec![];
        for page in 0..index.event_page_count() {
            let events = index
                .events(page, &raw_page(&index, page, &block.bytes))
                .unwrap();
            assert_eq!(events.len(), index.page(page).unwrap().items as usize);
            happened.extend((0..events.len()).map(|at| {
                let key = events.key(at).unwrap();
                assert_eq!(index.text(key.kind), Some("session.end"));
                assert_eq!(key.emitter, EMITTERS[key.seq as usize % 4]);
                assert_eq!(key.run, 5 << 90 | u128::from(key.seq % 3));
                assert_eq!(events.labels(at).unwrap().len(), 1);
                let (track, empty) = events.field(at, 0).unwrap();
                assert_eq!((index.text(track), empty), (Some("track"), ""));
                let (why, value) = events.field(at, 1).unwrap();
                assert_eq!(index.text(why), Some("why"));
                assert_eq!(events.field(at, 2), None);
                (
                    index.text(key.scope).unwrap().to_string(),
                    key.ts_ms,
                    key.seq,
                    value.to_string(),
                )
            }));
        }
        assert!(happened.is_sorted_by_key(|it| it.0.clone()));
        happened.sort();
        let mut expected = wanted.events.clone();
        expected.sort();
        assert_eq!(happened, expected, "seed {seed}");

        let marks: BTreeMap<_, _> = (0..)
            .map_while(|at| index.quality(at))
            .map(|(scope, quality)| (index.text(scope).unwrap().to_string(), quality.bits()))
            .collect();
        assert_eq!(marks, wanted.qualities, "seed {seed}");
    }
}

const TRAILER: usize = 40;

/// `select` against a test of every chunk's own key.
#[test]
fn postings_select_what_a_scan_does() {
    let mut hits = 0;
    for seed in 0..200 {
        let block = build(&random(seed), seed);
        let index = Index::open(&block.bytes, block.bytes.len() as u64).unwrap();
        let rng = &mut Rng::new(seed + 1000);
        for _ in 0..50 {
            let scope = rng
                .one_in(2)
                .then(|| (*rng.pick(&SELECTORS), *rng.pick(&PREFIXES)));
            let class = rng
                .one_in(3)
                .then(|| *rng.pick(&[OverflowClass::Exact, OverflowClass::OverflowDetail]));
            let metric = rng
                .one_in(3)
                .then(|| rng.pick(&["load", "none", "é"]).to_string());
            let mut labels = vec![];
            if rng.one_in(2) {
                labels.push((
                    "region".to_string(),
                    rng.pick(&["us", "__other__", "none"]).to_string(),
                    rng.one_in(2),
                ));
            }
            if rng.one_in(3) {
                labels.push(("host".to_string(), "h1".to_string(), false));
            }
            let start_ms = START + rng.below(2_000_000);
            let end_ms = start_ms + 1 + rng.below(2_000_000);
            let query = Query {
                scope: scope.map(|(kind, prefix)| selector(kind, prefix)),
                class,
                metric: metric.clone(),
                labels: labels
                    .iter()
                    .map(|(k, v, folded)| label(k, v, *folded))
                    .collect(),
                range: TimeRange::closed(start_ms, end_ms).unwrap(),
            };
            let expected: Vec<usize> = (0..index.chunk_count())
                .filter(|&at| {
                    let (own, own_class, own_metric, own_labels, _, first_ms) = key(&index, at);
                    let last_ms = index.chunk_info(at).unwrap().last_ms;
                    scope.is_none_or(|(kind, prefix)| is_wanted(kind, prefix, &own, own_class))
                        && class.is_none_or(|it| it == own_class)
                        && metric.as_ref().is_none_or(|it| *it == own_metric)
                        && labels.iter().all(|it| own_labels.contains(it))
                        && first_ms < end_ms
                        && last_ms >= start_ms
                })
                .collect();
            let chosen = index.select(query).unwrap();
            assert_eq!(listed(&chosen), expected, "seed {seed}");
            assert_eq!(chosen.count(), expected.len() as u64);
            assert!(expected.iter().all(|at| chosen.has(*at)));
            assert!(!chosen.has(usize::MAX) && chosen.next(usize::MAX).is_none());
            for at in expected {
                let (page, inside) = index.place(at).unwrap();
                let before: u32 = (index.event_page_count()..page)
                    .map(|it| index.page(it).unwrap().items)
                    .sum();
                assert_eq!(before as usize + inside, at);
                hits += 1;
            }
        }
        assert_eq!(index.place(index.chunk_count()), None);
    }
    assert!(
        hits > 1000,
        "the queries have to find something, not {hits}"
    );
}

/// `select_events` against the events that each page has.
#[test]
fn event_pages_are_picked_by_scope_and_time() {
    let (mut picked, mut skipped) = (0, 0);
    for seed in 0..200 {
        let block = build(&random(seed), seed);
        let index = Index::open(&block.bytes, block.bytes.len() as u64).unwrap();
        let pages: Vec<_> = (0..index.event_page_count())
            .map(|at| event_places(&index, at, &block.bytes))
            .collect();
        let rng = &mut Rng::new(seed + 2000);
        for _ in 0..50 {
            let scope = rng
                .one_in(2)
                .then(|| (*rng.pick(&SELECTORS), *rng.pick(&PREFIXES)));
            let start_ms = START + rng.below(1000);
            let end_ms = start_ms + 1 + rng.below(500);
            let chosen = index
                .select_events(
                    scope.map(|(kind, prefix)| selector(kind, prefix)),
                    TimeRange::closed(start_ms, end_ms).unwrap(),
                )
                .unwrap();
            for (at, page) in pages.iter().enumerate() {
                let is_wanted = page.iter().any(|(own, ts_ms)| {
                    (start_ms..end_ms).contains(ts_ms)
                        && scope.is_none_or(|(kind, prefix)| {
                            is_wanted(kind, prefix, own, OverflowClass::Exact)
                        })
                });
                assert!(chosen.has(at) || !is_wanted, "seed {seed}, page {at}");
                picked += usize::from(chosen.has(at));
                skipped += usize::from(!chosen.has(at));
            }
            assert!(!chosen.has(pages.len()));
        }
    }
    assert!(
        picked > 1000 && skipped > 1000,
        "picked {picked} and skipped {skipped}"
    );
}

/// What would pass the limit of a page goes to the next one, however many items a page may have.
#[test]
fn pages_end_before_they_get_too_big() {
    let mut builder = BlockBuilder::new(meta(Codec::Raw), u32::MAX);
    for seq in 0..70 {
        builder
            .push_event(Event {
                scope: scope("a"),
                kind: "log".into(),
                ts_ms: START,
                emitter: 1,
                run: 1,
                seq,
                labels: vec![],
                fields: vec![("text".into(), "x".repeat(1 << 20))],
            })
            .unwrap();
    }
    let count = 1 << 20;
    for at in 0..3 {
        builder
            .push_series(Series {
                scope: scope_or_root("a"),
                class: OverflowClass::Exact,
                metric: format!("m{at}"),
                labels: vec![],
                chunk: Chunk::new(
                    SeriesKind::GaugeInt,
                    (START..START + count).collect(),
                    vec![],
                    vec![],
                    Values::Signed((0..count as i64).collect()),
                    vec![],
                    None,
                )
                .unwrap(),
            })
            .unwrap();
    }
    let draft = builder.build().unwrap();
    let sizes: Vec<_> = (0..)
        .map_while(|at| draft.page(at))
        .map(<[u8]>::len)
        .collect();
    assert_eq!(sizes.len(), 5, "two pages of events and one for each chunk");
    assert!(sizes[0] > 60 << 20 && sizes[0] <= 64 << 20 && sizes[1] > 6 << 20);
}

// Chunks are the densest: 280 bytes for at least eight (kind, five list lengths, value tag and latest flag).
// MB04 stores at least three varints and a 32-byte hash per page. Even counting
// the offset and granule directories, it costs 64 native bytes per 35 wire bytes.
// Doubling a vector can keep three times its old capacity live, with four slots to start.
const PAGE_SLOT: usize = size_of::<Page>() + size_of::<u64>() + size_of::<usize>();
const _: () = assert!(PAGE_SLOT <= size_of::<Chunk>() && PAGE_SLOT * 8 <= size_of::<Chunk>() * 35);
const BLOCK_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 3 * size_of::<Chunk>() / 8,
    fixed: 4 * size_of::<Chunk>(),
};

fn open_block(block: &[u8]) -> Result<Index, BlockError> {
    BLOCK_HEAP.check(block.len(), || Index::open(block, block.len() as u64))
}

fn read_events(index: &Index, at: usize, bytes: &[u8]) -> Result<Events, BlockError> {
    BLOCK_HEAP.check(bytes.len(), || index.events(at, bytes))
}

fn read_chunks(index: &Index, at: usize, bytes: &[u8]) -> Result<Vec<Chunk>, BlockError> {
    BLOCK_HEAP.check(bytes.len(), || index.chunks(at, bytes))
}

#[test]
fn impossible_chunk_counts_do_not_reserve_slots() {
    // 4,096 missing chunks, then two with a byte each instead of at least eight.
    // Both fail at the first bad field without allocating the declared list.
    let read = |bytes: &[u8]| alloc::bounded(bytes.len(), 0, || page_case(bytes));
    assert_eq!(read(&[0x80, 0x20]), 2); // Truncated
    assert_eq!(read(&[2, 0xff, 0xff]), 3); // Unsupported kind
}

#[test]
fn the_densest_pages_fit_the_heap_limit() {
    // A counter that only ended.
    let ended = [0, 0, 0, 0, 0, 0, 1, 0, 0];
    // A gauge and a counter with one sample, at 0 and of 0.
    let gauge = [4, 1, 0, 0, 0, 3, 1, 0, 0, 0];
    let counter = [0, 1, 0, 1, 0, 0, 0, 1, 0, 0, 0];
    for chunk in [&ended[..], &gauge, &counter] {
        // Include both sides of the old reservation cutoff.
        for count in [1, 2, 3, 5, 9, 4096, 4097] {
            let page = [fuzz::varint(count as u64), chunk.repeat(count)].concat();
            // All chunks are read before they are held against the footer, which has none here.
            let answer = BLOCK_HEAP.check(page.len(), || page_case(&page));
            assert_eq!(answer, 1, "{count} of {chunk:?}"); // Invalid
        }
    }
    let samples = Samples {
        kind: SeriesKind::GaugeInt,
        timestamps: vec![START],
        starts: vec![],
        resets: vec![],
        data: Data::Signed(vec![0]),
        ends: vec![],
        latest: None,
    };
    // The index also keeps the position of each header that overflowed.
    for (class, items) in [
        (OverflowClass::Exact, u32::MAX),
        (OverflowClass::OverflowDetail, u32::MAX),
        (OverflowClass::Exact, 1),
    ] {
        let mut builder = BlockBuilder::new(meta(Codec::Raw), items);
        for at in 0..4097 {
            builder
                .push_series(Series {
                    scope: scope_or_root("a"),
                    class,
                    metric: format!("m{at}"),
                    labels: vec![],
                    chunk: chunk(&samples).unwrap(),
                })
                .unwrap();
        }
        let block = seal(builder.build().unwrap(), Codec::Raw).bytes;
        let index = open_block(&block).unwrap();
        if items == 1 {
            assert_eq!(index.page_count(), 4097);
            let footer = Trailer::read(&block).unwrap().footer_len as usize + TRAILER;
            let tail = &block[block.len() - footer..];
            BLOCK_HEAP
                .check(footer, || Index::open(tail, block.len() as u64))
                .unwrap();
            continue;
        }
        assert_eq!(index.page_count(), 1);
        let chunks = read_chunks(&index, 0, index.stored(0, &block).unwrap()).unwrap();
        assert_eq!(chunks.len(), 4097);
    }
}

/// Reads all that a hostile block lets us.
fn explore(block: &[u8]) -> bool {
    let Ok(index) = open_block(block) else {
        return false;
    };
    let raw = |at| {
        let stored = index.stored(at, block).ok()?;
        match index.codec() {
            Codec::Raw => Some(stored.to_vec()),
            Codec::Zstd => zstd::decompress(stored, index.page(at)?.raw_len),
        }
    };
    for page in 0..index.event_page_count() {
        let Some(Ok(events)) = raw(page).map(|bytes| read_events(&index, page, &bytes)) else {
            return false;
        };
        for at in 0..events.len() {
            assert!(
                events.key(at).is_some()
                    && events.labels(at).is_some()
                    && events.fields_fit(&index, at)
            );
        }
    }
    for at in index.event_page_count()..index.page_count() {
        let Some(Ok(chunks)) = raw(at).map(|page| read_chunks(&index, at, &page)) else {
            return false;
        };
        for chunk in &chunks {
            chunk.histogram(0).ok();
            chunk.latest_histogram().ok();
        }
    }
    true
}

trait FieldsFit {
    fn fields_fit(&self, index: &Index, event: usize) -> bool;
}

impl FieldsFit for Events {
    fn fields_fit(&self, index: &Index, event: usize) -> bool {
        (0..)
            .map_while(|at| self.field(event, at))
            .all(|(key, _)| index.text(key).is_some())
    }
}

/// Repairs the root hash of a block whose footer changed, so that its decoder has to deal with it.
fn resealed(block: &[u8], footer: &[u8]) -> Vec<u8> {
    let trailer = Trailer::read(block).unwrap();
    let mut bytes = block[..block.len() - TRAILER - trailer.footer_len as usize].to_vec();
    bytes.extend_from_slice(footer);
    bytes.extend_from_slice(&(footer.len() as u32).to_le_bytes());
    let hash = BlockHash::of(
        &[
            b"MB04".as_slice(),
            footer,
            &(footer.len() as u32).to_le_bytes(),
        ]
        .concat(),
    )
    .unwrap();
    bytes.extend_from_slice(&hash.high.to_be_bytes());
    bytes.extend_from_slice(&hash.low.to_be_bytes());
    bytes.extend_from_slice(b"MB04");
    bytes
}

#[test]
fn every_truncation_and_flipped_bit_is_refused() {
    let block = golden_block().unwrap().bytes;
    assert!(explore(&block));
    // Whole verification opens the same bounded footer, then holds the directory
    // and only the two final SHA-256 blocks while hashing each page in turn.
    let check = |bytes: &[u8]| {
        let (index, opening) = alloc::peak(|| open_block(bytes));
        let pages = index.map_or(0, |index| index.decoded_heap_bytes() as usize + 128);
        alloc::bounded(bytes.len(), pages.max(opening as usize), || verify(bytes))
    };
    assert!(check(&block).is_ok());
    for len in 0..block.len() {
        assert!(open_block(&block[..len]).is_err(), "{len} bytes");
        assert!(check(&block[..len]).is_err(), "{len} bytes");
    }
    for bit in 0..8 * block.len() {
        let mut bytes = block.clone();
        bytes[bit / 8] ^= 1 << (bit % 8);
        assert!(check(&bytes).is_err(), "bit {bit}");
        assert!(
            !explore(&bytes) || bit / 8 < 4,
            "bit {bit} of {}",
            8 * block.len()
        );
    }
}

#[test]
fn hostile_footers_and_pages_never_break_the_reader() {
    let block = golden_block().unwrap().bytes;
    let footer_len = Trailer::read(&block).unwrap().footer_len as usize;
    let footer = &block[block.len() - TRAILER - footer_len..block.len() - TRAILER];
    assert!(explore(&resealed(&block, footer)));
    let index = Index::open(&block, block.len() as u64).unwrap();
    assert_eq!(survives(&index, &block), Some(true));
    let (mut opened, mut rebuilt) = (0, 0);
    let iterations = fuzz::iterations(30_000);
    fuzz::cases("block footers", 30_000, |rng| {
        let hostile = resealed(&block, &fuzz::mutate(rng, footer));
        if let Ok(index) = open_block(&hostile) {
            opened += 1;
            rebuilt += u64::from(survives(&index, &hostile) == Some(true));
        }
        explore(&hostile);
    });
    let is_whole = std::env::var("METRICS_FUZZ_SEED").is_err();
    assert!(
        !is_whole || (opened > iterations / 300 && rebuilt > 0),
        "too few footers got past the reader: {opened}, of which {rebuilt} had all their pages"
    );

    // No checksum guards these decoders.
    let mut read = 0;
    fuzz::cases("block pages", 30_000, |rng| {
        let at = rng.below(index.page_count() as u64) as usize;
        let bytes = mutated_page(rng, &index, at, &block);
        if at < index.event_page_count() {
            let Ok(events) = read_events(&index, at, &bytes) else {
                return;
            };
            read += 1;
            assert!((0..events.len()).all(|it| events.key(it).is_some()));
        } else if let Ok(chunks) = read_chunks(&index, at, &bytes) {
            read += 1;
            for chunk in chunks {
                let Some(samples) = readable(&chunk) else {
                    continue;
                };
                let again = self::chunk(&samples).expect("what a reader took");
                assert_eq!(self::samples(&again), samples);
            }
        }
    });
    assert!(
        !is_whole || read > iterations / 300,
        "too few pages got past the reader: {read}"
    );
}

/// Half of the time only one byte changes, since most larger faults end at the first length.
fn mutated_page(rng: &mut Rng, index: &Index, at: usize, block: &[u8]) -> Vec<u8> {
    let mut bytes = index.stored(at, block).unwrap().to_vec();
    if rng.one_in(2) {
        return fuzz::mutate(rng, &bytes);
    }
    let place = rng.below(bytes.len() as u64) as usize;
    bytes[place] ^= 1 << rng.below(8);
    bytes
}

/// The samples of a chunk, unless one is a histogram that only looked like one until it was read.
fn readable(chunk: &Chunk) -> Option<Samples> {
    if matches!(
        chunk.kind(),
        SeriesKind::Histogram | SeriesKind::CumulativeHistogram
    ) {
        for at in 0..chunk.timestamps().len() {
            chunk.histogram(at).ok()?;
        }
        chunk.latest_histogram().ok()?;
    }
    Some(samples(chunk))
}

/// What a footer says of its block, without the types that only the crate can compare.
#[derive(Debug, PartialEq)]
struct Stated {
    written: Option<WriteSpan>,
    resolution: Resolution,
    codec: Codec,
    range: (u64, u64),
    cursor_spans: Vec<CursorSpan>,
    import_batch_hashes: Vec<BlockHash>,
    replaces: Vec<BlockHash>,
}

/// An event with its scope as text.
#[derive(Debug, PartialEq)]
struct Told {
    scope: String,
    kind: String,
    ts_ms: u64,
    emitter: u64,
    run: u128,
    seq: u64,
    labels: Vec<Label>,
    fields: Vec<(String, String)>,
}

/// Everything that a reader finds in a block. It fails as a whole if a page doesn't read.
#[derive(Debug, PartialEq)]
struct Contents {
    meta: Stated,
    series: Vec<(Key, Samples)>,
    events: Vec<Told>,
    qualities: Vec<(String, u8)>,
}

fn contents(index: &Index, block: &[u8]) -> Option<Contents> {
    let text = |id| index.text(id).map(str::to_string);
    let named = |labels: &[LabelId]| -> Option<Vec<Label>> {
        labels
            .iter()
            .map(|it| {
                Some(label(
                    index.text(it.key)?,
                    index.text(it.value)?,
                    it.is_folded,
                ))
            })
            .collect()
    };
    let (mut series, mut events) = (vec![], vec![]);
    for page in 0..index.page_count() {
        let bytes = index.stored(page, block).ok()?;
        if page < index.event_page_count() {
            let read = read_events(index, page, bytes).ok()?;
            for at in 0..read.len() {
                let key = read.key(at)?;
                events.push(Told {
                    scope: text(key.scope)?,
                    kind: text(key.kind)?,
                    ts_ms: key.ts_ms,
                    emitter: key.emitter,
                    run: key.run,
                    seq: key.seq,
                    labels: named(read.labels(at)?)?,
                    fields: (0..)
                        .map_while(|it| read.field(at, it))
                        .map(|(key, value)| Some((text(key)?, value.to_string())))
                        .collect::<Option<_>>()?,
                });
            }
            continue;
        }
        for chunk in read_chunks(index, page, bytes).ok()? {
            series.push((key(index, series.len()), readable(&chunk)?));
        }
    }
    Some(Contents {
        meta: Stated {
            resolution: index.resolution(),
            written: index.written(),
            codec: index.codec(),
            range: index.time_range(),
            cursor_spans: (0..).map_while(|at| index.cursor_span(at)).collect(),
            import_batch_hashes: (0..).map_while(|at| index.import_batch_hash(at)).collect(),
            replaces: (0..).map_while(|at| index.replaced(at)).collect(),
        },
        series,
        events,
        qualities: (0..)
            .map_while(|at| index.quality(at))
            .map(|(scope, quality)| Some((text(scope)?, quality.bits())))
            .collect::<Option<_>>()?,
    })
}

/// Whether a block built from all that this one says reads the same. `None` if it doesn't read, or isn't of raw pages.
fn survives(index: &Index, block: &[u8]) -> Option<bool> {
    let first = contents(index, block).filter(|it| it.meta.codec == Codec::Raw)?;
    let own = &first.meta;
    let (start_ms, end_ms) = own.range;
    let meta = Meta {
        resolution: own.resolution,
        written: own.written,
        codec: own.codec,
        range: TimeRange::closed(start_ms, end_ms).expect("a block has a closed range"),
        cursor_spans: own.cursor_spans.clone(),
        import_batch_hashes: own.import_batch_hashes.clone(),
        replaces: own.replaces.clone(),
    };
    let mut builder = BlockBuilder::new(meta, 6);
    for ((scope, class, metric, labels, _, _), samples) in &first.series {
        builder
            .push_series(Series {
                scope: scope_or_root(scope),
                class: *class,
                metric: metric.clone(),
                labels: labels
                    .iter()
                    .map(|(k, v, folded)| label(k, v, *folded))
                    .collect(),
                chunk: chunk(samples).expect("what a reader took"),
            })
            .unwrap();
    }
    for event in &first.events {
        builder
            .push_event(Event {
                scope: scope(&event.scope),
                kind: event.kind.clone(),
                ts_ms: event.ts_ms,
                emitter: event.emitter,
                run: event.run,
                seq: event.seq,
                labels: event.labels.clone(),
                fields: event.fields.clone(),
            })
            .unwrap();
    }
    for (scope, bits) in &first.qualities {
        let quality = DataQuality::from_bits(*bits).unwrap();
        builder.push_quality(scope_or_root(scope), quality).unwrap();
    }
    let again = builder.build().expect("what a reader took").seal().unwrap();
    assert_eq!(verify(&again.bytes), Ok(again.hash));
    let index = Index::open(&again.bytes, again.bytes.len() as u64).unwrap();
    assert_eq!(contents(&index, &again.bytes).as_ref(), Some(&first));
    Some(true)
}

#[test]
fn refused_allocations_change_and_leak_nothing() {
    let is_refusal = |error: &BlockError| *error == BlockError::Allocation;
    let block = golden_block().unwrap().bytes;
    let total = block.len() as u64;
    let index = Index::open(&block, total).unwrap();
    alloc::sweep(
        "Index::open",
        || (),
        || (),
        |_, _| Index::open(&block, total),
        is_refusal,
        |_, index| index.map(|it| format!("{:?}", contents(&it, &block))),
    );
    for page in 0..index.page_count() {
        let bytes = index.stored(page, &block).unwrap();
        if page < index.event_page_count() {
            alloc::sweep(
                "Index::events",
                || (),
                || (),
                |_, _| index.events(page, bytes),
                is_refusal,
                |_, events| {
                    events.map(|it| {
                        (0..it.len())
                            .map(|at| it.key(at).unwrap().seq)
                            .collect::<Vec<_>>()
                    })
                },
            );
        } else {
            alloc::sweep(
                "Index::chunks",
                || (),
                || (),
                |_, _| index.chunks(page, bytes),
                is_refusal,
                |_, chunks| chunks.map(|it| it.iter().map(samples).collect::<Vec<_>>()),
            );
        }
    }
    for kind in SELECTORS {
        alloc::sweep(
            "Index::select",
            || (),
            || Query {
                scope: Some(selector(kind, "tenant")),
                class: None,
                metric: Some("requests".into()),
                labels: vec![
                    label("region", "us-iad", false),
                    label("protocol", "moq", false),
                ],
                range: TimeRange::live(0),
            },
            |_, query| index.select(query),
            is_refusal,
            |_, chosen| chosen.map(|it| (it.count(), it.next(0))),
        );
        alloc::sweep(
            "Index::select_events",
            || (),
            || Some(selector(kind, "tenant")),
            |_, scope| index.select_events(scope, TimeRange::live(0)),
            is_refusal,
            |_, chosen| chosen.map(|it| listed(&it)),
        );
    }
    alloc::sweep(
        "read_all",
        || (),
        || (),
        |_, _| read_all(&block),
        is_refusal,
        |_, count| count,
    );

    let made = Bins {
        scale: 2,
        max_buckets: 160,
        threshold: 0,
        zeros: 1,
        positive: vec![(-3, 1), (5, 2)],
        negative: vec![(2, 4)],
        sum: 1.5f64.to_bits(),
        bounds: None,
    };
    let made = histogram(&made);
    alloc::sweep(
        "StoredHistogram::of",
        || (),
        || (),
        |_, _| StoredHistogram::of(&made),
        is_refusal,
        |_, stored| stored.map(|it| bins(&it.restore().unwrap())),
    );
    let stored = StoredHistogram::of(&made).unwrap();
    alloc::sweep(
        "StoredHistogram::restore",
        || (),
        || (),
        |_, _| stored.restore(),
        is_refusal,
        |_, restored| restored.map(|it| bins(&it)),
    );
    let floats = || {
        [12.5, -0.25, 12.75]
            .map(|it| Finite::new(it).unwrap())
            .to_vec()
    };
    let reals = |values: Values| {
        let (kind, times) = (SeriesKind::GaugeFloat, vec![1, 2, 3]);
        let chunk = Chunk::new(kind, times, vec![], vec![], values, vec![], None).unwrap();
        (0..3)
            .map(|at| chunk.real(at).unwrap().get().to_bits())
            .collect::<Vec<_>>()
    };
    alloc::sweep(
        "Values::reals",
        || (),
        floats,
        |_, values| Values::reals(values),
        is_refusal,
        |_, values| values.map(reals),
    );
    alloc::sweep(
        "Values::rounded",
        || (),
        floats,
        |_, values| Values::rounded(&values, 1),
        is_refusal,
        |_, values| values.map(reals),
    );

    // A builder only shows what it holds once it has built it.
    let wanted = (0..)
        .map(random)
        .find(|it| it.series.len() > 4 && it.events.len() > 4 && it.codec == Codec::Raw);
    let wanted = wanted.unwrap();
    let state = || Some(builder(&wanted, 1));
    let finish = |builder: &mut Option<BlockBuilder>, done: Option<()>| {
        done.map(|()| builder.take().unwrap().build().unwrap().seal().unwrap())
    };
    // The lists double, so one of a few pushes in a row has to grow them.
    let pushes = 0..64u64;
    let event = |seq| Event {
        scope: scope("a"),
        kind: "more".into(),
        ts_ms: START,
        emitter: 1,
        run: 1,
        seq,
        labels: vec![label("region", "eu", false)],
        fields: vec![],
    };
    alloc::sweep(
        "BlockBuilder::push_event",
        || {
            // As many as fill the list: 4, 8, 16 and so on.
            let mut builder = BlockBuilder::new(meta(Codec::Raw), 10);
            pushes
                .clone()
                .for_each(|seq| builder.push_event(event(seq)).unwrap());
            Some(builder)
        },
        || event(64),
        |builder, event| builder.as_mut().unwrap().push_event(event),
        is_refusal,
        finish,
    );
    let series = |at: u64| Series {
        scope: scope_or_root(&format!("s{at:02}")),
        class: OverflowClass::Exact,
        metric: "load".into(),
        labels: vec![],
        chunk: Chunk::new(
            SeriesKind::GaugeInt,
            vec![START],
            vec![],
            vec![],
            Values::Signed(vec![at as i64]),
            vec![],
            None,
        )
        .unwrap(),
    };
    alloc::sweep(
        "BlockBuilder::push_series",
        || {
            let mut builder = BlockBuilder::new(meta(Codec::Raw), 10);
            pushes
                .clone()
                .for_each(|at| builder.push_series(series(at)).unwrap());
            Some(builder)
        },
        || series(64),
        |builder, series| builder.as_mut().unwrap().push_series(series),
        is_refusal,
        finish,
    );
    let late = DataQuality::from_bits(8).unwrap();
    alloc::sweep(
        "BlockBuilder::push_quality",
        || {
            let mut builder = BlockBuilder::new(meta(Codec::Raw), 10);
            pushes.clone().for_each(|at| {
                builder
                    .push_quality(scope_or_root(&format!("s{at:02}")), late)
                    .unwrap()
            });
            Some(builder)
        },
        || scope_or_root("s64"),
        |builder, scope| builder.as_mut().unwrap().push_quality(scope, late),
        is_refusal,
        finish,
    );
    alloc::sweep(
        "BlockBuilder::build",
        || (),
        || state().unwrap(),
        |_, builder| builder.build(),
        is_refusal,
        |_, draft| draft.map(|it| it.seal().unwrap()),
    );
    alloc::sweep(
        "Draft::seal",
        || (),
        || state().unwrap().build().unwrap(),
        |_, draft| draft.seal(),
        is_refusal,
        |_, block| block,
    );
}

/// How the reader takes a page of the golden block, which `metrics_block.mjs` asks wasm32 too.
fn page_answer(index: &Index, at: usize, bytes: &[u8]) -> String {
    if at < index.event_page_count() {
        return match read_events(index, at, bytes) {
            Err(error) => format!("{error:?}"),
            Ok(events) => (0..events.len())
                .map(|it| events.key(it).unwrap())
                .map(|it| format!("{} {} {};", it.ts_ms, it.emitter, it.seq))
                .collect(),
        };
    }
    let chunks = match read_chunks(index, at, bytes) {
        Err(error) => return format!("{error:?}"),
        Ok(chunks) => chunks,
    };
    chunks
        .iter()
        .map(|chunk| {
            let values = (0..chunk.timestamps().len()).map(|at| match chunk.kind() {
                SeriesKind::Histogram | SeriesKind::CumulativeHistogram => {
                    match chunk.histogram(at) {
                        Ok(histogram) => histogram.unwrap().count().to_string(),
                        Err(error) => format!("{error:?}"),
                    }
                }
                SeriesKind::GaugeInt => chunk.signed(at).unwrap().to_string(),
                SeriesKind::CounterInt | SeriesKind::CumulativeInt | SeriesKind::EventCount => {
                    chunk.integer(at).unwrap().to_string()
                }
                SeriesKind::GaugeIntRollup => {
                    let it = chunk.int_rollup(at).unwrap();
                    let (sum, count) = (it.sum, it.count);
                    format!(
                        "{} {} {sum} {count} {} {} {}",
                        it.min, it.max, it.last, it.last_ts_ms, it.written
                    )
                }
                SeriesKind::GaugeFloatRollup => {
                    let it = chunk.real_rollup(at).unwrap();
                    let [min, max, sum, last] =
                        [it.min, it.max, it.sum, it.last].map(|it| it.get().to_bits());
                    format!(
                        "{min} {max} {sum} {} {last} {} {}",
                        it.count, it.last_ts_ms, it.written
                    )
                }
                _ => chunk.real(at).unwrap().get().to_bits().to_string(),
            });
            let values: Vec<_> = values.collect();
            let times = |it: &[u64]| it.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
            let (at, ends) = (times(chunk.timestamps()), times(chunk.ends()));
            let (kind, resets) = (chunk.kind(), times(chunk.resets()));
            format!("{kind:?} {at} {} {ends} {resets};", values.join(","))
        })
        .collect()
}

#[test]
fn records_answers_for_wasm32() {
    let block = golden_block().unwrap().bytes;
    let index = Index::open(&block, block.len() as u64).unwrap();
    let footer_len = Trailer::read(&block).unwrap().footer_len as usize;
    let footer = &block[block.len() - TRAILER - footer_len..block.len() - TRAILER];
    let mut parity = fuzz::Parity::new();
    parity.add("golden", &block, "ok");
    let rng = &mut Rng::new(1);
    for _ in 0..fuzz::iterations(1000) {
        // Without matching hashes hardly anything gets past the trailer.
        let hostile = match rng.below(8) {
            0 => fuzz::mutate(rng, &block),
            _ => resealed(&block, &fuzz::mutate(rng, footer)),
        };
        let answer = BLOCK_HEAP.check(hostile.len(), || hostile_case(&hostile));
        parity.add("block", &hostile, &answer.to_string());
        let at = rng.below(index.page_count() as u64) as usize;
        let bytes = mutated_page(rng, &index, at, &block);
        let answer = page_answer(&index, at, &bytes);
        parity.add("page", &[&[at as u8], &bytes[..]].concat(), &answer);
    }
    for bytes in hostile_columns().into_iter().chain(hostile_layouts()) {
        let answer = BLOCK_HEAP.check(bytes.len(), || hostile_case(&bytes));
        assert!(answer < 256);
        parity.add("block", &bytes, &answer.to_string());
    }
    parity.add("posting", &forged_posting(), "0");
    for bytes in [&block, &forged_posting()] {
        let index = Index::open(bytes, bytes.len() as u64).unwrap();
        parity.add("heap", bytes, &index.decoded_heap_bytes().to_string());
    }
    parity.write();
}

/// The builder's refusals, each for one fault.
#[test]
fn the_builder_refuses_what_no_reader_would_take() {
    let gauge = |timestamps: &[u64]| {
        let values = Values::Signed(timestamps.iter().map(|_| 1).collect());
        Chunk::new(
            SeriesKind::GaugeInt,
            timestamps.to_vec(),
            vec![],
            vec![],
            values,
            vec![],
            None,
        )
    };
    let series = |labels: Vec<Label>, chunk: Chunk| Series {
        scope: scope_or_root("a"),
        class: OverflowClass::Exact,
        metric: "load".into(),
        labels,
        chunk,
    };
    let built = |all: Vec<Series>| {
        let mut builder = BlockBuilder::new(meta(Codec::Raw), 100);
        all.into_iter()
            .for_each(|it| builder.push_series(it).unwrap());
        builder.build().err()
    };
    assert_eq!(built(vec![]), None);
    let one = |at: u64| gauge(&[START + at, START + at + 5]).unwrap();
    assert_eq!(
        built(vec![series(vec![], one(0)), series(vec![], one(6))]),
        None
    );
    assert!(built(vec![series(vec![], one(0)), series(vec![], one(0))]).is_some());
    assert_eq!(
        built(vec![series(vec![], one(0)), series(vec![], one(5))]),
        Some(BlockError::NonCanonical)
    );
    let twice = vec![label("k", "1", false), label("k", "2", false)];
    assert!(built(vec![series(twice, one(0))]).is_some());
    assert!(built(vec![series(vec![label("k\n", "1", false)], one(0))]).is_some());
    assert!(built(vec![series(vec![], gauge(&[START - 1]).unwrap())]).is_some());
    assert!(built(vec![series(vec![], gauge(&[END]).unwrap())]).is_some());

    // A page is refused before it is sealed, if its bytes aren't what its codec says.
    let builder = BlockBuilder::new(meta(Codec::Zstd), 100);
    assert_eq!(
        builder.build().unwrap().seal().err(),
        Some(BlockError::Unsupported)
    );
    let builder = BlockBuilder::new(
        Meta {
            replaces: vec![BlockHash { high: 1, low: 1 }; 2],
            ..meta(Codec::Raw)
        },
        100,
    );
    assert_eq!(builder.build().err(), Some(BlockError::Invalid));
    let span = |min_cursor, max_cursor| CursorSpan {
        ring_epoch: 1,
        min_cursor,
        max_cursor,
    };
    let builder = BlockBuilder::new(
        Meta {
            cursor_spans: vec![span(5, 9), span(9, 12)],
            ..meta(Codec::Raw)
        },
        100,
    );
    assert_eq!(builder.build().err(), Some(BlockError::Invalid));
    let draft = BlockBuilder::new(meta(Codec::Raw), 100).build().unwrap();
    assert_eq!(
        draft.seal_stored(vec![]).err(),
        Some(BlockError::Unsupported)
    );

    assert!(gauge(&[]).is_err());
    assert!(
        built(vec![series(
            vec![],
            gauge(&[START + 5, START + 5]).unwrap()
        )])
        .is_some()
    );
    assert!(
        built(vec![series(
            vec![],
            gauge(&[START + 5, START + 4, START + 6]).unwrap()
        )])
        .is_some()
    );
    let mismatched = |kind, starts, values| {
        Chunk::new(kind, vec![5], starts, vec![], values, vec![], None).is_err()
    };
    assert!(mismatched(
        SeriesKind::GaugeInt,
        vec![],
        Values::Integers(vec![1])
    ));
    assert!(mismatched(
        SeriesKind::GaugeInt,
        vec![None],
        Values::Signed(vec![1])
    ));
    assert!(mismatched(
        SeriesKind::CounterInt,
        vec![],
        Values::Integers(vec![1])
    ));
    assert!(mismatched(
        SeriesKind::CounterInt,
        vec![Some(6)],
        Values::Integers(vec![1])
    ));
    assert!(mismatched(
        SeriesKind::CounterInt,
        vec![None],
        Values::Integers(vec![1, 2])
    ));
    assert!(!mismatched(
        SeriesKind::CounterInt,
        vec![Some(5)],
        Values::Integers(vec![1])
    ));

    // Only a running total can start over, and then each sample says how often.
    let resetting = |kind, resets| {
        let values = Values::Integers(vec![1]);
        Chunk::new(kind, vec![5], vec![None], resets, values, vec![], None).is_ok()
    };
    assert!(resetting(SeriesKind::CumulativeInt, vec![3]));
    assert!(!resetting(SeriesKind::CumulativeInt, vec![3, 3]));
    assert!(!resetting(SeriesKind::CounterInt, vec![3]));
    assert!(!resetting(SeriesKind::EventCount, vec![3]));

    // The last value of a rollup lies between its bounds, even for a correction.
    let rollup = |min, max, last, count| {
        let (int, sum, last_ts_ms) = (
            SeriesKind::GaugeIntRollup,
            i128::from(min) * i128::from(count),
            5,
        );
        let it = IntRollup {
            written: 1,
            min,
            max,
            sum,
            count,
            last,
            last_ts_ms,
        };
        let real = |it: i64| Finite::new(it as f64).unwrap();
        let same = RealRollup {
            written: 1,
            min: real(min),
            max: real(max),
            sum: real(sum as i64),
            count,
            last: real(last),
            last_ts_ms,
        };
        assert_eq!(it.is_possible(), same.is_possible());
        let build = |kind, values| {
            let chunk = Chunk::new(kind, vec![START], vec![], vec![], values, vec![], None);
            built(vec![series(vec![], chunk.unwrap())]).is_none()
        };
        let is_kept = build(int, Values::IntRollups(vec![it]));
        let float = SeriesKind::GaugeFloatRollup;
        assert_eq!(build(float, Values::RealRollups(vec![same])), is_kept);
        is_kept
    };
    assert!(rollup(-1, 3, 3, 2) && rollup(2, 2, 2, 1));
    assert!(!rollup(-1, 3, 4, 2) && !rollup(-1, 3, -2, 2) && rollup(2, 2, 2, 0));
}

fn gauge_at(scope: Option<Scope>, class: OverflowClass, metric: &str) -> Series {
    let chunk = Chunk::new(
        SeriesKind::GaugeInt,
        vec![START],
        vec![],
        vec![],
        Values::Signed(vec![1]),
        vec![],
        None,
    );
    Series {
        scope,
        class,
        metric: metric.into(),
        labels: vec![],
        chunk: chunk.unwrap(),
    }
}

fn event_at(scope: Scope, run: u128, seq: u64) -> Event {
    Event {
        scope,
        kind: "log".into(),
        ts_ms: START + seq,
        emitter: 1,
        run,
        seq,
        labels: vec![],
        fields: vec![],
    }
}

#[test]
fn absent_scope_needs_no_bitmap() {
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 100);
    builder
        .push_series(gauge_at(scope_or_root("a"), OverflowClass::Exact, "load"))
        .unwrap();
    let block = builder.build().unwrap().seal().unwrap();
    let index = Index::open(&block.bytes, block.bytes.len() as u64).unwrap();
    for kind in SELECTORS {
        let query = Query {
            scope: Some(selector(kind, "missing")),
            class: None,
            metric: None,
            labels: vec![],
            range: TimeRange::live(0),
        };
        let before = alloc::allocations();
        let chosen = index.select(query).unwrap();
        assert_eq!(chosen.count(), 0);
        assert_eq!(alloc::allocations(), before);
    }
}

/// What the root overflowed into comes back, and only a scan of everything finds it.
#[test]
fn the_root_has_only_what_overflowed() {
    use OverflowClass::{Exact, OverflowCatchAll, OverflowDetail};
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 100);
    for (scope, class) in [
        (None, OverflowDetail),
        (None, OverflowCatchAll),
        (scope_or_root("a"), Exact),
        (scope_or_root("a"), OverflowDetail),
    ] {
        builder.push_series(gauge_at(scope, class, "load")).unwrap();
    }
    let folded = DataQuality::from_bits(1).unwrap();
    builder.push_quality(None, folded).unwrap();
    let block = builder.build().unwrap().seal().unwrap();
    let index = Index::open(&block.bytes, block.bytes.len() as u64).unwrap();
    let found: Vec<_> = (0..index.chunk_count())
        .map(|at| key(&index, at))
        .map(|it| (it.0, it.1))
        .collect();
    let wanted = [
        ("", OverflowDetail),
        ("", OverflowCatchAll),
        ("a", Exact),
        ("a", OverflowDetail),
    ];
    assert_eq!(found, wanted.map(|(scope, class)| (scope.into(), class)));
    let (id, quality) = index.quality(0).unwrap();
    assert_eq!((index.text(id), quality.bits()), (Some(""), 1));
    assert_eq!(index.scope_range(), Some(("", "a")));
    let select = |scope, class| {
        let query = Query {
            scope,
            class,
            metric: None,
            labels: vec![],
            range: TimeRange::live(0),
        };
        listed(&index.select(query).unwrap())
    };
    assert_eq!(select(None, None), [0, 1, 2, 3]);
    assert_eq!(select(None, Some(OverflowCatchAll)), [1]);
    assert_eq!(select(None, Some(Exact)), [2]);
    for (kind, wanted) in SELECTORS
        .into_iter()
        .zip([vec![2], vec![3], vec![2, 3], vec![3]])
    {
        assert_eq!(select(Some(selector(kind, "a")), None), wanted, "{kind:?}");
    }

    // An exact series needs a scope, and there is no other way to say that it has none.
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 100);
    builder.push_series(gauge_at(None, Exact, "load")).unwrap();
    assert_eq!(builder.build().err(), Some(BlockError::Invalid));
    for bad in ["", "a/.metrics", "a/..", "a/", "a\\", "a//b", "a/*"] {
        assert!(Scope::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn direct_selectors_take_an_escaped_slash_for_text() {
    let scopes = ["a", "a/b", "a/b/c", "a/b\\/c", "a\\/b", "ab"];
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 1);
    for (seq, text) in scopes.iter().enumerate() {
        for class in [OverflowClass::Exact, OverflowClass::OverflowCatchAll] {
            builder
                .push_series(gauge_at(scope_or_root(text), class, "load"))
                .unwrap();
        }
        builder
            .push_event(event_at(scope(text), 1, seq as u64))
            .unwrap();
    }
    let block = builder.build().unwrap().seal().unwrap();
    let index = Index::open(&block.bytes, block.bytes.len() as u64).unwrap();
    use OverflowClass::{Exact, OverflowCatchAll as Folded};
    let all = |of: &[&str]| -> BTreeSet<String> { of.iter().map(|it| it.to_string()).collect() };
    let cases: [(_, _, &[(&str, OverflowClass)], &[&str]); 8] = [
        (ScopeKind::Exact, "a", &[("a", Exact)], &["a"]),
        (
            ScopeKind::Direct,
            "a",
            &[("a", Folded), ("a/b", Exact), ("a/b\\/c", Exact)],
            &["a/b", "a/b\\/c"],
        ),
        (
            ScopeKind::Direct,
            "a/b",
            &[("a/b", Folded), ("a/b/c", Exact)],
            &["a/b/c"],
        ),
        (
            ScopeKind::Recursive,
            "a/b",
            &[
                ("a/b", Exact),
                ("a/b", Folded),
                ("a/b/c", Exact),
                ("a/b/c", Folded),
            ],
            &["a/b", "a/b/c"],
        ),
        (ScopeKind::Overflow, "a", &[("a", Folded)], &[]),
        (ScopeKind::Exact, "a\\/b", &[("a\\/b", Exact)], &["a\\/b"]),
        (ScopeKind::Direct, "a\\/b", &[("a\\/b", Folded)], &[]),
        (ScopeKind::Recursive, "a/none", &[], &[]),
    ];
    for (kind, prefix, chunks, events) in cases {
        let query = Query {
            scope: Some(selector(kind, prefix)),
            class: None,
            metric: None,
            labels: vec![],
            range: TimeRange::live(START),
        };
        let found: Vec<_> = listed(&index.select(query).unwrap())
            .into_iter()
            .map(|at| key(&index, at))
            .map(|it| (it.0, it.1))
            .collect();
        let chunks: Vec<_> = chunks.iter().map(|it| (it.0.to_string(), it.1)).collect();
        assert_eq!(found, chunks, "{kind:?} {prefix}");
        // Each page has one event, so nothing has to come along with another.
        let pages = index
            .select_events(Some(selector(kind, prefix)), TimeRange::live(START))
            .unwrap();
        let found: BTreeSet<String> = listed(&pages)
            .into_iter()
            .flat_map(|at| event_places(&index, at, &block.bytes))
            .map(|it| it.0)
            .collect();
        assert_eq!(found, all(events), "{kind:?} {prefix}");
    }
    let near = |range| listed(&index.select_events(None, range).unwrap()).len();
    assert_eq!(near(TimeRange::live(0)), 6);
    assert_eq!(near(TimeRange::live(START + 5)), 1);
    assert_eq!(near(TimeRange::closed(START, START + 2).unwrap()), 2);
    assert_eq!(near(TimeRange::closed(0, START).unwrap()), 0);
}

/// Cuts a block into its footer's bytes, to change them behind a valid hash.
fn footer_of(block: &[u8]) -> Vec<u8> {
    let len = Trailer::read(block).unwrap().footer_len as usize;
    block[block.len() - TRAILER - len..block.len() - TRAILER].to_vec()
}

fn replaced(bytes: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    assert_eq!(old.len(), new.len());
    let places: Vec<usize> = (0..bytes.len())
        .filter(|at| bytes[*at..].starts_with(old))
        .collect();
    assert_eq!(places.len(), 1, "one place to change");
    let mut bytes = bytes.to_vec();
    bytes[places[0]..places[0] + new.len()].copy_from_slice(new);
    bytes
}

/// A footer whose scopes `metrics_core` wouldn't take doesn't open, whichever list names them.
#[test]
fn readers_refuse_what_is_no_scope() {
    type Push = fn(&mut BlockBuilder);
    let pushes: [Push; 3] = [
        |it| {
            let class = OverflowClass::Exact;
            it.push_series(gauge_at(scope_or_root("a/12345678"), class, "load"))
                .unwrap()
        },
        |it| {
            let quality = DataQuality::from_bits(2).unwrap();
            it.push_quality(scope_or_root("a/12345678"), quality)
                .unwrap()
        },
        |it| it.push_event(event_at(scope("a/12345678"), 1, 1)).unwrap(),
    ];
    for (at, push) in pushes.into_iter().enumerate() {
        let mut builder = BlockBuilder::new(meta(Codec::Raw), 100);
        push(&mut builder);
        let block = builder.build().unwrap().seal().unwrap().bytes;
        let opened = |text: &str| {
            let footer = replaced(&footer_of(&block), b"a/12345678", text.as_bytes());
            let block = resealed(&block, &footer);
            open_block(&block).err()
        };
        assert_eq!(opened("a/87654321"), None, "list {at}");
        for bad in [
            "x/.metrics",
            "a/1234567/",
            "a/1234567\\",
            "a//2345678",
            "aaaaaaa/..",
            "/123456789",
        ] {
            assert!(Scope::parse(bad).is_err(), "{bad}");
            let found = opened(bad);
            assert_eq!(found, Some(BlockError::Invalid), "{bad} in list {at}");
        }
    }
}

/// An empty text is the root to what overflowed, and nothing to an exact series.
#[test]
fn readers_refuse_an_exact_series_of_the_root() {
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 100);
    let class = OverflowClass::OverflowDetail;
    builder.push_series(gauge_at(None, class, "load")).unwrap();
    let block = builder.build().unwrap().seal().unwrap().bytes;
    // One header: the scope and the metric have ids 0 and 1, and the class is between them.
    let header = |class| [1, 0, class, 1, 0, SeriesKind::GaugeInt as u8];
    let opened = |class| {
        let footer = replaced(&footer_of(&block), &header(1), &header(class));
        let block = resealed(&block, &footer);
        open_block(&block).err()
    };
    assert_eq!([opened(1), opened(2)], [None, None]);
    assert_eq!(opened(0), Some(BlockError::Invalid));
}

#[test]
fn no_event_is_without_a_run_or_a_scope() {
    let built = |run| {
        let mut builder = BlockBuilder::new(meta(Codec::Raw), 100);
        builder.push_event(event_at(scope("s"), run, 1)).unwrap();
        builder.build()
    };
    assert_eq!(built(0).err(), Some(BlockError::Invalid));
    let block = built(1).unwrap().seal().unwrap().bytes;
    let index = Index::open(&block, block.len() as u64).unwrap();
    let page = index.stored(0, &block).unwrap();
    assert!(index.events(0, page).is_ok());
    // Another run changes one byte, so that is where the run is.
    let other = built(2).unwrap().seal().unwrap().bytes;
    let other = Index::open(&other, other.len() as u64)
        .unwrap()
        .stored(0, &other)
        .unwrap()
        .to_vec();
    let places: Vec<usize> = (0..page.len())
        .filter(|at| page[*at] != other[*at])
        .collect();
    let [run] = places[..] else {
        panic!("one byte is the run: {places:?}")
    };
    assert_eq!((page[run], other[run]), (1, 2));
    let mut hostile = page.to_vec();
    hostile[run] = 0;
    assert_eq!(
        read_events(&index, 0, &hostile).err(),
        Some(BlockError::Invalid)
    );
}

/// A page may name any text between its first and its last scope, but only a scope is taken.
#[test]
fn pages_of_events_name_only_scopes() {
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 100);
    for (seq, text) in ["a", "c", "d"].into_iter().enumerate() {
        let mut event = event_at(scope(text), 1, seq as u64);
        event.kind = "b/".into();
        builder.push_event(event).unwrap();
    }
    let block = builder.build().unwrap().seal().unwrap().bytes;
    let index = Index::open(&block, block.len() as u64).unwrap();
    assert_eq!(index.text(1), Some("b/"));
    let page = index.stored(0, &block).unwrap();
    assert_eq!(page[..4], [3, 0, 2, 3]);
    assert!(index.events(0, page).is_ok());
    let mut hostile = page.to_vec();
    hostile[2] = 1;
    assert_eq!(
        read_events(&index, 0, &hostile).err(),
        Some(BlockError::Invalid)
    );
}

#[test]
fn a_block_has_a_closed_range() {
    assert!(TimeRange::closed(5, 5).is_none());
    assert!(TimeRange::closed(6, 5).is_none());
    let live = Meta {
        range: TimeRange::live(START),
        ..meta(Codec::Raw)
    };
    let mut builder = BlockBuilder::new(live, 100);
    assert_eq!(builder.build().err(), Some(BlockError::Invalid));
    builder = BlockBuilder::new(meta(Codec::Raw), 100);
    let block = builder.build().unwrap().seal().unwrap().bytes;
    let mut old = block.clone();
    let len = old.len();
    old[len - 1] = b'2';
    assert_eq!(
        open_block(&old).err(),
        Some(BlockError::Unsupported),
        "MB02 had looser scopes and runs"
    );
}

/// An hour of cursors with a gap, a rollup's hashes and its resolution.
#[test]
fn footers_keep_where_a_block_came_from() {
    let hash = |low| BlockHash {
        high: 1 << 100,
        low,
    };
    let span = |min_cursor, max_cursor| CursorSpan {
        ring_epoch: 1 << 127,
        min_cursor,
        max_cursor,
    };
    let whole = Meta {
        resolution: Resolution::OneHour,
        written: None,
        cursor_spans: vec![span(1, 5), span(9, u64::MAX)],
        import_batch_hashes: vec![hash(7), hash(3)],
        replaces: vec![hash(u128::MAX)],
        ..meta(Codec::Raw)
    };
    let block = BlockBuilder::new(whole, 1).build().unwrap().seal().unwrap();
    let index = Index::open(&block.bytes, block.bytes.len() as u64).unwrap();
    assert_eq!(index.resolution(), Resolution::OneHour);
    assert_eq!(index.time_range(), (START, END));
    let spans: Vec<_> = (0..)
        .map_while(|at| index.cursor_span(at))
        .map(|it| (it.min_cursor, it.max_cursor))
        .collect();
    assert_eq!(spans, [(1, 5), (9, u64::MAX)]);
    assert_eq!(
        (index.import_batch_hash(0), index.import_batch_hash(1)),
        (Some(hash(3)), Some(hash(7)))
    );
    assert_eq!(
        (index.replaced(0), index.replaced(1)),
        (Some(hash(u128::MAX)), None)
    );
    assert_eq!(index.scope_range(), None);
}

/// Decodes the columns of one integer counter by the README, apart from the crate's own reader.
#[test]
fn a_page_has_the_bytes_that_the_readme_says() {
    let timestamps: Vec<u64> = vec![
        START,
        START + 1000,
        START + 2000,
        START + 2999,
        START + 9000,
    ];
    let increases: Vec<u64> = vec![0, 127, 128, u64::MAX, 1];
    let chunk = Chunk::new(
        SeriesKind::CounterInt,
        timestamps.clone(),
        vec![None, None, Some(START), Some(START), Some(START + 1)],
        vec![],
        Values::Integers(increases.clone()),
        vec![],
        None,
    )
    .unwrap();
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 1);
    builder
        .push_series(Series {
            scope: scope_or_root("a"),
            class: OverflowClass::Exact,
            metric: "m".into(),
            labels: vec![],
            chunk,
        })
        .unwrap();
    let draft = builder.build().unwrap();
    let page = draft.page(0).unwrap();
    let mut at = 0;
    let mut varint = || {
        let it = decode_varint(&page[at..]).unwrap();
        assert_eq!(encode_varint(it.value).unwrap(), page[at..at + it.length]);
        at += it.length;
        it.value
    };
    let zigzag = |it: u64| (it >> 1) ^ (it & 1).wrapping_neg();
    assert_eq!(varint(), 1, "how many chunks");
    assert_eq!(varint(), 0, "the kind");
    assert_eq!(varint(), 5);
    let (mut last, mut apart) = (0u64, 0u64);
    for (at, wanted) in timestamps.iter().enumerate() {
        let now = last.wrapping_add(apart).wrapping_add(zigzag(varint()));
        assert_eq!(now, *wanted);
        apart = if at == 0 { 0 } else { now - last };
        last = now;
    }
    assert_eq!(varint(), 5);
    assert_eq!([varint(), varint()], [0, 0], "still unknown");
    assert_eq!([varint(), varint()], [2, START]);
    assert_eq!(varint(), 0, "the same");
    assert_eq!([varint(), varint()], [3, 2], "one later, in zigzag");
    assert_eq!(varint(), 0, "no resets, as it isn't cumulative");
    assert_eq!([varint(), varint()], [0, 5]);
    assert_eq!([(); 5].map(|()| varint()).to_vec(), increases);
    assert_eq!([varint(), varint()], [0, 0], "no end and no total");
    assert_eq!(at, page.len());
}

#[test]
fn scaled_floats_come_back_bit_for_bit() {
    let rng = &mut Rng::new(5);
    let mut scaled = 0;
    for _ in 0..20_000 {
        let decimals = rng.below(12) as i32;
        let values: Vec<f64> = (0..4)
            .map(|_| {
                let units =
                    (rng.wide() >> 10) as i64 as f64 * if rng.one_in(2) { -1.0 } else { 1.0 };
                units / 10f64.powi(decimals)
            })
            .collect();
        let held =
            Values::reals(values.iter().map(|it| Finite::new(*it).unwrap()).collect()).unwrap();
        // Compare every candidate scale independently, including values near the 53-bit limit.
        let expected = (0u8..=9).find(|&scale| {
            let factor = 10f64.powi(i32::from(scale));
            values.iter().all(|&value| {
                let scaled = value * factor;
                scaled.abs() < 9007199254740992.0
                    && ((scaled.round() as i64 as f64) / factor).to_bits() == value.to_bits()
            })
        });
        let actual = match &held {
            Values::ScaledReals(scale, _) => Some(*scale),
            _ => None,
        };
        assert_eq!(actual, expected, "{values:?}");
        scaled += usize::from(actual.is_some());
        let (kind, times) = (SeriesKind::GaugeFloat, vec![1, 2, 3, 4]);
        let held = Chunk::new(kind, times, vec![], vec![], held, vec![], None).unwrap();
        for (at, value) in values.iter().enumerate() {
            assert_eq!(
                held.real(at).unwrap().get().to_bits(),
                value.to_bits(),
                "{value:e}"
            );
        }
    }
    assert!(scaled > 5000, "{scaled}");
    // Zero has a sign, which an integer hasn't.
    let zeros = Values::reals(vec![Finite::new(-0.0).unwrap()]).unwrap();
    assert!(matches!(zeros, Values::Reals(_)));
    let noisy: Vec<Finite> = [1.23456, -1.23456, 0.0]
        .map(|it| Finite::new(it).unwrap())
        .to_vec();
    let Values::ScaledReals(2, units) = Values::rounded(&noisy, 2).unwrap() else {
        panic!("two decimals")
    };
    assert_eq!(units, [123, -123, 0]);
    assert!(Values::rounded(&noisy, 10).is_err());
}

#[test]
fn rounding_preserves_integer_units_and_values_below_half() {
    let large = [
        Finite::new((4_503_599_627_370_496u64 + 1) as f64).unwrap(),
        Finite::new(-((4_503_599_627_370_496u64 + 1) as f64)).unwrap(),
    ];
    let Values::ScaledReals(0, units) = Values::rounded(&large, 0).unwrap() else {
        panic!("large integers stay exact")
    };
    assert_eq!(units, [4_503_599_627_370_497, -4_503_599_627_370_497]);
    let just_below_half = Finite::new(0.5 - 2f64.powi(-54)).unwrap();
    let Values::ScaledReals(0, units) = Values::rounded(&[just_below_half], 0).unwrap() else {
        panic!("half edge")
    };
    assert_eq!(units, [0]);

    let edge = [0.5, -0.5, -(0.5 - 2f64.powi(-54))].map(|x| Finite::new(x).unwrap());
    let Values::ScaledReals(0, units) = Values::rounded(&edge, 0).unwrap() else {
        panic!("rounded units")
    };
    assert_eq!(units, [1, -1, 0]);
}

#[test]
fn duplicate_event_keys_are_rejected_even_on_a_page_boundary() {
    for budget in [1, 2, 100] {
        let mut builder = BlockBuilder::new(meta(Codec::Raw), budget);
        for seq in [1, 2, 2] {
            builder.push_event(event_at(scope("a"), 1, seq)).unwrap();
        }
        assert_eq!(builder.build().err(), Some(BlockError::NonCanonical));
    }
}

#[test]
fn integer_rollup_sums_are_bounded_by_their_extrema() {
    let impossible = IntRollup {
        written: 1,
        min: 0,
        max: 1,
        sum: 3,
        count: 2,
        last: 1,
        last_ts_ms: START,
    };
    let chunk = Chunk::new(
        SeriesKind::GaugeIntRollup,
        vec![START],
        vec![],
        vec![],
        Values::IntRollups(vec![impossible]),
        vec![],
        None,
    );
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 1);
    builder
        .push_series(Series {
            scope: Some(scope("a")),
            class: OverflowClass::Exact,
            metric: "impossible".into(),
            labels: vec![],
            chunk: chunk.unwrap(),
        })
        .unwrap();
    assert!(matches!(builder.build(), Err(BlockError::Invalid)));
}

fn wire_words(words: &[u64]) -> Vec<u8> {
    words
        .iter()
        .flat_map(|&word| encode_varint(word).unwrap())
        .collect()
}

fn one_page(chunk: Chunk) -> Vec<u8> {
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 20);
    builder
        .push_series(Series {
            scope: scope_or_root("a"),
            class: OverflowClass::Exact,
            metric: "m".into(),
            labels: vec![],
            chunk,
        })
        .unwrap();
    builder.build().unwrap().seal().unwrap().bytes
}

// Change a single column and repair both hashes, so a hash failure cannot satisfy the test.
fn forged_column(block: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let index = Index::open(block, block.len() as u64).unwrap();
    let page = index.stored(0, block).unwrap();
    assert_eq!(index.page_count(), 1);
    let forged = replaced(page, from, to);
    let mut bytes = block.to_vec();
    bytes[4..4 + forged.len()].copy_from_slice(&forged);
    let mut footer = footer_of(block);
    let digest = |data: &[u8]| {
        let h = BlockHash::of(data).unwrap();
        [h.high.to_be_bytes(), h.low.to_be_bytes()].concat()
    };
    let old = digest(page);
    assert!(footer.ends_with(&old));
    footer.truncate(footer.len() - old.len());
    footer.extend(digest(&forged));
    resealed(&bytes, &footer)
}

fn hostile_columns() -> Vec<Vec<u8>> {
    let mut cases = vec![];
    let rollup = IntRollup {
        written: 1,
        min: 0,
        max: 1,
        sum: 1,
        count: 2,
        last: 1,
        last_ts_ms: START,
    };
    let ints = one_page(
        Chunk::new(
            SeriesKind::GaugeIntRollup,
            vec![START],
            vec![],
            vec![],
            Values::IntRollups(vec![rollup]),
            vec![],
            None,
        )
        .unwrap(),
    );
    // last, minimum and maximum deltas, then the two halves of sum, then count.
    cases.push(forged_column(
        &ints,
        &[2, 1, 0, 0, 1, 2],
        &[2, 1, 0, 0, 3, 2],
    ));
    let reals = one_page(
        Chunk::new(
            SeriesKind::GaugeFloat,
            vec![START],
            vec![],
            vec![],
            Values::Reals(vec![finite(3)]),
            vec![],
            None,
        )
        .unwrap(),
    );
    for word in [[4, 1, 1, 0], [4, 1, 1, 2], [4, 1, 64, 3]] {
        cases.push(forged_column(&reals, &[4, 1, 1, 3], &word));
    }
    let counts = one_page(
        Chunk::new(
            SeriesKind::CumulativeInt,
            vec![START, START + 1, START + 2],
            vec![None, Some(40), Some(41)],
            vec![],
            Values::Integers(vec![5, 6, 7]),
            vec![],
            Some(Latest {
                start_ms: Some(42),
                ts_ms: 43,
                total: Total::Integer(18),
            }),
        )
        .unwrap(),
    );
    // Clearing an absent start, reintroducing a present start, and a zero delta all have shorter encodings.
    for starts in [
        [3, 1, 2, 40, 3, 2],
        [3, 0, 2, 40, 2, 41],
        [3, 0, 2, 40, 3, 0],
    ] {
        cases.push(forged_column(&counts, &[3, 0, 2, 40, 3, 2], &starts));
    }
    cases.push(forged_column(&counts, &[18, 1, 42, 43], &[18, 1, 44, 43]));
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 20);
    builder.push_event(event_at(scope("a"), 41, 1)).unwrap();
    builder.push_event(event_at(scope("a"), 42, 2)).unwrap();
    let events = builder.build().unwrap().seal().unwrap().bytes;
    cases.push(forged_column(
        &events,
        &[2, 0, 0, 41, 0, 0, 42],
        &[2, 0, 0, 41, 0, 0, 41],
    ));
    cases
}

fn hostile_layouts() -> Vec<Vec<u8>> {
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 1);
    for (seq, name) in [(1, "a"), (2, "b")] {
        builder.push_event(event_at(scope(name), 1, seq)).unwrap();
    }
    for at in [START, START + 10] {
        let mut series = gauge_at(scope_or_root("a"), OverflowClass::Exact, "m");
        series.chunk = Chunk::new(
            SeriesKind::GaugeInt,
            vec![at],
            vec![],
            vec![],
            Values::Signed(vec![1]),
            vec![],
            None,
        )
        .unwrap();
        builder.push_series(series).unwrap();
    }
    let block = builder.build().unwrap().seal().unwrap().bytes;
    let index = Index::open(&block, block.len() as u64).unwrap();
    let page = index.page(0).unwrap();
    let len = page.raw_len as u64;
    let hash = [page.hash.high.to_be_bytes(), page.hash.low.to_be_bytes()].concat();
    let footer = footer_of(&block);
    let forge = |old: &[u64], new: &[u64]| {
        resealed(
            &block,
            &replaced(&footer, &wire_words(old), &wire_words(new)),
        )
    };
    let descriptor = |items, raw| [wire_words(&[items, len, raw]), hash.clone()].concat();
    let change_page = |items, raw| {
        resealed(
            &block,
            &replaced(&footer, &descriptor(1, len), &descriptor(items, raw)),
        )
    };
    vec![
        change_page(0, len),
        change_page(1, len + 1),
        forge(
            &[0, 0, START + 1, START + 2, 1, 1],
            &[1, 1, START + 1, START + 2, 0, 0],
        ),
        forge(&[START, START, 1], &[START, START + 10, 1]),
    ]
}

#[test]
fn malformed_columns_and_layouts_fail_after_checksum_verification() {
    for bytes in hostile_columns() {
        let index = open_block(&bytes).unwrap();
        let page = index.stored(0, &bytes).unwrap();
        assert_eq!(page_answer(&index, 0, page), "Invalid");
    }
    for bytes in hostile_layouts() {
        assert!(matches!(
            open_block(&bytes),
            Err(BlockError::Invalid | BlockError::Limit)
        ));
    }
}

fn forged_posting() -> Vec<u8> {
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 1);
    let mut first = gauge_at(scope_or_root("a"), OverflowClass::Exact, "b");
    first.labels.push(label("k", "v", false));
    builder.push_series(first).unwrap();
    builder
        .push_series(gauge_at(scope_or_root("a"), OverflowClass::Exact, "c"))
        .unwrap();
    let block = builder.build().unwrap().seal().unwrap().bytes;
    // The label k=v (ids 3,4) now claims both chunks.
    let footer = replaced(
        &footer_of(&block),
        &[1, 3, 4, 0, 1, 0, 1],
        &[1, 3, 4, 0, 1, 0, 2],
    );
    resealed(&block, &footer)
}

#[test]
fn postings_cannot_select_a_chunk_without_its_label() {
    let bytes = forged_posting();
    let index = Index::open(&bytes, bytes.len() as u64).unwrap();
    let query = Query {
        scope: None,
        class: None,
        metric: None,
        labels: vec![label("k", "v", false)],
        range: TimeRange::live(0),
    };
    assert_eq!(listed(&index.select(query).unwrap()), vec![0]);
}

#[test]
fn page_directories_agree_with_a_scan_and_are_charged_to_the_cache() {
    let mut builder = BlockBuilder::new(meta(Codec::Raw), 1);
    for seq in 0..64 {
        builder.push_event(event_at(scope("a"), 1, seq)).unwrap();
        let mut series = gauge_at(scope_or_root("a"), OverflowClass::Exact, &format!("m{seq}"));
        series.labels.push(label("k", &seq.to_string(), false));
        builder.push_series(series).unwrap();
    }
    let bytes = builder.build().unwrap().seal().unwrap().bytes;
    let before = alloc::live();
    let index = Index::open(&bytes, bytes.len() as u64).unwrap();
    let held = alloc::live() - before;
    assert!(
        index.decoded_heap_bytes() >= held as u64,
        "charged {} of {held} bytes",
        index.decoded_heap_bytes()
    );
    assert_eq!(index.page_count(), 128);
    let mut offset = 4;
    for at in 0..index.page_count() {
        let page = index.page(at).unwrap();
        assert_eq!(index.extent(at), Ok((offset, page.stored_len)));
        offset += page.stored_len as u64;
        if at >= 64 {
            assert_eq!(index.place(at - 64), Some((at, 0)));
            assert_eq!(
                index
                    .chunks(at, index.stored(at, &bytes).unwrap())
                    .unwrap()
                    .len(),
                1
            );
        }
    }
    assert_eq!(index.place(64), None);
    assert_eq!(index.place(usize::MAX), None);
    assert!(index.extent(128).is_err());
}

#[test]
fn raw_blocks_match_the_ordered_mb04_writer() {
    // Length-delimited MB04 blocks with randomized rollup ordinals. Keep libzstd versions out of this vector.
    let mut bytes = Vec::new();
    let raw = (0..400).step_by(2).map(|seed| build(&random(seed), seed));
    for block in std::iter::once(golden_block().unwrap()).chain(raw) {
        bytes.extend_from_slice(&(block.bytes.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&block.bytes);
    }
    assert_eq!(
        BlockHash::of(&bytes).unwrap(),
        BlockHash {
            high: 0x21a03850e297a9594576e40e1b1fd9c1,
            low: 0xe50b5c3c136fae8f9a8cdb43babc01c5,
        }
    );
}

#[test]
fn digests_need_no_heap_and_match_across_stripe_boundaries() {
    let rng = &mut Rng::new(37);
    let bytes: Vec<u8> = (0..320).map(|_| rng.wide() as u8).collect();
    for offset in 0..16 {
        let mut crc = !0u32;
        for len in 0..=256 {
            let input = &bytes[offset..offset + len];
            let before = alloc::allocations();
            assert_eq!(crc32c(input), !crc);
            std::hint::black_box(BlockHash::of(input).unwrap());
            assert_eq!(alloc::allocations(), before);
            crc ^= u32::from(bytes[offset + len]);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0x82f6_3b78 & 0u32.wrapping_sub(crc & 1));
            }
        }
    }
}

#[test]
fn zstd_reuse_is_independent_across_frames_and_threads() {
    let raw: Vec<u8> = (0..16384).map(|i| (i % 251) as u8).collect();
    let expected = zstd::compress(&raw, 3).unwrap();
    std::thread::scope(|scope| {
        for level in [-1, 1, 5, 9] {
            let (raw, expected) = (&raw, &expected);
            scope.spawn(move || {
                for len in [0, 7, 1024, raw.len()] {
                    let frame = zstd::compress(&raw[..len], level).unwrap();
                    assert_eq!(
                        zstd::decompress(&frame[..frame.len() - 1], len as u32),
                        None
                    );
                    assert_eq!(zstd::decompress(&frame, len as u32).unwrap(), raw[..len]);
                    assert_eq!(zstd::compress(raw, 3).unwrap(), *expected);
                }
            });
        }
    });
}

#[test]
fn digests_match_their_published_vectors() {
    // RFC 3720, B.4.
    assert_eq!(crc32c(&[0; 32]), 0x8a91_36aa);
    assert_eq!(crc32c(&[0xff; 32]), 0x62a8_ab43);
    assert_eq!(crc32c(&(0..32).collect::<Vec<u8>>()), 0x46dd_794e);
    assert_eq!(crc32c(b"123456789"), 0xe306_9283);
    // FIPS 180-4's examples, by their first halves.
    let half = |message: &[u8]| BlockHash::of(message).unwrap().high;
    assert_eq!(half(b""), 0xe3b0_c442_98fc_1c14_9afb_f4c8_996f_b924);
    assert_eq!(half(b"abc"), 0xba78_16bf_8f01_cfea_4141_40de_5dae_2223);
    assert_eq!(
        half(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        0x248d_6a61_d206_38b8_e5c0_2693_0c3e_6039
    );
    assert_eq!(
        half(&vec![b'a'; 1_000_000]),
        0xcdc7_6e5c_9914_fb92_81a1_c7e2_84d7_3e67
    );
    let hash = BlockHash {
        high: u128::from_be_bytes(*b"0123456789abcdef"),
        low: u128::from_be_bytes(*b"ghijklmnopqrstuv"),
    };
    assert_eq!(
        BlockHash::from_bytes(b"0123456789abcdefghijklmnopqrstuv"),
        Some(hash)
    );
    assert_eq!(BlockHash::from_bytes(b"short"), None);
}

#[test]
fn zstd_gives_exactly_the_length_that_was_asked() {
    let raw = vec![7; 100_000];
    let stored = zstd::compress(&raw, 3).unwrap();
    assert!(stored.len() < 100);
    assert_eq!(zstd::decompress(&stored, 100_000), Some(raw));
    assert_eq!(zstd::decompress(&stored, 99_999), None);
    assert_eq!(zstd::decompress(&stored, 100_001), None);
    assert_eq!(zstd::decompress(&stored[..10], 100_000), None);
    // Even when an attacker asks for a very large destination, never allocate before checking its frame.
    for (frame, size) in [
        (&stored[..], 100_001),
        (&stored[..], 0x0400_0001),
        (&[][..], 8),
        (&b"not zstd"[..], 8),
        (&[0x28, 0xb5, 0x2f, 0xfd, 0, 0, 1, 0, 0][..], 8),
    ] {
        let before = alloc::allocations();
        assert_eq!(zstd::decompress(frame, size), None);
        assert_eq!(alloc::allocations(), before);
    }
}

#[test]
fn interpreter_cases_replay() {
    for line in CASES.lines() {
        let mut parts = line.split(' ');
        let (name, hex, answer) = (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        );
        let data: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        let got = match name {
            "golden_case" => golden_case(&data),
            "hostile_case" => hostile_case(&data),
            "page_case" => page_case(&data),
            _ => panic!("no case named {name}"),
        };
        assert_eq!(got.to_string(), answer, "{name} {hex}");
    }
    let hash = golden_block().unwrap().hash;
    assert_eq!(golden_case(&[]), (hash.high >> 64) as u64);
}

#[test]
fn footer_page_limits_remain_distinct_from_allocation_refusal() {
    // The first fixture has a page with zero items. Even u32::MAX pages of
    // u32::MAX bytes cannot overflow a u64 offset (proved by make_page_offsets).
    let bytes = hostile_layouts().remove(0);
    assert_eq!(
        Index::open(&bytes, bytes.len() as u64).err(),
        Some(BlockError::Limit)
    );
}

#[test]
fn raw_spans_are_mandatory_and_cannot_wrap() {
    let build = |written| {
        let mut meta = meta(Codec::Raw);
        meta.written = written;
        let mut builder = BlockBuilder::new(meta, 1);
        builder
            .push_series(gauge_at(Some(scope("a")), OverflowClass::Exact, "m"))
            .unwrap();
        builder.build()
    };
    for span in [
        None,
        Some(WriteSpan { first: 0, last: 2 }),
        Some(WriteSpan { first: 8, last: 7 }),
    ] {
        assert_eq!(build(span).err(), Some(BlockError::Invalid));
    }
    let span = WriteSpan {
        first: 1,
        last: u64::MAX,
    };
    let bytes = build(Some(span)).unwrap().seal().unwrap().bytes;
    assert_eq!(open_block(&bytes).unwrap().written(), Some(span));
    let mut footer = footer_of(&bytes);
    assert_eq!(&footer[..2], &[3, 1]);
    for first in [0, 2] {
        footer[1] = first;
        assert_eq!(
            open_block(&resealed(&bytes, &footer)).err(),
            Some(BlockError::Invalid)
        );
    }
}

#[test]
fn gauge_rollups_keep_nonmonotone_ordinals_and_zero_count_corrections() {
    let ordinals = [0, 1, u64::MAX, 1 << 63, 1, 0];
    let times: Vec<_> = (START..).take(ordinals.len()).collect();
    let zero = Finite::new(0.0).unwrap();
    let one = Finite::new(1.0).unwrap();
    for real in [false, true] {
        let (kind, values) = if real {
            let items = times
                .iter()
                .zip(ordinals)
                .map(|(&last_ts_ms, written)| RealRollup {
                    min: one,
                    max: one,
                    last: one,
                    sum: zero,
                    count: 0,
                    last_ts_ms,
                    written,
                })
                .collect();
            (SeriesKind::GaugeFloatRollup, Values::RealRollups(items))
        } else {
            let items = times
                .iter()
                .zip(ordinals)
                .map(|(&last_ts_ms, written)| IntRollup {
                    min: 1,
                    max: 1,
                    last: 1,
                    sum: 0,
                    count: 0,
                    last_ts_ms,
                    written,
                })
                .collect();
            (SeriesKind::GaugeIntRollup, Values::IntRollups(items))
        };
        let bytes = one_page(
            Chunk::new(kind, times.clone(), vec![], vec![], values, vec![], None).unwrap(),
        );
        let index = open_block(&bytes).unwrap();
        let chunks = all_chunks(&index, &bytes);
        for (i, expected) in ordinals.into_iter().enumerate() {
            let (written, count) = if real {
                let v = chunks[0].real_rollup(i).unwrap();
                (v.written, v.count)
            } else {
                let v = chunks[0].int_rollup(i).unwrap();
                (v.written, v.count)
            };
            assert_eq!((written, count), (expected, 0));
        }
    }
}

#[test]
fn block_writer_matches_block_builder_and_rejects_corrupt_inputs() {
    let mut builder = BlockBuilder::new(meta(Codec::Zstd), 2);
    let scopes = ["a/alpha", "m/mid", "z/zeta"];
    for (i, s) in scopes.iter().enumerate() {
        builder
            .push_event(Event {
                scope: scope(s),
                kind: "deploy".into(),
                ts_ms: START + 100 + i as u64,
                emitter: 7,
                run: 1,
                seq: i as u64 + 1,
                labels: vec![label("env", "prod", false)],
                fields: vec![("rev".into(), format!("r{i}"))],
            })
            .unwrap();
        let chunk = Chunk::new(
            SeriesKind::CounterInt,
            vec![START + 10 + i as u64, START + 20 + i as u64],
            vec![Some(START), Some(START)],
            vec![],
            Values::Integers(vec![5, 9]),
            vec![],
            None,
        )
        .unwrap();
        builder
            .push_series(Series {
                scope: Some(scope(s)),
                class: OverflowClass::Exact,
                metric: "requests".into(),
                labels: vec![label("env", "prod", false)],
                chunk,
            })
            .unwrap();
    }
    builder
        .push_quality(Some(scope("a/alpha")), DataQuality::CARDINALITY_SHED)
        .unwrap();
    let draft = builder.build().unwrap();
    let expected = seal(draft, Codec::Zstd);

    // Build the exact same block via streaming BlockWriter + SealedPage.
    let merged: Vec<String> = [
        "a/alpha", "deploy", "env", "m/mid", "prod", "requests", "rev", "z/zeta",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let id = |text: &str| merged.iter().position(|s| s == text).unwrap() as u32;

    let mut writer = BlockWriter::new(meta(Codec::Zstd), merged.clone(), 2).unwrap();
    for (i, s) in scopes.iter().enumerate() {
        writer
            .push_event_ids(
                EventKey {
                    scope: id(s),
                    kind: id("deploy"),
                    ts_ms: START + 100 + i as u64,
                    emitter: 7,
                    run: 1,
                    seq: i as u64 + 1,
                },
                vec![LabelId {
                    key: id("env"),
                    value: id("prod"),
                    is_folded: false,
                }],
                vec![Field {
                    key: id("rev"),
                    value: format!("r{i}"),
                }],
            )
            .unwrap();
        while writer.ready_count() > 0 {
            let (items, raw_len) = writer.ready_meta(0).unwrap();
            let stored = zstd::compress(writer.ready_page(0).unwrap(), 3).unwrap();
            writer
                .supply_sealed(SealedPage::new(items, raw_len, stored).unwrap())
                .unwrap();
        }
    }
    writer.finish_events().unwrap();
    while writer.ready_count() > 0 {
        let stored = zstd::compress(writer.ready_page(0).unwrap(), 3).unwrap();
        writer.supply_stored(stored).unwrap();
    }
    for (i, s) in scopes.iter().enumerate() {
        let chunk = Chunk::new(
            SeriesKind::CounterInt,
            vec![START + 10 + i as u64, START + 20 + i as u64],
            vec![Some(START), Some(START)],
            vec![],
            Values::Integers(vec![5, 9]),
            vec![],
            None,
        )
        .unwrap();
        writer
            .push_chunk_ids(
                ChunkKey {
                    scope: id(s),
                    class: OverflowClass::Exact,
                    metric: id("requests"),
                    labels: vec![LabelId {
                        key: id("env"),
                        value: id("prod"),
                        is_folded: false,
                    }],
                    kind: SeriesKind::CounterInt,
                    first_ms: START + 10 + i as u64,
                },
                chunk,
            )
            .unwrap();
        while writer.ready_count() > 0 {
            let (items, raw_len) = writer.ready_meta(0).unwrap();
            let stored = zstd::compress(writer.ready_page(0).unwrap(), 3).unwrap();
            writer
                .supply_sealed(SealedPage::new(items, raw_len, stored).unwrap())
                .unwrap();
        }
    }
    writer
        .push_quality_id(id("a/alpha"), DataQuality::CARDINALITY_SHED)
        .unwrap();
    writer.flush_tail().unwrap();
    while writer.ready_count() > 0 {
        let stored = zstd::compress(writer.ready_page(0).unwrap(), 3).unwrap();
        writer.supply_stored(stored).unwrap();
    }
    let (streamed, index) = writer
        .finish_streamed(1 << 20, 1 << 20)
        .unwrap()
        .expect("within budget");
    assert_eq!(streamed.hash, expected.hash);
    assert_eq!(streamed.bytes, expected.bytes);

    // verify_body and verify_pages_body match verify() on valid, truncated, and mutated blocks.
    index.verify_body(&streamed.bytes, streamed.hash).unwrap();
    assert_eq!(
        index.verify_body(&streamed.bytes[..streamed.bytes.len() - 1], streamed.hash),
        Err(BlockError::Invalid)
    );
    let mut bad_magic = streamed.bytes.clone();
    bad_magic[0] ^= 1;
    assert_eq!(
        index.verify_body(&bad_magic, streamed.hash),
        Err(BlockError::Unsupported)
    );
    let mut bad_page = streamed.bytes.clone();
    bad_page[8] ^= 0xff;
    assert_eq!(
        index.verify_body(&bad_page, streamed.hash),
        Err(BlockError::Checksum)
    );
    assert!(verify(&bad_page).is_err());

    // parse_chunks matches Index::chunks and rejects trailing/corrupt bytes.
    let granule = index.event_page_count();
    let stored = index.stored(granule, &streamed.bytes).unwrap();
    let raw = zstd::decompress(stored, index.page(granule).unwrap().raw_len).unwrap();
    let parsed = parse_chunks(&raw).unwrap();
    assert_eq!(parsed.len(), index.chunks(granule, &raw).unwrap().len());
    let mut bad_raw = raw.clone();
    bad_raw.push(0);
    assert_eq!(parse_chunks(&bad_raw).err(), Some(BlockError::Invalid));

    // Order violations and footer budget refusals are rejected.
    let mut bad = BlockWriter::new(meta(Codec::Zstd), merged.clone(), 4).unwrap();
    bad.push_chunk_ids(
        ChunkKey {
            scope: id("z/zeta"),
            class: OverflowClass::Exact,
            metric: id("requests"),
            labels: vec![],
            kind: SeriesKind::CounterInt,
            first_ms: START + 10,
        },
        Chunk::new(
            SeriesKind::CounterInt,
            vec![START + 10],
            vec![None],
            vec![],
            Values::Integers(vec![1]),
            vec![],
            None,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        bad.push_chunk_ids(
            ChunkKey {
                scope: id("a/alpha"),
                class: OverflowClass::Exact,
                metric: id("requests"),
                labels: vec![],
                kind: SeriesKind::CounterInt,
                first_ms: START + 10,
            },
            Chunk::new(
                SeriesKind::CounterInt,
                vec![START + 10],
                vec![None],
                vec![],
                Values::Integers(vec![1]),
                vec![],
                None,
            )
            .unwrap(),
        ),
        Err(BlockError::NonCanonical)
    );
    assert_eq!(
        bad.push_event_ids(
            EventKey {
                scope: id("a/alpha"),
                kind: id("deploy"),
                ts_ms: START + 10,
                emitter: 1,
                run: 1,
                seq: 1,
            },
            vec![],
            vec![],
        ),
        Err(BlockError::NonCanonical)
    );
    bad.flush_tail().unwrap();
    let stored = zstd::compress(bad.ready_page(0).unwrap(), 3).unwrap();
    bad.supply_stored(stored).unwrap();
    assert!(bad.finish_streamed(1, 1 << 20).unwrap().is_none());

    // OOM sweep over streaming BlockWriter.
    let is_refusal = |error: &BlockError| *error == BlockError::Allocation;
    alloc::sweep(
        "BlockWriter::new",
        || (),
        || merged.clone(),
        |_, strings| BlockWriter::new(meta(Codec::Zstd), strings, 2),
        is_refusal,
        |_, out| out.map(|w| w.ready_count()),
    );
}

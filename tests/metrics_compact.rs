//! Random histories of flushes, compacted and rolled up, against a scan of everything that was ever flushed.

use fuzz::Rng;
use metrics_compact::*;
use std::collections::{BTreeMap, BTreeSet};

#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

/// The start of an hour.
const START: u64 = 472_222 * HOUR;
const MINUTE: u64 = 60_000;
const HOUR: u64 = 3_600_000;

/// A value that depends on its place alone, so that a repeat says the same.
fn fixed(parts: &[u64]) -> u64 {
    parts
        .iter()
        .fold(7, |all, part| Rng::new(all ^ part.rotate_left(32)).next())
}

const KINDS: [SeriesKind; 8] = [
    SeriesKind::CounterInt,
    SeriesKind::CounterFloat,
    SeriesKind::CumulativeInt,
    SeriesKind::CumulativeFloat,
    SeriesKind::GaugeInt,
    SeriesKind::GaugeFloat,
    SeriesKind::Histogram,
    SeriesKind::CumulativeHistogram,
];
/// What the test calls a count of events.
const EVENTS: usize = 8;

/// A kind before it was rolled up.
fn kind_rank(kind: SeriesKind) -> usize {
    match kind {
        SeriesKind::GaugeIntRollup => 4,
        SeriesKind::GaugeFloatRollup => 5,
        SeriesKind::EventCount => EVENTS,
        _ => KINDS.iter().position(|it| *it == kind).unwrap(),
    }
}

/// Floats of the test are quarters, so that all sums are exact.
fn float(quarters: i64) -> f64 {
    quarters as f64 / 4.0
}

fn quarters(value: f64) -> i128 {
    assert_eq!((value * 4.0).fract(), 0.0);
    (value * 4.0) as i128
}

fn finite(value: i64) -> Finite {
    Finite::new(float(value)).expect("finite")
}

fn positive(value: u64) -> NonNegativeFinite {
    NonNegativeFinite::new(float(value as i64)).expect("finite and not negative")
}

/// Buckets by offset. The greatest offsets are the negative side's.
type Buckets = BTreeMap<i32, u64>;
const NEGATIVE: i32 = 1000;

fn histogram(zeros: u64, buckets: &Buckets, sum: i64) -> ExpHistogram {
    let side = |is_negative: bool| -> Vec<BucketRun> {
        buckets
            .iter()
            .filter(|it| (*it.0 >= NEGATIVE) == is_negative)
            .map(|(offset, count)| BucketRun {
                offset: offset % NEGATIVE,
                count: *count,
            })
            .collect()
    };
    ExpHistogram::from_runs(
        Scale::new(2).ok().unwrap(),
        BucketLimit::new(160).ok().unwrap(),
        positive(0),
        zeros,
        &side(false),
        &side(true),
        zeros + buckets.values().sum::<u64>(),
        finite(sum),
        None,
    )
    .ok()
    .expect("a histogram that agrees with itself")
}

/// What a series has at one time, or in one bucket.
#[derive(Clone, Debug, PartialEq)]
enum Cell {
    Count {
        sum: u128,
        resets: u64,
        start: Option<u64>,
    },
    Bins {
        zeros: u64,
        buckets: Buckets,
        sum: i128,
        resets: u64,
        start: Option<u64>,
    },
    Level(i128),
    Rollup {
        min: i128,
        max: i128,
        sum: i128,
        count: u64,
        last: i128,
        last_ts: u64,
        written: u64,
    },
}

impl Cell {
    fn add(&mut self, later: Cell) {
        *self = match (self.clone(), later) {
            (
                Cell::Count {
                    sum: a,
                    resets: r,
                    start: s,
                },
                Cell::Count { sum, resets, start },
            ) => Cell::Count {
                sum: a + sum,
                resets: r + resets,
                start: s.max(start),
            },
            (
                Cell::Bins {
                    zeros: z,
                    buckets: mut all,
                    sum: a,
                    resets: r,
                    start: s,
                },
                Cell::Bins {
                    zeros,
                    buckets,
                    sum,
                    resets,
                    start,
                },
            ) => {
                for (offset, count) in buckets {
                    *all.entry(offset).or_default() += count;
                }
                Cell::Bins {
                    zeros: z + zeros,
                    buckets: all,
                    sum: a + sum,
                    resets: r + resets,
                    start: s.max(start),
                }
            }
            (Cell::Level(_), Cell::Level(it)) => Cell::Level(it),
            (
                Cell::Rollup {
                    min: a,
                    max: b,
                    sum: c,
                    count: d,
                    last: e,
                    last_ts: f,
                    written: g,
                },
                Cell::Rollup {
                    min,
                    max,
                    sum,
                    count,
                    last,
                    last_ts,
                    written,
                },
            ) => {
                let (last_ts, written, last) = (f, g, e).max((last_ts, written, last));
                Cell::Rollup {
                    min: a.min(min),
                    max: b.max(max),
                    sum: c + sum,
                    count: d + count,
                    last,
                    last_ts,
                    written,
                }
            }
            (one, two) => panic!("{one:?} and {two:?} don't add up"),
        }
    }
}

type Labels = BTreeSet<(String, String, bool)>;
/// Scope, metric, labels and kind.
type Name = (String, String, Labels, usize);
/// Scope, emitter, run and sequence number.
type Identity = (String, u64, u128, u64);
/// Kind, time, labels and payload.
type Happening = (String, u64, Labels, Vec<(String, String)>);

/// All that blocks say, free of how they say it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Facts {
    cells: BTreeMap<(Name, u64), Cell>,
    events: BTreeMap<Identity, Happening>,
    ends: BTreeMap<Name, BTreeSet<u64>>,
    /// The time and the start of a series' newest total, and how much it is.
    latest: BTreeMap<Name, (u64, Option<u64>, i128)>,
    qualities: BTreeMap<String, u8>,
}

impl Facts {
    fn add(&mut self, more: &Facts) {
        for (key, cell) in &more.cells {
            match self.cells.get_mut(key) {
                Some(old) => old.add(cell.clone()),
                None => {
                    self.cells.insert(key.clone(), cell.clone());
                }
            }
        }
        for (key, it) in &more.events {
            self.events.entry(key.clone()).or_insert_with(|| it.clone());
        }
        for (key, it) in &more.ends {
            self.ends.entry(key.clone()).or_default().extend(it);
        }
        for (key, it) in &more.latest {
            let newest = self.latest.entry(key.clone()).or_insert(*it);
            *newest = (*newest).max(*it);
        }
        for (key, it) in &more.qualities {
            *self.qualities.entry(key.clone()).or_default() |= it;
        }
    }

    /// The scan that a rollup has to agree with.
    fn rolled(&self, width: u64, flushes: &[Flush]) -> Facts {
        let writes: BTreeMap<_, _> = flushes
            .iter()
            .flat_map(|f| f.facts.cells.keys().map(move |key| (key, f.ordinal)))
            .collect();
        let mut out = Facts {
            ends: self.ends.clone(),
            latest: self.latest.clone(),
            qualities: self.qualities.clone(),
            ..Facts::default()
        };
        let mut put = |name: &Name, ts: u64, cell: Cell| match out
            .cells
            .entry((name.clone(), ts / width * width + width - 1))
        {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(cell);
            }
            std::collections::btree_map::Entry::Occupied(mut slot) => slot.get_mut().add(cell),
        };
        for ((name, ts), cell) in &self.cells {
            let cell = match cell {
                Cell::Level(it) => Cell::Rollup {
                    min: *it,
                    max: *it,
                    sum: *it,
                    count: 1,
                    last: *it,
                    last_ts: *ts,
                    written: writes[&(name.clone(), *ts)],
                },
                other => other.clone(),
            };
            put(name, *ts, cell);
        }
        for ((scope, ..), (kind, ts, labels, _)) in &self.events {
            let name = (scope.clone(), kind.clone(), labels.clone(), EVENTS);
            put(
                &name,
                *ts,
                Cell::Count {
                    sum: 1,
                    resets: 0,
                    start: None,
                },
            );
        }
        out
    }
}

/// One flush: where it came from, and what it had.
#[derive(Clone)]
struct Flush {
    ordinal: u64,
    /// The ring's epoch and its first and last cursor, or a batch.
    source: Result<(u128, u64, u64), BlockHash>,
    start_ms: u64,
    end_ms: u64,
    facts: Facts,
}

const SCOPES: [&str; 5] = ["", "a", "a/b", "b", "b-c"];
const REGIONS: [&str; 3] = ["eu", "us", "__other__"];

fn label_set(rng: &mut Rng) -> Labels {
    let mut labels = Labels::new();
    if rng.one_in(2) {
        labels.insert((
            "region".into(),
            rng.pick(&REGIONS).to_string(),
            rng.one_in(2),
        ));
    }
    if rng.one_in(3) {
        labels.insert(("host".into(), "h".into(), false));
    }
    labels
}

struct Ring {
    epoch: u128,
    cursor: u64,
    run: u128,
    seq: u64,
}

impl Ring {
    fn new(rng: &mut Rng) -> Ring {
        Ring {
            epoch: u128::from(rng.next()) << 64 | u128::from(rng.next()),
            cursor: 1,
            run: u128::from(rng.next()) << 50,
            seq: 1,
        }
    }
}

struct History {
    rng: Rng,
    rings: Vec<Ring>,
    names: Vec<Name>,
    now: u64,
    flushes: Vec<Flush>,
    /// Whether gauges and events may come again under other cursors.
    repeats: bool,
}

impl History {
    fn new(seed: u64) -> History {
        let mut rng = Rng::new(seed);
        let rings = (0..2).map(|_| Ring::new(&mut rng)).collect();
        // A gauge's value goes by its place in this list, so no name may come twice.
        let names: BTreeSet<Name> = (0..10)
            .map(|_| {
                let labels = label_set(&mut rng);
                (
                    rng.pick(&SCOPES).to_string(),
                    format!("m{}", rng.below(2)),
                    labels,
                    rng.below(8) as usize,
                )
            })
            .collect();
        let names = names.into_iter().collect();
        History {
            rng,
            rings,
            names,
            now: START,
            flushes: vec![],
            repeats: true,
        }
    }

    fn cell(&mut self, name: &Name, at: usize, ts: u64) -> Cell {
        let rng = &mut self.rng;
        let is_cumulative = [2, 3, 7].contains(&name.3);
        let resets = if is_cumulative && rng.one_in(6) { 1 } else { 0 };
        let start = if rng.one_in(4) {
            None
        } else {
            Some(ts - rng.below(90_000))
        };
        match name.3 {
            4 | 5 => Cell::Level(i128::from(fixed(&[at as u64, ts]) % 2000) - 1000),
            6 | 7 => {
                let mut buckets = Buckets::new();
                for _ in 0..rng.below(4) {
                    let side = if rng.one_in(3) { NEGATIVE } else { 0 };
                    buckets.insert(side + rng.below(20) as i32, 1 + rng.below(9));
                }
                let zeros = rng.below(3);
                let is_empty = zeros == 0 && buckets.is_empty();
                let sum = if is_empty {
                    0
                } else {
                    i128::from(rng.below(400))
                };
                Cell::Bins {
                    zeros,
                    buckets,
                    sum,
                    resets,
                    start,
                }
            }
            // A cumulative source that repeats itself adds nothing.
            _ => Cell::Count {
                sum: if rng.one_in(4) {
                    0
                } else {
                    rng.below(1000).into()
                },
                resets,
                start,
            },
        }
    }

    fn flush(&mut self) -> Flush {
        if self.rng.one_in(8) {
            let at = self.rng.below(2) as usize;
            self.rings[at] = Ring::new(&mut self.rng);
        }
        self.now += self.rng.below(6 * MINUTE);
        // Some come out of order.
        let late = if self.rng.one_in(4) {
            self.rng.below(self.now - START + 1)
        } else {
            0
        };
        let start_ms = (self.now - late) / 1000 * 1000;
        let end_ms = start_ms + 30_000;
        let mut facts = Facts::default();
        for at in 0..self.names.len() {
            if self.rng.one_in(2) {
                continue;
            }
            let name = self.names[at].clone();
            for step in 0..30 {
                if self.rng.one_in(3) {
                    let ts = start_ms + step * 1000;
                    let cell = self.cell(&name, at, ts);
                    facts.cells.insert((name.clone(), ts), cell);
                }
            }
            let is_cumulative = [2, 3, 7].contains(&name.3);
            let has_some = facts.cells.keys().any(|key| key.0 == name);
            if is_cumulative && has_some && self.rng.one_in(2) {
                let ts = start_ms + self.rng.below(30_000);
                let start = if self.rng.one_in(4) {
                    None
                } else {
                    Some(ts - self.rng.below(100))
                };
                facts.latest.insert(
                    name.clone(),
                    (ts, start, 1 + i128::from(self.rng.below(1 << 20))),
                );
            }
            if self.rng.one_in(8) {
                facts
                    .ends
                    .insert(name, BTreeSet::from([start_ms + self.rng.below(30_000)]));
            }
        }
        let at = self.rng.below(2) as usize;
        let mut burst = start_ms;
        for _ in 0..self.rng.below(12) {
            if self.rng.one_in(3) {
                burst = start_ms + self.rng.below(30_000);
            }
            let ring = &mut self.rings[at];
            let identity = ("a/b".to_string(), at as u64, ring.run, ring.seq);
            ring.seq += 1;
            let kind = format!("session.{}", self.rng.below(2));
            let labels = label_set(&mut self.rng);
            facts.events.insert(
                identity,
                (
                    kind,
                    burst,
                    labels,
                    vec![("why".into(), format!("{burst}"))],
                ),
            );
        }
        // A source that lost an answer sends gauges and events again, under other cursors.
        if self.repeats && self.rng.one_in(3) && !self.flushes.is_empty() {
            let old = self.rng.pick(&self.flushes).facts.clone();
            for (key, cell) in &old.cells {
                if matches!(cell, Cell::Level(_)) && self.rng.one_in(2) {
                    facts.cells.insert(key.clone(), cell.clone());
                }
            }
            for (key, it) in &old.events {
                if self.rng.one_in(2) {
                    facts.events.insert(key.clone(), it.clone());
                }
            }
        }
        if !self.repeats {
            // Late flushes may have a time of another by chance.
            facts.cells.retain(|key, cell| {
                let is_new = self
                    .flushes
                    .iter()
                    .all(|it| !it.facts.cells.contains_key(key));
                is_new || !matches!(cell, Cell::Level(_))
            });
        }
        if self.rng.one_in(6) {
            facts
                .qualities
                .insert(self.rng.pick(&SCOPES).to_string(), 1 << self.rng.below(5));
        }
        let source = if self.rng.one_in(8) {
            Err(BlockHash {
                high: self.rng.next().into(),
                low: self.rng.next().into(),
            })
        } else {
            let ring = &mut self.rings[at];
            // A gap is what another block has, or what was lost.
            let first = ring.cursor + if self.rng.one_in(4) { 5 } else { 0 };
            ring.cursor = first + 1 + self.rng.below(20);
            Ok((ring.epoch, first, ring.cursor - 1))
        };
        let times = facts
            .cells
            .keys()
            .map(|it| it.1)
            .chain(facts.events.values().map(|it| it.1));
        let (from, to) = times.fold((start_ms, end_ms), |(a, b), ts| (a.min(ts), b.max(ts + 1)));
        let flush = Flush {
            ordinal: self.flushes.len() as u64 + 1,
            source,
            start_ms: from,
            end_ms: to,
            facts,
        };
        self.flushes.push(flush.clone());
        flush
    }
}

/// A scope, or the root for the empty text that a footer has for it.
fn scope_or_root(text: &str) -> Option<Scope> {
    (!text.is_empty()).then(|| Scope::parse(text).unwrap())
}

fn labels(set: &Labels) -> Vec<Label> {
    set.iter()
        .map(|(key, value, is_folded)| Label {
            key: key.clone(),
            value: value.clone(),
            is_folded: *is_folded,
        })
        .collect()
}

fn total(kind: SeriesKind, size: i128) -> Total {
    match kind {
        SeriesKind::CumulativeInt => Total::Integer(size as u64),
        SeriesKind::CumulativeFloat => Total::Float(positive(size as u64)),
        _ => Total::Histogram(
            StoredHistogram::of(&histogram(size as u64, &Buckets::new(), 0)).unwrap(),
        ),
    }
}

/// The columns of one series.
fn chunk(facts: &Facts, name: &Name) -> Chunk {
    let kind = KINDS[name.3];
    let cells: Vec<(u64, &Cell)> = facts
        .cells
        .iter()
        .filter(|it| it.0.0 == *name)
        .map(|it| (it.0.1, it.1))
        .collect();
    let mut starts = vec![];
    let mut resets = vec![];
    let (mut integers, mut signed, mut histograms) = (vec![], vec![], vec![]);
    for (_, cell) in &cells {
        match cell {
            Cell::Count {
                sum,
                resets: count,
                start,
            } => {
                integers.push(*sum as u64);
                resets.push(*count);
                starts.push(*start);
            }
            Cell::Bins {
                zeros,
                buckets,
                sum,
                resets: count,
                start,
            } => {
                histograms
                    .push(StoredHistogram::of(&histogram(*zeros, buckets, *sum as i64)).unwrap());
                resets.push(*count);
                starts.push(*start);
            }
            Cell::Level(it) => signed.push(*it as i64),
            Cell::Rollup { .. } => unreachable!("a flush is raw"),
        }
    }
    if resets.iter().all(|it| *it == 0) {
        resets.clear();
    }
    let values = match name.3 {
        0 | 2 => Values::Integers(integers),
        1 | 3 => Values::positives(integers.into_iter().map(positive).collect()).unwrap(),
        4 => Values::Signed(signed),
        5 => Values::reals(signed.into_iter().map(finite).collect()).unwrap(),
        _ => Values::Histograms(histograms),
    };
    let ends = facts
        .ends
        .get(name)
        .map(|it| it.iter().copied().collect())
        .unwrap_or_default();
    let latest = facts
        .latest
        .get(name)
        .map(|(ts_ms, start_ms, size)| Latest {
            total: total(kind, *size),
            start_ms: *start_ms,
            ts_ms: *ts_ms,
        });
    Chunk::new(
        kind,
        cells.iter().map(|it| it.0).collect(),
        starts,
        resets,
        values,
        ends,
        latest,
    )
    .unwrap()
}

fn seal(flush: &Flush, page_items: u32) -> Block {
    let facts = &flush.facts;
    let mut meta = Meta {
        resolution: Resolution::Raw,
        written: Some(WriteSpan {
            first: flush.ordinal,
            last: flush.ordinal,
        }),
        codec: Codec::Raw,
        range: TimeRange::closed(flush.start_ms, flush.end_ms).unwrap(),
        cursor_spans: vec![],
        import_batch_hashes: vec![],
        replaces: vec![],
    };
    match flush.source {
        Ok((ring_epoch, min_cursor, max_cursor)) => meta.cursor_spans.push(CursorSpan {
            ring_epoch,
            min_cursor,
            max_cursor,
        }),
        Err(hash) => meta.import_batch_hashes.push(hash),
    }
    let mut builder = BlockBuilder::new(meta, page_items);
    let names: BTreeSet<&Name> = facts
        .cells
        .keys()
        .map(|it| &it.0)
        .chain(facts.ends.keys())
        .collect();
    for name in names {
        let series = Series {
            scope: scope_or_root(&name.0),
            // The root has only what overflowed.
            class: match name.0.is_empty() {
                true => OverflowClass::OverflowDetail,
                false => OverflowClass::Exact,
            },
            metric: name.1.clone(),
            labels: labels(&name.2),
            chunk: chunk(facts, name),
        };
        builder.push_series(series).unwrap();
    }
    for ((scope, emitter, run, seq), (kind, ts_ms, names, fields)) in &facts.events {
        let event = Event {
            scope: Scope::parse(scope).unwrap(),
            kind: kind.clone(),
            ts_ms: *ts_ms,
            emitter: *emitter,
            run: *run,
            seq: *seq,
            labels: labels(names),
            fields: fields.clone(),
        };
        builder.push_event(event).unwrap();
    }
    for (scope, bits) in &facts.qualities {
        builder
            .push_quality(scope_or_root(scope), DataQuality::from_bits(*bits).unwrap())
            .unwrap();
    }
    builder.build().unwrap().seal().unwrap()
}

fn open(block: &[u8]) -> Index {
    Index::open(block, block.len() as u64).unwrap()
}

fn page(index: &Index, at: usize, block: &[u8]) -> Vec<u8> {
    index.stored(at, block).unwrap().to_vec()
}

/// Reads a block item by item. Two samples of one series and time would be a defect of their own.
fn read(block: &[u8], most_samples: usize) -> Facts {
    let index = open(block);
    let text = |id| index.text(id).unwrap().to_string();
    let mut facts = Facts::default();
    let mut at = 0;
    for number in index.event_page_count()..index.page_count() {
        for chunk in index.chunks(number, &page(&index, number, block)).unwrap() {
            let info = index.chunk_info(at).unwrap();
            let is_root = index.text(info.scope) == Some("");
            assert_eq!(info.class != OverflowClass::Exact, is_root);
            let names = (0..info.labels)
                .map(|it| index.chunk_label(at, it).unwrap())
                .map(|it| (text(it.key), text(it.value), it.is_folded))
                .collect();
            let name = (
                text(info.scope),
                text(info.metric),
                names,
                kind_rank(info.kind),
            );
            at += 1;
            assert!(chunk.timestamps().len() <= most_samples);
            for (at, ts) in chunk.timestamps().iter().enumerate() {
                let (resets, start) = (
                    chunk.reset_count(at).unwrap(),
                    if info.kind.is_gauge() {
                        None
                    } else {
                        chunk.start_ms(at)
                    },
                );
                let cell = match info.kind {
                    SeriesKind::CounterInt | SeriesKind::CumulativeInt | SeriesKind::EventCount => {
                        Cell::Count {
                            sum: chunk.integer(at).unwrap().into(),
                            resets,
                            start,
                        }
                    }
                    SeriesKind::CounterFloat | SeriesKind::CumulativeFloat => Cell::Count {
                        sum: quarters(chunk.real(at).unwrap().get()) as u128,
                        resets,
                        start,
                    },
                    SeriesKind::GaugeInt => Cell::Level(chunk.signed(at).unwrap().into()),
                    SeriesKind::GaugeFloat => Cell::Level(quarters(chunk.real(at).unwrap().get())),
                    SeriesKind::GaugeIntRollup => {
                        let it = chunk.int_rollup(at).unwrap();
                        Cell::Rollup {
                            min: it.min.into(),
                            max: it.max.into(),
                            sum: it.sum,
                            count: it.count,
                            last: it.last.into(),
                            last_ts: it.last_ts_ms,
                            written: it.written,
                        }
                    }
                    SeriesKind::GaugeFloatRollup => {
                        let it = chunk.real_rollup(at).unwrap();
                        let [min, max, sum, last] =
                            [it.min, it.max, it.sum, it.last].map(|it| quarters(it.get()));
                        Cell::Rollup {
                            min,
                            max,
                            sum,
                            count: it.count,
                            last,
                            last_ts: it.last_ts_ms,
                            written: it.written,
                        }
                    }
                    SeriesKind::Histogram | SeriesKind::CumulativeHistogram => {
                        let it = chunk.histogram(at).unwrap().unwrap();
                        assert_eq!(it.scale().get(), 2);
                        let positive = (0..it.positive_len())
                            .map(|at| it.positive_run(at).unwrap())
                            .map(|run| (run.offset, run.count));
                        let negative = (0..it.negative_len())
                            .map(|at| it.negative_run(at).unwrap())
                            .map(|run| (NEGATIVE + run.offset, run.count));
                        let buckets = positive.chain(negative).collect();
                        Cell::Bins {
                            zeros: it.zero_count(),
                            buckets,
                            sum: quarters(it.sum().get()),
                            resets,
                            start,
                        }
                    }
                };
                assert_eq!(facts.cells.insert((name.clone(), *ts), cell), None);
            }
            if let Some((start_ms, ts_ms)) = chunk.latest_ms() {
                let size = match info.kind {
                    SeriesKind::CumulativeInt => chunk.latest_integer().unwrap().into(),
                    SeriesKind::CumulativeFloat => quarters(chunk.latest_real().unwrap().get()),
                    _ => chunk.latest_histogram().unwrap().unwrap().count().into(),
                };
                assert_eq!(
                    facts.latest.insert(name.clone(), (ts_ms, start_ms, size)),
                    None
                );
            }
            if !chunk.ends().is_empty() {
                facts.ends.entry(name).or_default().extend(chunk.ends());
            }
        }
    }
    for number in 0..index.event_page_count() {
        let events = index.events(number, &page(&index, number, block)).unwrap();
        for at in 0..events.len() {
            let key = events.key(at).unwrap();
            let names = events
                .labels(at)
                .unwrap()
                .iter()
                .map(|it| (text(it.key), text(it.value), it.is_folded))
                .collect();
            let fields = (0..)
                .map_while(|it| events.field(at, it))
                .map(|(key, value)| (text(key), value.to_string()))
                .collect();
            let old = facts.events.insert(
                (text(key.scope), key.emitter, key.run, key.seq),
                (text(key.kind), key.ts_ms, names, fields),
            );
            assert_eq!(old, None);
        }
    }
    facts.qualities = (0..)
        .map_while(|at| index.quality(at))
        .map(|(scope, it)| (text(scope), it.bits()))
        .collect();
    facts
}

/// The cursors of a block one by one. A batch has an epoch that no ring of the test has.
fn cursors(block: &[u8]) -> BTreeSet<(u128, u128, u64)> {
    let index = open(block);
    let spans = (0..).map_while(|at| index.cursor_span(at));
    let imports = (0..).map_while(|at| index.import_batch_hash(at));
    spans
        .flat_map(|it| {
            (it.min_cursor..=it.max_cursor).map(move |cursor| (0, it.ring_epoch, cursor))
        })
        .chain(imports.map(|it| (1 + it.high, it.low, 0)))
        .collect()
}

const MOST_SAMPLES: u32 = 7;

/// Stored blocks. A listing is in order of hash, which says nothing of age.
#[derive(Default)]
struct Store {
    blocks: BTreeMap<(u128, u128), Vec<u8>>,
}

impl Store {
    fn put(&mut self, block: Block) {
        self.blocks
            .insert((block.hash.high, block.hash.low), block.bytes);
    }

    fn listing(&self) -> Vec<BlockInfo> {
        self.blocks
            .iter()
            .map(|((high, low), bytes)| {
                BlockInfo::of(
                    &open(bytes),
                    BlockHash {
                        high: *high,
                        low: *low,
                    },
                    bytes.len() as u64,
                )
                .unwrap()
            })
            .collect()
    }

    fn catalog(&self) -> Catalog {
        Catalog::new(self.listing()).unwrap()
    }

    fn get(&self, hash: BlockHash) -> &Vec<u8> {
        &self.blocks[&(hash.high, hash.low)]
    }

    /// The blocks that a job reads, in its order.
    fn read_by(&self, catalog: &Catalog, job: &Job) -> Vec<&Vec<u8>> {
        let hashes = job.blocks().iter().map(|at| catalog.hash(*at).unwrap());
        hashes.map(|hash| self.get(hash)).collect()
    }

    /// Runs a job as storage would.
    fn run(&self, catalog: &Catalog, task: &Task) -> Result<Option<Block>, CompactError> {
        let job = catalog.job(task)?;
        let blocks = self.read_by(catalog, &job);
        let shape = Shape::new(Codec::Raw, 20, MOST_SAMPLES).unwrap();
        let mut merger = Merger::new(job, blocks.iter().map(|it| open(it)).collect(), shape)?;
        let mut asked = BTreeSet::new();
        while let Some((input, at)) = merger.wants() {
            assert!(asked.insert((input, at)), "a page is read once");
            merger.supply(&page(&open(blocks[input]), at, blocks[input]))?;
        }
        Ok(merger.finish()?.map(|draft| draft.seal().unwrap()))
    }

    /// Runs a merge or a rollup, and leaves what it replaces if the process crashes before it deletes.
    fn compact(&mut self, catalog: &Catalog, task: &Task, crashes: bool) {
        let Some(block) = self.run(catalog, task).unwrap() else {
            return;
        };
        let index = open(&block.bytes);
        let inputs: Vec<BlockHash> = task
            .inputs
            .iter()
            .map(|at| catalog.hash(*at).unwrap())
            .collect();
        let replaced: Vec<BlockHash> = (0..).map_while(|at| index.replaced(at)).collect();
        let had: BTreeSet<_> = inputs
            .iter()
            .flat_map(|it| cursors(self.get(*it)))
            .collect();
        let has = cursors(&block.bytes);
        if task.output == open(self.get(inputs[0])).resolution() {
            assert!(inputs.iter().all(|it| replaced.contains(it)));
            assert_eq!(has, had, "the exact union, with no gap filled");
        } else {
            assert_eq!(replaced, vec![], "a rollup supersedes no block");
            assert!(has.is_subset(&had));
        }
        self.put(block);
        if !crashes {
            for hash in replaced {
                self.blocks.remove(&(hash.high, hash.low));
            }
        }
    }

    /// One round of what a server does.
    fn maintain(&mut self, rng: &mut Rng, now: u64) -> bool {
        let limits =
            Limits::new(2 + rng.below(3) as u32, 5 + rng.below(4) as u32, 1 << 20).unwrap();
        let mut is_busy = false;
        for output in [Resolution::OneMinute, Resolution::OneHour] {
            let catalog = self.catalog();
            if let Some(task) = catalog.plan_rollup(&limits, output, now).unwrap() {
                self.compact(&catalog, &task, false);
                is_busy = true;
            }
        }
        let catalog = self.catalog();
        for task in catalog.plan_merges(&limits).unwrap() {
            catalog.job(&task).unwrap();
            // One of the tasks may have failed.
            if !rng.one_in(8) {
                self.compact(&catalog, &task, rng.one_in(3));
            }
            is_busy = true;
        }
        is_busy
    }

    /// What a reader of a tier finds: all blocks that no visible one replaces, and of blocks with the same sources one.
    fn facts(&self, tier: Resolution) -> Facts {
        let indexes: Vec<(&(u128, u128), &Vec<u8>, Index)> = self
            .blocks
            .iter()
            .map(|(hash, bytes)| (hash, bytes, open(bytes)))
            .collect();
        let replaced: BTreeSet<_> = indexes
            .iter()
            .flat_map(|it| (0..).map_while(|at| it.2.replaced(at)))
            .map(|it| (it.high, it.low))
            .collect();
        let mut live: Vec<_> = indexes
            .iter()
            .filter(|it| it.2.resolution() == tier && !replaced.contains(it.0))
            .map(|it| (cursors(it.1), it.1))
            .collect();
        live.sort_by_key(|it| std::cmp::Reverse(it.0.len()));
        let mut taken = BTreeSet::new();
        let mut facts = Facts::default();
        for (has, bytes) in live {
            if has.is_subset(&taken) {
                assert_eq!(tier, Resolution::Raw, "no rollup has a source twice");
                continue;
            }
            assert!(has.is_disjoint(&taken));
            taken.extend(has);
            facts.add(&read(bytes, usize::MAX));
        }
        facts
    }
}

/// The scan of every flush, each once.
fn truth(flushes: &[Flush]) -> Facts {
    let mut facts = Facts::default();
    for flush in flushes {
        facts.add(&flush.facts);
    }
    facts
}

fn simulated(seed: u64) -> (Store, History) {
    let mut history = History::new(seed);
    let mut store = Store::default();
    for _ in 0..12 + seed % 30 {
        let flush = history.flush();
        store.put(seal(&flush, 20));
        if history.rng.one_in(5) {
            // The answer to a flush was lost, and it came again as other bytes.
            let again = history.rng.pick(&history.flushes).clone();
            store.put(seal(&again, 1));
        }
        if history.rng.one_in(2) {
            let now = history.now;
            store.maintain(&mut history.rng, now);
        }
    }
    (store, history)
}

fn compare(found: &Facts, wanted: &Facts, what: &str) {
    for (key, cell) in &wanted.cells {
        assert_eq!(found.cells.get(key), Some(cell), "{what}: {key:?}");
    }
    assert_eq!(found, wanted, "{what}");
}

fn every_tier_agrees(seeds: std::ops::Range<u64>) {
    for seed in seeds {
        let (mut store, mut history) = simulated(seed);
        let truth = truth(&history.flushes);
        compare(
            &store.facts(Resolution::Raw),
            &truth,
            &format!("seed {seed}, raw"),
        );
        let mut rounds = 0;
        while store.maintain(&mut history.rng, u64::MAX) && rounds < 60 {
            rounds += 1;
        }
        compare(
            &store.facts(Resolution::Raw),
            &truth,
            &format!("seed {seed}, raw at the end"),
        );
        compare(
            &store.facts(Resolution::OneMinute),
            &truth.rolled(MINUTE, &history.flushes),
            &format!("seed {seed}, minutes"),
        );
        compare(
            &store.facts(Resolution::OneHour),
            &truth.rolled(HOUR, &history.flushes),
            &format!("seed {seed}, hours"),
        );
    }
}

#[test]
fn every_tier_agrees_with_a_scan_0() {
    every_tier_agrees(0..40);
}

#[test]
fn every_tier_agrees_with_a_scan_1() {
    every_tier_agrees(40..80);
}

#[test]
fn every_tier_agrees_with_a_scan_2() {
    every_tier_agrees(80..120);
}

#[test]
fn every_tier_agrees_with_a_scan_3() {
    every_tier_agrees(120..160);
}

const REQUESTS: usize = 2;
const DEPTH: usize = 4;

fn name(scope: &str, kind: usize) -> Name {
    (scope.into(), "m".into(), Labels::new(), kind)
}

fn count(sum: u128) -> Cell {
    Cell::Count {
        sum,
        resets: 0,
        start: None,
    }
}

fn ring(epoch: u128, first: u64, last: u64) -> Flush {
    Flush {
        ordinal: first.max(1),
        source: Ok((epoch, first, last)),
        start_ms: START,
        end_ms: START + MINUTE,
        facts: Facts::default(),
    }
}

impl Flush {
    fn cell(mut self, scope: &str, kind: usize, at: u64, cell: Cell) -> Flush {
        self.facts
            .cells
            .insert((name(scope, kind), START + at), cell);
        self
    }

    fn event(mut self, run: u128, seq: u64, at: u64) -> Flush {
        self.facts.events.insert(
            ("a".into(), 1, run, seq),
            ("end".into(), START + at, Labels::new(), vec![]),
        );
        self
    }
}

/// Runs one task on all blocks.
fn job(output: Resolution, flushes: &[Flush]) -> Result<Option<Block>, CompactError> {
    let mut store = Store::default();
    let hashes: Vec<BlockHash> = flushes
        .iter()
        .map(|flush| {
            let block = seal(flush, 20);
            let hash = block.hash;
            store.put(block);
            hash
        })
        .collect();
    let catalog = store.catalog();
    let inputs = hashes
        .iter()
        .map(|hash| {
            (0..catalog.len())
                .find(|at| catalog.hash(*at) == Some(*hash))
                .unwrap()
        })
        .collect();
    store.run(&catalog, &Task { output, inputs })
}

fn merged(output: Resolution, flushes: &[Flush]) -> Facts {
    read(
        &job(output, flushes).unwrap().unwrap().bytes,
        MOST_SAMPLES as usize,
    )
}

fn spans(block: &Block) -> Vec<(u128, u64, u64)> {
    let index = open(&block.bytes);
    (0..)
        .map_while(|at| index.cursor_span(at))
        .map(|it| (it.ring_epoch, it.min_cursor, it.max_cursor))
        .collect()
}

#[test]
fn a_restart_counts_again_from_cursor_one() {
    let mut flushes = [ring(8, 1, 10), ring(3, 1, 10), ring(8, 1, 10)]
        .map(|it| it.cell("a", REQUESTS, 5, count(7)));
    flushes[1].ordinal = 2;
    let block = job(Resolution::Raw, &flushes[..2]).unwrap().unwrap();
    assert_eq!(spans(&block), [(3, 1, 10), (8, 1, 10)]);
    assert_eq!(
        read(&block.bytes, 7).cells[&(name("a", REQUESTS), START + 5)],
        count(14)
    );
}

#[test]
fn a_gap_is_kept_for_what_fills_it() {
    let flush = |first, last| {
        let mut f = ring(8, first, last).cell("a", REQUESTS, first, count(first.into()));
        f.ordinal = last;
        f
    };
    let apart = job(Resolution::Raw, &[flush(1, 10), flush(21, 30)])
        .unwrap()
        .unwrap();
    assert_eq!(spans(&apart), [(8, 1, 10), (8, 21, 30)]);
    let whole = job(
        Resolution::Raw,
        &[flush(1, 10), flush(21, 30), flush(11, 20)],
    )
    .unwrap()
    .unwrap();
    assert_eq!(spans(&whole), [(8, 1, 30)]);
    assert_eq!(read(&whole.bytes, 7).cells.len(), 3);
    // Whose samples the shared cursors brought can't be told.
    assert_eq!(
        job(Resolution::Raw, &[flush(1, 10), flush(5, 15)]).err(),
        Some(CompactError::Partial)
    );
    // One that has all of another stands for both.
    assert_eq!(
        spans(
            &job(Resolution::Raw, &[flush(1, 10), flush(1, 15)])
                .unwrap()
                .unwrap()
        ),
        [(8, 1, 15)]
    );
}

#[test]
fn a_retry_in_the_same_millisecond_adds_nothing() {
    for order in [[0, 1], [1, 0]] {
        let mut flushes = [ring(8, 1, 1), ring(8, 2, 2)];
        flushes[0] = flushes[0].clone().cell("a", REQUESTS, 5, count(1000));
        flushes[1] = flushes[1].clone().cell("a", REQUESTS, 5, count(0));
        for (flush, total) in flushes.iter_mut().zip([
            (START + 5, Some(START), 1000),
            (START + 5, Some(START + 1), 40),
        ]) {
            flush.facts.latest.insert(name("a", REQUESTS), total);
        }
        for tier in [Resolution::Raw, Resolution::OneMinute] {
            let facts = merged(tier, &order.map(|at| flushes[at].clone()));
            assert_eq!(facts.cells.into_values().collect::<Vec<_>>(), [count(1000)]);
            assert_eq!(
                facts.latest[&name("a", REQUESTS)],
                (START + 5, Some(START + 1), 40),
                "the source that started last"
            );
        }
    }
}

#[test]
fn a_burst_and_a_restarted_emitter_keep_every_event() {
    let burst = (1..=9).fold(ring(8, 1, 9), |it, seq| it.event(1, seq, 5));
    let mut restarted = ring(9, 1, 2).event(2, 1, 5).event(2, 2, 5);
    restarted.ordinal = 2;
    // The sixth came twice, under other cursors.
    let repeated = ring(8, 10, 10).event(1, 6, 5);
    let flushes = [burst, restarted, repeated];
    let raw = merged(Resolution::Raw, &flushes);
    assert_eq!(
        raw.events.keys().map(|it| (it.2, it.3)).collect::<Vec<_>>(),
        (1..=9)
            .map(|seq| (1, seq))
            .chain([(2, 1), (2, 2)])
            .collect::<Vec<_>>()
    );
    let minutes = merged(Resolution::OneMinute, &flushes);
    assert!(minutes.events.is_empty());
    assert_eq!(
        minutes.cells.into_iter().collect::<Vec<_>>(),
        [(
            (
                ("a".into(), "end".into(), Labels::new(), EVENTS),
                START + MINUTE - 1
            ),
            count(11)
        )]
    );
}

#[test]
fn the_last_writer_of_a_gauge_wins_through_rollup() {
    let flushes = [ring(8, 1, 1), ring(8, 2, 2)];
    let [one, two] = [(0, 6), (1, 3)].map(|(at, value): (usize, i128)| {
        flushes[at].clone().cell("a", DEPTH, 5, Cell::Level(value))
    });
    let value = |flushes: &[Flush]| {
        merged(Resolution::Raw, flushes)
            .cells
            .into_values()
            .next()
            .unwrap()
    };
    assert_eq!(value(&[one.clone(), two.clone()]), Cell::Level(3));
    assert_eq!(value(&[two.clone(), one.clone()]), Cell::Level(3));
    // The later flush has only late samples, so that its time ends first.
    let mut late = two.clone();
    late.end_ms = START + 6;
    assert_eq!(value(&[one.clone(), late.clone()]), Cell::Level(3));
    // A ring that started later wins over the greater cursors of the one before.
    let mut restarted = ring(3, 1, 1).cell("a", DEPTH, 5, Cell::Level(7));
    restarted.ordinal = 3;
    restarted.end_ms = START + 2 * MINUTE;
    assert_eq!(
        value(&[restarted, two.clone(), one.clone()]),
        Cell::Level(7)
    );

    let mut store = Store::default();
    let limits = Limits::new(2, 8, 1 << 20).unwrap();
    store.put(seal(&one, 20));
    let first = store.catalog();
    store.compact(
        &first,
        &first
            .plan_rollup(&limits, Resolution::OneMinute, u64::MAX)
            .unwrap()
            .unwrap(),
        false,
    );
    store.put(seal(&two, 20));
    let second = store.catalog();
    let task = second
        .plan_rollup(&limits, Resolution::OneMinute, u64::MAX)
        .unwrap()
        .unwrap();
    assert_eq!(
        second.job(&task).unwrap().blocks().len(),
        2,
        "one input, and the block that the minutes have"
    );
    store.compact(&second, &task, false);
    assert_eq!(
        store.facts(Resolution::OneMinute),
        Facts {
            cells: BTreeMap::from([(
                (name("a", DEPTH), START + MINUTE - 1),
                Cell::Rollup {
                    min: 3,
                    max: 6,
                    sum: 6,
                    count: 1,
                    last: 3,
                    last_ts: START + 5,
                    written: 2,
                }
            )]),
            ..Facts::default()
        },
        "a correction changes last without another count"
    );
    assert!(
        store
            .catalog()
            .plan_rollup(&limits, Resolution::OneMinute, u64::MAX)
            .unwrap()
            .is_none()
    );
}

/// What the root overflowed into is merged and rolled up like any other series, and keeps its quality.
#[test]
fn the_root_keeps_what_overflowed() {
    let mut flushes = [
        ring(1, 1, 1)
            .cell("", REQUESTS, 5, count(3))
            .cell("a", REQUESTS, 5, count(1)),
        ring(1, 2, 2).cell("", REQUESTS, 9, count(4)),
    ];
    flushes[0].facts.qualities.insert(String::new(), 1);
    flushes[1].facts.qualities.insert(String::new(), 2);
    let raw = merged(Resolution::Raw, &flushes);
    assert_eq!(raw.cells[&(name("", REQUESTS), START + 5)], count(3));
    assert_eq!(raw.cells[&(name("", REQUESTS), START + 9)], count(4));
    assert_eq!(raw.qualities, BTreeMap::from([(String::new(), 3)]));
    let minutes = merged(Resolution::OneMinute, &flushes);
    let last = START + MINUTE - 1;
    assert_eq!(minutes.cells[&(name("", REQUESTS), last)], count(7));
    assert_eq!(minutes.cells[&(name("a", REQUESTS), last)], count(1));
    assert_eq!(minutes.qualities, raw.qualities);
}

/// A merge of what another block has already reads nothing and writes nothing.
#[test]
fn a_merge_with_nothing_new_writes_no_block() {
    let first = ring(1, 1, 2).cell("a", REQUESTS, 5, count(3));
    let mut store = Store::default();
    store.put(seal(&first, 20));
    let catalog = store.catalog();
    let minutes = Task {
        output: Resolution::OneMinute,
        inputs: vec![0],
    };
    let rolled = store.run(&catalog, &minutes).unwrap().unwrap();
    store.put(rolled);
    let catalog = store.catalog();
    let raw = (0..catalog.len())
        .find(|at| open(store.get(catalog.hash(*at).unwrap())).resolution() == Resolution::Raw)
        .unwrap();
    let again = Task {
        output: Resolution::OneMinute,
        inputs: vec![raw],
    };
    let job = catalog.job(&again).unwrap();
    let indexes = store
        .read_by(&catalog, &job)
        .into_iter()
        .map(|it| open(it))
        .collect();
    let merger = Merger::new(job, indexes, Shape::new(Codec::Raw, 20, 7).unwrap()).unwrap();
    assert_eq!(merger.wants(), None);
    assert!(matches!(merger.finish(), Ok(None)));
}

#[test]
fn a_sum_that_does_not_fit_marks_its_scope_alone() {
    let flush = |at| {
        ring(8, at, at)
            .cell("a", REQUESTS, 5, count(u64::MAX.into()))
            .cell("b", REQUESTS, 5, count(3))
    };
    let mut flushes = [flush(1), flush(2)];
    flushes[1].facts.qualities.insert("c".into(), 1);
    for tier in [Resolution::Raw, Resolution::OneMinute] {
        let facts = merged(tier, &flushes);
        assert_eq!(
            facts.cells.into_values().collect::<Vec<_>>(),
            [count(u64::MAX.into()), count(6)]
        );
        assert_eq!(
            facts.qualities,
            BTreeMap::from([("a".into(), 4), ("c".into(), 1)])
        );
    }
}

#[test]
fn a_rollup_waits_for_its_bucket_to_close() {
    let mut store = Store::default();
    store.put(seal(&ring(8, 1, 1).cell("a", REQUESTS, 5, count(1)), 20));
    let limits = Limits::new(2, 8, 1 << 20).unwrap();
    let plan = |output, now| {
        store
            .catalog()
            .plan_rollup(&limits, output, now)
            .map(|it| it.is_some())
    };
    assert_eq!(plan(Resolution::OneMinute, START + MINUTE - 1), Ok(false));
    assert_eq!(plan(Resolution::OneMinute, START + MINUTE), Ok(true));
    assert_eq!(
        plan(Resolution::OneHour, u64::MAX),
        Ok(false),
        "an hour is made of minutes"
    );
    assert_eq!(plan(Resolution::Raw, u64::MAX), Err(CompactError::Invalid));
}

#[test]
fn what_does_not_fit_the_job_is_refused() {
    let flushes = [1, 2].map(|at| {
        ring(8, at, at)
            .cell("a", REQUESTS, 5, count(1))
            .event(1, at, 5)
    });
    let mut store = Store::default();
    let hashes = flushes.each_ref().map(|flush| {
        let block = seal(flush, 20);
        store.put(Block {
            bytes: block.bytes,
            hash: block.hash,
        });
        block.hash
    });
    let catalog = store.catalog();
    let places = hashes.map(|hash| (0..2).find(|at| catalog.hash(*at) == Some(hash)).unwrap());
    let task = |inputs: &[usize]| Task {
        output: Resolution::Raw,
        inputs: inputs.to_vec(),
    };
    let both = task(&places);
    let shape = || Shape::new(Codec::Raw, 20, 7).unwrap();
    let indexes = |order: [usize; 2]| {
        order
            .map(|at| open(store.get(hashes[at])))
            .into_iter()
            .collect::<Vec<_>>()
    };
    let refused = Some(CompactError::Invalid);

    for bad in [task(&[]), task(&[0, 0]), task(&[0, 2])] {
        assert_eq!(catalog.job(&bad).err(), refused);
    }
    let hours = Task {
        output: Resolution::OneHour,
        inputs: vec![0],
    };
    assert_eq!(catalog.job(&hours).err(), refused, "a rollup skips no tier");
    assert_eq!(
        Merger::new(catalog.job(&both).unwrap(), indexes([1, 0]), shape()).err(),
        refused
    );
    assert_eq!(
        Merger::new(catalog.job(&both).unwrap(), vec![], shape()).err(),
        refused
    );
    assert_eq!(Shape::new(Codec::Raw, 0, 1).err(), refused);
    assert_eq!(Shape::new(Codec::Raw, 1, 0).err(), refused);
    for (fanout, inputs, bytes) in [(1, 8, 1), (4, 3, 1), (2, 2, 0)] {
        assert_eq!(Limits::new(fanout, inputs, bytes).err(), refused);
    }

    let early = Merger::new(catalog.job(&both).unwrap(), indexes([0, 1]), shape()).unwrap();
    assert_eq!(early.finish().err(), refused, "pages are missing");
    // Whichever page is damaged, no block comes out of it.
    let mut steps = 0;
    for damaged in 0.. {
        let mut merger =
            Merger::new(catalog.job(&both).unwrap(), indexes([0, 1]), shape()).unwrap();
        let mut failed = false;
        for step in 0.. {
            let Some((input, at)) = merger.wants() else {
                break;
            };
            let block = store.get(hashes[input]);
            let mut bytes = page(&open(block), at, block);
            if step == damaged {
                bytes.pop();
            }
            if merger.supply(&bytes).is_err() {
                failed = true;
                assert_eq!(merger.wants(), None);
                assert_eq!(merger.supply(&bytes).err(), refused);
                break;
            }
        }
        if !failed {
            assert!(merger.finish().unwrap().is_some());
            break;
        }
        assert_eq!(merger.finish().err(), refused);
        steps += 1;
    }
    assert_eq!(
        steps, 4,
        "two blocks have a page of events and one of chunks each"
    );
}

#[test]
fn hostile_pages_give_a_block_or_an_error() {
    let mut history = History::new(5);
    let mut store = Store::default();
    store.put(seal(&history.flush(), 20));
    store.put(seal(&history.flush(), 20));
    let catalog = store.catalog();
    let mut built = 0;
    fuzz::cases("merged pages", 1000, |rng| {
        let output = *rng.pick(&[Resolution::Raw, Resolution::OneMinute]);
        let task = Task {
            output,
            inputs: vec![0, 1],
        };
        let shape = Shape::new(Codec::Raw, 9, 3).unwrap();
        let job = catalog.job(&task).unwrap();
        let sources = store.read_by(&catalog, &job);
        let indexes = sources.iter().map(|it| open(it)).collect();
        let mut merger = Merger::new(job, indexes, shape).unwrap();
        while let Some((input, at)) = merger.wants() {
            let mut bytes = page(&open(sources[input]), at, sources[input]);
            match rng.below(8) {
                0 => bytes = fuzz::mutate(rng, &bytes),
                1 => {
                    let at = rng.below(bytes.len() as u64) as usize;
                    bytes[at] ^= 1 << rng.below(8);
                }
                _ => {}
            }
            if merger.supply(&bytes).is_err() {
                break;
            }
        }
        let Ok(Some(draft)) = merger.finish() else {
            return;
        };
        // It may say other things now, but it's a block like any other.
        built += 1;
        let block = draft.seal().unwrap();
        let index = open(&block.bytes);
        for at in 0..index.page_count() {
            let bytes = page(&index, at, &block.bytes);
            if at < index.event_page_count() {
                index.events(at, &bytes).unwrap();
            } else {
                let chunks = index.chunks(at, &bytes).unwrap();
                assert!(chunks.iter().all(|it| it.timestamps().len() <= 3));
            }
        }
    });
    let is_whole = std::env::var("METRICS_FUZZ_SEED").is_err();
    assert!(!is_whole || built > 0, "every case failed");
}

#[test]
fn wasm32_has_to_answer_the_same() {
    let mut parity = fuzz::Parity::new();
    let rng = &mut Rng::new(1);
    let pages: Vec<Vec<u8>> = (0..4).map(|step| golden_page(step).unwrap()).collect();
    for _ in 0..fuzz::iterations(500) {
        let step = rng.below(4) as u8;
        let mut input = vec![step | (rng.next() as u8 & 128)];
        input.extend(fuzz::mutate(rng, &pages[step as usize]));
        parity.add("swapped", &input, &swapped_case(&input).to_string());
    }
    for _ in 0..fuzz::iterations(500).div_ceil(10) {
        let input: Vec<u8> = (0..rng.below(16)).map(|_| rng.next() as u8).collect();
        parity.add("conserved", &input, &conserved_case(&input).to_string());
    }
    parity.write();
}

#[test]
fn refused_allocations_change_and_leak_nothing() {
    let is_refusal = |error: &CompactError| *error == CompactError::Allocation;
    let mut history = History::new(6);
    let mut store = Store::default();
    let mut blocks = vec![];
    for _ in 0..3 {
        let mut flush = history.flush();
        // Two series of each kind are enough, and each refusal repeats the whole merge.
        flush.facts.cells = flush.facts.cells.into_iter().step_by(9).collect();
        flush.facts.latest.clear();
        // They overlap, so that a rollup looks for repeats.
        (flush.start_ms, flush.end_ms) = (START, START + HOUR);
        let block = seal(&flush, 20);
        blocks.push(block.hash);
        store.put(block);
    }
    let bytes = store.get(blocks[0]);
    let (index, hash) = (open(bytes), blocks[0]);
    let nothing = || ();
    alloc::sweep(
        "BlockInfo::of",
        nothing,
        nothing,
        |_, _| BlockInfo::of(&index, hash, 9),
        is_refusal,
        |_, info| info.map(|it| (it.start_ms, it.end_ms, it.scopes)),
    );
    alloc::sweep(
        "Catalog::new",
        nothing,
        || store.listing(),
        |_, listing| Catalog::new(listing),
        is_refusal,
        |_, catalog| catalog.map(|it| (0..it.len()).map(|at| it.hash(at)).collect::<Vec<_>>()),
    );
    let catalog = store.catalog();
    let limits = Limits::new(2, 8, 1 << 20).unwrap();
    let show = |task: &Task| (task.output, task.inputs.clone());
    let minutes = Resolution::OneMinute;
    alloc::sweep(
        "Catalog::plan_rollup",
        nothing,
        nothing,
        |_, _| catalog.plan_rollup(&limits, minutes, u64::MAX),
        is_refusal,
        |_, task| task.map(|it| show(&it.unwrap())),
    );
    // Only what the minutes have is merged.
    let mut rolled = Store {
        blocks: store.blocks.clone(),
    };
    let task = catalog.plan_rollup(&limits, minutes, u64::MAX).unwrap();
    rolled.compact(&catalog, &task.unwrap(), false);
    let ready = rolled.catalog();
    alloc::sweep(
        "Catalog::plan_merges",
        nothing,
        nothing,
        |_, _| ready.plan_merges(&limits),
        is_refusal,
        |_, tasks| {
            tasks.map(|it| {
                assert!(!it.is_empty());
                it.iter().map(show).collect::<Vec<_>>()
            })
        },
    );
    // The minutes have one of the blocks, which a rollup of the others reads too.
    let one = Task {
        output: minutes,
        inputs: vec![0],
    };
    store.compact(&catalog, &one, false);
    let catalog = store.catalog();
    let all = (0..catalog.len())
        .filter(|at| open(store.get(catalog.hash(*at).unwrap())).resolution() == Resolution::Raw);
    let all = Task {
        output: Resolution::Raw,
        inputs: all.collect(),
    };
    let rest = catalog.plan_rollup(&limits, minutes, u64::MAX).unwrap();
    for (task, inputs) in [(all, 3), (rest.unwrap(), 2)] {
        assert_eq!(task.inputs.len(), inputs);
        alloc::sweep(
            "Catalog::job",
            nothing,
            nothing,
            |_, _| catalog.job(&task),
            is_refusal,
            |_, job| job.map(|it| (0..).map_while(|at| it.replaced(at)).count()),
        );
        let sources = store.read_by(&catalog, &catalog.job(&task).unwrap());
        assert_eq!(sources.len(), 3);
        let shape = || Shape::new(Codec::Raw, 20, 2).unwrap();
        let start = || {
            let indexes: Vec<Index> = sources.iter().map(|it| open(it)).collect();
            (catalog.job(&task).unwrap(), indexes)
        };
        let mut pages = vec![];
        let (job, indexes) = start();
        let mut merger = Merger::new(job, indexes, shape()).unwrap();
        while let Some((input, at)) = merger.wants() {
            pages.push(page(&open(sources[input]), at, sources[input]));
            merger.supply(pages.last().unwrap()).unwrap();
        }
        alloc::sweep(
            "Merger",
            nothing,
            start,
            |_, (job, indexes)| {
                let mut merger = Merger::new(job, indexes, shape())?;
                for page in &pages {
                    merger.supply(page)?;
                }
                merger.finish()
            },
            is_refusal,
            |_, draft| draft.map(|it| it.unwrap().seal().unwrap().hash),
        );
    }
    alloc::sweep(
        "prune_listed",
        nothing,
        || store.listing(),
        |_, listing| {
            let policy = Policy::new(retention(0, 0, 0));
            prune_listed(listing, &policy, u64::MAX, &BlockSet::new())
        },
        is_refusal,
        |_, gone| gone,
    );
}

#[test]
fn steady_flushes_leave_few_blocks_and_are_rewritten_a_few_times() {
    let limits = Limits::new(4, 16, 1 << 20).unwrap();
    let mut store = Store::default();
    let (mut flushed, mut written, mut most) = (0, 0, 0);
    let count_of = 256;
    for at in 0..count_of {
        let mut flush = ring(8, at + 1, at + 1);
        flush = (0..10).fold(flush, |it, step| {
            it.cell(
                "a",
                REQUESTS,
                at * 1000 + step * 100,
                count(u128::from(fixed(&[at, step]) % 1000)),
            )
        });
        (flush.start_ms, flush.end_ms) = (START + at * 1000, START + (at + 1) * 1000);
        let block = seal(&flush, 1000);
        flushed += block.bytes.len();
        store.put(block);
        // A block is merged once the next tier has it.
        for tier in [Resolution::OneMinute, Resolution::OneHour] {
            let catalog = store.catalog();
            let task = catalog
                .plan_rollup(&limits, tier, u64::MAX)
                .unwrap()
                .unwrap();
            store.compact(&catalog, &task, false);
        }
        loop {
            let catalog = store.catalog();
            let tasks = catalog.plan_merges(&limits).unwrap();
            if tasks.is_empty() {
                break;
            }
            for task in tasks {
                assert!(task.inputs.len() >= 4 && task.inputs.len() <= 16);
                let before: BTreeSet<_> = store.blocks.keys().copied().collect();
                store.compact(&catalog, &task, false);
                if task.output == Resolution::Raw {
                    written += store
                        .blocks
                        .iter()
                        .filter(|it| !before.contains(it.0))
                        .map(|it| it.1.len())
                        .sum::<usize>();
                }
            }
        }
        most = most.max(store.catalog().len());
    }
    // Up to three wait at each of a few sizes, for each of three tiers.
    assert!(most <= 18, "{most} blocks at once");
    assert!(
        written < 3 * flushed,
        "{written} bytes written for {flushed}"
    );
    assert_eq!(
        store.facts(Resolution::Raw).cells.len(),
        10 * count_of as usize
    );
}

fn retention(raw: u64, minute: u64, hour: u64) -> Retention {
    Retention::new(0, raw, minute, hour).unwrap()
}

#[test]
fn retention_never_lets_a_coarser_tier_go_first() {
    let windows = [0, 1, 5, u64::MAX];
    for at in 0..256 {
        let [hot, raw, minute, hour] =
            [at % 4, at / 4 % 4, at / 16 % 4, at / 64].map(|it| windows[it]);
        let is_ordered = hot <= raw && raw <= minute && minute <= hour;
        match Retention::new(hot, raw, minute, hour) {
            Ok(it) => {
                assert!(is_ordered);
                assert_eq!(
                    [Resolution::Raw, Resolution::OneMinute, Resolution::OneHour]
                        .map(|tier| it.window_ms(tier)),
                    [raw, minute, hour]
                );
            }
            Err(error) => assert!(!is_ordered && error == CompactError::Unordered),
        }
    }
    let mut policy = Policy::new(retention(1, 2, 3));
    assert_eq!(
        policy.set(Scope::parse("a").unwrap(), retention(4, 5, 6)),
        Ok(())
    );
    assert_eq!(
        policy.set(Scope::parse("a").unwrap(), retention(4, 5, 6)),
        Err(CompactError::Invalid)
    );
    assert!(Scope::parse("").is_err());
}

const TIERS: [Resolution; 3] = [Resolution::Raw, Resolution::OneMinute, Resolution::OneHour];

#[test]
fn pruning_follows_the_rules_and_loses_nothing_early() {
    let mut pruned = 0;
    for seed in 200..260 {
        let (store, mut history) = simulated(seed);
        let rng = &mut history.rng;
        let mut windows = [(); 3].map(|()| rng.below(4 * HOUR));
        windows.sort();
        let mut own = windows.map(|it| it + rng.below(HOUR));
        own.sort();
        let has_own = rng.one_in(2);
        let mut policy = Policy::new(retention(windows[0], windows[1], windows[2]));
        if has_own {
            policy
                .set(
                    Scope::parse("a").unwrap(),
                    retention(own[0], own[1], own[2]),
                )
                .unwrap();
        }
        let now = history.now + rng.below(4 * HOUR);
        let listing = store.listing();
        let mut leased = BlockSet::new();
        let mut held = BTreeSet::new();
        for block in &listing {
            if rng.one_in(6) {
                leased.insert(block.hash).unwrap();
                held.insert((block.hash.high, block.hash.low));
            }
        }
        let gone: BTreeSet<usize> = prune_listed(store.listing(), &policy, now, &leased)
            .unwrap()
            .into_iter()
            .collect();
        pruned += gone.len();

        let visible: BTreeSet<_> = store.blocks.keys().copied().collect();
        let replaces = |at: usize| {
            listing[at]
                .replaces
                .iter()
                .map(|it| (it.high, it.low))
                .collect::<BTreeSet<_>>()
        };
        let replaced: BTreeSet<_> = (0..listing.len()).flat_map(replaces).collect();
        let tiers = TIERS.map(|tier| {
            store
                .blocks
                .values()
                .filter(|it| open(it).resolution() == tier)
                .flat_map(|it| cursors(it))
                .collect::<BTreeSet<_>>()
        });
        let pins: BTreeSet<_> = store
            .blocks
            .values()
            .filter(|bytes| open(bytes).resolution() == Resolution::Raw)
            .map(|bytes| cursors(bytes))
            .filter(|has| has.is_disjoint(&tiers[1]) || has.is_subset(&tiers[1]))
            .flatten()
            .collect();
        for (at, block) in listing.iter().enumerate() {
            let hash = (block.hash.high, block.hash.low);
            let tier = TIERS.iter().position(|it| *it == block.resolution).unwrap();
            let index = open(&store.blocks[&hash]);
            let mut scopes: BTreeSet<String> = (0..index.chunk_count())
                .map(|at| {
                    index
                        .text(index.chunk_info(at).unwrap().scope)
                        .unwrap()
                        .into()
                })
                .collect();
            scopes.extend(
                (0..)
                    .map_while(|at| index.quality(at))
                    .map(|it| index.text(it.0).unwrap().to_string()),
            );
            scopes.extend(
                read(&store.blocks[&hash], usize::MAX)
                    .events
                    .into_keys()
                    .map(|it| it.0),
            );
            let window = |tier: usize| {
                let of = |scope: &String| {
                    if has_own && (scope == "a" || scope.starts_with("a/")) {
                        own[tier]
                    } else {
                        windows[tier]
                    }
                };
                scopes.iter().map(of).max().unwrap_or(windows[tier])
            };
            let is_past = |tier: usize| now >= block.end_ms && now - block.end_ms >= window(tier);
            let newest = listing
                .iter()
                .filter(|it| it.resolution == block.resolution)
                .map(|it| it.end_ms)
                .max()
                .unwrap();
            let has = cursors(&store.blocks[&hash]);
            let is_in_hours = has.is_subset(&tiers[2]) || is_past(2);
            let is_rolled = match tier {
                0 => {
                    !has.is_disjoint(&tiers[1])
                        || (!has.is_disjoint(&tiers[2]) && !has.is_subset(&tiers[2]))
                        || (is_past(1) && is_in_hours)
                }
                1 => {
                    (!has.is_disjoint(&tiers[2]) && !has.is_subset(&tiers[2]))
                        || (is_in_hours && has.is_disjoint(&pins))
                }
                _ => tiers[..tier].iter().all(|finer| has.is_disjoint(finer)),
            };
            let is_free = !held.contains(&hash) && replaces(at).is_disjoint(&visible);
            let may_go = is_free
                && (replaced.contains(&hash)
                    || (block.end_ms < newest && is_past(tier) && is_rolled));
            assert_eq!(gone.contains(&at), may_go, "seed {seed}, block {at}");
        }
    }
    assert!(pruned > 100, "{pruned} pruned");
}

#[test]
fn interpreter_cases_replay() {
    for line in include_str!("../rattle/metrics_compact/mir/cases.txt").lines() {
        let mut parts = line.split(' ');
        let [name, hex, answer] = [(); 3].map(|()| parts.next().unwrap());
        let data: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        let got = match name {
            "golden_case" => golden_case(&data),
            "conserved_case" => conserved_case(&data),
            "swapped_case" => swapped_case(&data),
            _ => panic!("no case named {name}"),
        };
        assert_eq!(got.to_string(), answer, "{name} {hex}");
    }
}

#[test]
fn the_hours_get_everything_while_finer_tiers_are_pruned() {
    let mut pruned = [0; 3];
    for seed in 300..380 {
        let mut history = History::new(seed);
        // Repeats are only told apart while their raw blocks are there.
        history.repeats = false;
        let mut store = Store::default();
        let mut windows = || {
            let [a, b] = [(); 2].map(|()| history.rng.below(HOUR));
            retention(a.min(b), a.max(b), u64::MAX)
        };
        let mut policy = Policy::new(windows());
        policy.set(Scope::parse("a").unwrap(), windows()).unwrap();
        let mut sweep = |store: &mut Store, now| {
            let listing = store.listing();
            for at in prune_listed(store.listing(), &policy, now, &BlockSet::new()).unwrap() {
                let block = &listing[at];
                let tier = TIERS.iter().position(|it| *it == block.resolution);
                pruned[tier.unwrap()] += 1;
                store.blocks.remove(&(block.hash.high, block.hash.low));
            }
        };
        for _ in 0..12 + seed % 30 {
            let flush = history.flush();
            store.put(seal(&flush, 20));
            if history.rng.one_in(5) {
                let again = history.rng.pick(&history.flushes).clone();
                store.put(seal(&again, 1));
            }
            let now = history.now;
            if history.rng.one_in(2) {
                store.maintain(&mut history.rng, now);
            }
            if history.rng.one_in(2) {
                sweep(&mut store, now);
            }
            for output in [Resolution::OneMinute, Resolution::OneHour] {
                assert_eq!(store.catalog().stranded(output), Ok(vec![]), "seed {seed}");
            }
        }
        let mut rounds = 0;
        while store.maintain(&mut history.rng, u64::MAX) && rounds < 60 {
            sweep(&mut store, history.now + rounds * MINUTE);
            rounds += 1;
        }
        compare(
            &store.facts(Resolution::OneHour),
            &truth(&history.flushes).rolled(HOUR, &history.flushes),
            &format!("seed {seed}, hours"),
        );
    }
    assert!(
        pruned[0] > 100 && pruned[1] > 100,
        "{pruned:?} pruned of each tier"
    );
}

#[test]
fn a_backfill_past_the_minutes_stays_until_the_hours_have_it() {
    let old = ring(8, 1, 1).cell("a", REQUESTS, 5, count(7));
    let mut new = ring(8, 2, 2);
    (new.start_ms, new.end_ms) = (START + 9 * HOUR, START + 9 * HOUR + MINUTE);
    let mut store = Store::default();
    let old_block = seal(&old, 20);
    let old_hash = (old_block.hash.high, old_block.hash.low);
    store.put(old_block);
    store.put(seal(&new, 20));
    let policy = Policy::new(retention(MINUTE, HOUR, u64::MAX));
    let limits = Limits::new(2, 8, 1 << 20).unwrap();
    let sweep = |store: &mut Store| {
        let listing = store.listing();
        let gone = prune_listed(store.listing(), &policy, new.end_ms, &BlockSet::new()).unwrap();
        for at in &gone {
            let hash = listing[*at].hash;
            store.blocks.remove(&(hash.high, hash.low));
        }
        gone.len()
    };
    assert_eq!(sweep(&mut store), 0, "no tier has it yet");
    for output in [Resolution::OneMinute, Resolution::OneHour] {
        assert!(store.blocks.contains_key(&old_hash) || output == Resolution::OneHour);
        let catalog = store.catalog();
        let task = catalog.plan_rollup(&limits, output, u64::MAX).unwrap();
        store.compact(&catalog, &task.unwrap(), false);
        sweep(&mut store);
    }
    assert!(!store.blocks.contains_key(&old_hash));
    assert_eq!(
        store.facts(Resolution::OneHour).cells,
        truth(std::slice::from_ref(&old))
            .rolled(HOUR, std::slice::from_ref(&old))
            .cells
    );
}

#[test]
fn a_flush_that_comes_again_with_more_is_named_and_stops_nothing() {
    let flush = |first, last| ring(8, first, last).cell("a", REQUESTS, first, count(1));
    let limits = Limits::new(2, 8, 1 << 20).unwrap();
    let minutes = Resolution::OneMinute;
    let mut store = Store::default();
    store.put(seal(&flush(1, 10), 20));
    let catalog = store.catalog();
    let task = catalog.plan_rollup(&limits, minutes, u64::MAX).unwrap();
    store.compact(&catalog, &task.unwrap(), false);

    let larger = seal(&flush(1, 15), 20);
    let hash = larger.hash;
    store.put(larger);
    store.put(seal(&flush(16, 20), 20));
    let catalog = store.catalog();
    let place = (0..catalog.len()).find(|at| catalog.hash(*at) == Some(hash));
    let place = place.unwrap();
    assert_eq!(catalog.stranded(minutes), Ok(vec![place]));
    let task = Task {
        output: minutes,
        inputs: vec![place],
    };
    assert_eq!(
        store.run(&catalog, &task).err(),
        Some(CompactError::Partial)
    );
    // The flush after it is rolled up nonetheless.
    let task = catalog.plan_rollup(&limits, minutes, u64::MAX).unwrap();
    store.compact(&catalog, &task.unwrap(), false);
    let catalog = store.catalog();
    assert!(
        catalog
            .plan_rollup(&limits, minutes, u64::MAX)
            .unwrap()
            .is_none()
    );
    assert_eq!(store.facts(minutes).cells.len(), 1);
    assert_eq!(
        store.facts(minutes).cells.into_values().next(),
        Some(count(2))
    );
}

fn pending_samples() -> Samples {
    let mut samples = Samples::new(SeriesKind::CumulativeInt);
    for (at, value) in [(10, 2), (3, 1), (10, 5)] {
        samples
            .push(at, Some(1), 1, RawSample::Integer(value))
            .unwrap();
    }
    for at in [14, 12, 14] {
        samples.end(at).unwrap();
    }
    samples
}

#[test]
fn samples_validate_before_accepting_and_settle_by_time() {
    let mut samples = Samples::new(SeriesKind::GaugeInt);
    assert_eq!(samples.kind(), SeriesKind::GaugeInt);
    for (start, resets, value) in [
        (Some(11), 0, RawSample::Signed(1, 0)),
        (None, 1, RawSample::Signed(1, 0)),
        (None, 0, RawSample::Integer(1)),
    ] {
        assert_eq!(
            samples.push(10, start, resets, value),
            Err(CompactError::Invalid)
        );
        assert!(samples.is_empty());
    }
    assert!(samples.chunk(None).unwrap().0.is_none());
    let (chunk, exact) = pending_samples().chunk(None).unwrap();
    assert!(exact);
    let chunk = chunk.unwrap();
    assert_eq!(chunk.timestamps(), &[3, 10]);
    assert_eq!(chunk.ends(), &[12, 14]);
    assert_eq!(chunk.resets(), &[1, 2]);
    assert_eq!(chunk.integer(1), Some(7));
    assert_eq!(chunk.start_ms(1), Some(1));
}

#[test]
fn samples_survive_each_refused_allocation() {
    let new = || Samples::new(SeriesKind::GaugeInt);
    let refused = |error: &CompactError| *error == CompactError::Allocation;
    alloc::sweep(
        "Samples::push",
        new,
        || RawSample::Signed(7, 0),
        |s, value| s.push(10, None, 0, value),
        refused,
        |s, _| s.is_empty(),
    );
    alloc::sweep(
        "Samples::end",
        new,
        || (),
        |s, ()| s.end(10),
        refused,
        |s, _| s.is_empty(),
    );
    alloc::sweep(
        "Samples::chunk",
        || (),
        pending_samples,
        |_, s| s.chunk(None),
        refused,
        |_, result| {
            result.map(|(chunk, exact)| {
                let chunk = chunk.unwrap();
                (
                    exact,
                    chunk.timestamps().to_vec(),
                    chunk.ends().to_vec(),
                    chunk.integer(1),
                    chunk.reset_count(1),
                )
            })
        },
    );
}

// A listing with a controlled tier, time and byte count. Its provenance still comes from a real footer.
fn listed_span(tier: Resolution, first: u64, last: u64, end: u64) -> BlockInfo {
    let block = seal(
        &ring(8, first, last).cell("a", REQUESTS, first, count(1)),
        20,
    );
    let mut info = BlockInfo::of(&open(&block.bytes), block.hash, 30).unwrap();
    info.resolution = tier;
    if tier != Resolution::Raw {
        info.written = None;
    }
    info.end_ms = START + end;
    info.hash.high = end as u128;
    info
}

#[test]
fn a_byte_cut_makes_progress_and_overlapping_owners_cannot_poison_a_batch() {
    let hours = Resolution::OneHour;
    let plan = |spans: &[(u64, u64)], fanout, cap| {
        let catalog = Catalog::new(
            spans
                .iter()
                .enumerate()
                .map(|(at, &(a, b))| listed_span(hours, a, b, 100 + at as u64))
                .collect(),
        )
        .unwrap();
        let tasks = catalog
            .plan_merges(&Limits::new(fanout, 8, cap).unwrap())
            .unwrap();
        tasks
            .into_iter()
            .map(|task| task.inputs)
            .collect::<Vec<_>>()
    };
    assert_eq!(plan(&[(1, 1), (2, 2), (3, 3)], 4, 80), vec![vec![0, 1]]);
    assert!(plan(&[(1, 1), (2, 2), (3, 3)], 4, 100).is_empty());
    assert_eq!(plan(&[(1, 4), (3, 6), (7, 8)], 2, 100), vec![vec![0, 2]]);
}

#[test]
fn a_stranded_superset_cannot_hide_a_known_gauge_or_event() {
    let flush = |first, last| {
        ring(8, first, last)
            .cell("a", DEPTH, 5, Cell::Level(9))
            .event(19, 3, 4)
    };
    let minutes = Resolution::OneMinute;
    let limits = Limits::new(2, 8, 1 << 20).unwrap();
    let mut store = Store::default();
    store.put(seal(&flush(1, 5), 20));
    let catalog = store.catalog();
    let task = catalog
        .plan_rollup(&limits, minutes, u64::MAX)
        .unwrap()
        .unwrap();
    store.compact(&catalog, &task, false);
    let mut expected = store.facts(minutes);
    let mut duplicate = flush(1, 5);
    duplicate.end_ms += 1;
    for raw in [duplicate, flush(1, 10), flush(11, 12)] {
        store.put(seal(&raw, 20));
    }
    let catalog = store.catalog();
    assert_eq!(catalog.stranded(minutes).unwrap().len(), 1);
    let task = catalog
        .plan_rollup(&limits, minutes, u64::MAX)
        .unwrap()
        .unwrap();
    assert_eq!(
        catalog.job(&task).unwrap().blocks().len(),
        2,
        "fresh and one covered copy"
    );
    store.compact(&catalog, &task, false);
    // The last write repeats the value under a fresh cursor. Its
    // ordinal advances, but neither count nor sum changes.
    let Cell::Rollup { written, .. } = expected
        .cells
        .get_mut(&(name("a", DEPTH), START + MINUTE - 1))
        .unwrap()
    else {
        panic!("missing gauge");
    };
    assert_eq!(*written, 1);
    *written = 11;
    assert_eq!(store.facts(minutes), expected);
}

#[test]
fn stranded_blocks_expire_without_pinning_their_rollups() {
    use Resolution::{OneHour, OneMinute, Raw};
    let listing = || {
        vec![
            listed_span(Raw, 1, 3, 10),
            listed_span(OneMinute, 1, 2, 11),
            listed_span(OneHour, 1, 2, 12),
            listed_span(OneMinute, 5, 7, 13),
            listed_span(OneHour, 5, 6, 14),
            listed_span(Raw, 20, 21, 20),
            listed_span(OneMinute, 20, 21, 21),
        ]
    };
    let policy = Policy::new(retention(5, 10, u64::MAX));
    let none = BlockSet::new();
    let gone = |blocks, now, leased| prune_listed(blocks, &policy, START + now, leased).unwrap();
    assert_eq!(gone(listing(), 14, &none), vec![]);
    assert_eq!(gone(listing(), 15, &none), vec![0]);
    assert_eq!(gone(listing(), 23, &none), vec![0, 1, 3]);
    let mut blocks = listing();
    let mut leased = BlockSet::new();
    leased.insert(blocks[0].hash).unwrap();
    blocks.push(listed_span(Raw, 2, 2, 19));
    assert_eq!(
        gone(blocks, 23, &leased),
        vec![3],
        "a non-stranded raw still pins its minute"
    );
    let mut blocks = listing();
    let replaced = blocks[0].hash;
    blocks[1].replaces.push(replaced);
    assert_eq!(
        gone(blocks, 23, &none),
        vec![0, 3],
        "the replacement must outlive its input"
    );
    let zero = Policy::new(retention(0, 0, u64::MAX));
    assert_eq!(
        prune_listed(listing(), &zero, START + 10, &none).unwrap(),
        vec![0]
    );
}

#[test]
fn saturated_rollup_counts_still_produce_readable_buckets() {
    let tier = Resolution::OneMinute;
    let stamp = START + MINUTE - 1;
    for value in [1i64, -1, i64::MIN, i64::MAX] {
        let mut store = Store::default();
        for cursor in 1..=2 {
            let mut builder = BlockBuilder::new(
                Meta {
                    resolution: tier,
                    written: None,
                    codec: Codec::Raw,
                    range: TimeRange::closed(START, START + MINUTE).unwrap(),
                    cursor_spans: vec![CursorSpan {
                        ring_epoch: 8,
                        min_cursor: cursor,
                        max_cursor: cursor,
                    }],
                    import_batch_hashes: vec![],
                    replaces: vec![],
                },
                1,
            );
            let count = 1u64 << 63;
            let roll = IntRollup {
                written: 1,
                min: value,
                max: value,
                last: value,
                last_ts_ms: stamp,
                sum: value as i128 * count as i128,
                count,
            };
            let chunk = Chunk::new(
                SeriesKind::GaugeIntRollup,
                vec![stamp],
                vec![],
                vec![],
                Values::IntRollups(vec![roll]),
                vec![],
                None,
            )
            .unwrap();
            builder
                .push_series(Series {
                    scope: scope_or_root("a"),
                    class: OverflowClass::Exact,
                    metric: "m".into(),
                    labels: vec![],
                    chunk,
                })
                .unwrap();
            store.put(builder.build().unwrap().seal().unwrap());
        }
        let catalog = store.catalog();
        let task = Task {
            output: tier,
            inputs: vec![0, 1],
        };
        let merged = store.run(&catalog, &task).unwrap().unwrap();
        let facts = read(&merged.bytes, 1);
        let value = value as i128;
        assert_eq!(
            facts.cells[&(name("a", DEPTH), stamp)],
            Cell::Rollup {
                min: value,
                max: value,
                last: value,
                last_ts: stamp,
                written: 1,
                count: u64::MAX,
                sum: value * u64::MAX as i128,
            }
        );
        assert_eq!(facts.qualities, BTreeMap::from([("a".into(), 4)]));
    }
}

#[test]
fn size_bands_start_at_the_smallest_candidate_even_across_a_power_of_fanout() {
    let merges = |sizes: [u64; 4]| {
        let blocks = sizes
            .into_iter()
            .enumerate()
            .map(|(i, bytes)| {
                let cursor = i as u64 + 1;
                let mut block = listed_span(Resolution::OneHour, cursor, cursor, cursor + 100);
                block.bytes = bytes;
                block
            })
            .collect();
        Catalog::new(blocks)
            .unwrap()
            .plan_merges(&Limits::new(4, 8, 1 << 20).unwrap())
            .unwrap()
            .len()
    };
    // MB04's single-bucket rollups and their merges straddle 4^4 bytes.
    assert_eq!(merges([275, 146, 148, 277]), 1);
    assert_eq!(merges([275, 146, 148, 4 * 146]), 0);
}

#[test]
fn a_smaller_third_block_cannot_move_the_first_gauge_past_its_correction() {
    let mut blocks = vec![];
    for (cursor, bytes) in [(1, 1200), (2, 1500), (3, 1300)] {
        let mut block = listed_span(Resolution::Raw, cursor, cursor, 100 + cursor);
        block.bytes = bytes;
        blocks.push(block);
    }
    blocks.push(listed_span(Resolution::OneMinute, 1, 3, 104));
    let catalog = Catalog::new(blocks).unwrap();
    let tasks = catalog
        .plan_merges(&Limits::new(2, 2, 1 << 20).unwrap())
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(
        tasks[0]
            .inputs
            .iter()
            .map(|at| catalog.hash(*at).unwrap().high)
            .collect::<Vec<_>>(),
        [101, 102]
    );
}

#[test]
fn a_late_third_flush_cannot_move_a_gauge_past_its_correction() {
    let mut flushes = [
        ring(8, 1, 1).cell("a", DEPTH, 5, Cell::Level(5)),
        ring(8, 2, 2).cell("a", DEPTH, 5, Cell::Level(9)),
        ring(8, 3, 3).cell("a", REQUESTS, 6, count(1)),
    ];
    let mut store = Store::default();
    let mut blocks = vec![];
    for (flush, (end, size)) in flushes.iter_mut().zip([(10, 1200), (30, 1300), (20, 1500)]) {
        flush.end_ms = START + end;
        let block = seal(flush, 20);
        blocks.push(BlockInfo::of(&open(&block.bytes), block.hash, size).unwrap());
        store.put(block);
    }
    // The minute covers all three, allowing raw merges. Only the raw tier is read below.
    let minute = job(Resolution::OneMinute, &flushes).unwrap().unwrap();
    blocks
        .push(BlockInfo::of(&open(&minute.bytes), minute.hash, minute.bytes.len() as u64).unwrap());
    let catalog = Catalog::new(blocks).unwrap();
    let tasks = catalog
        .plan_merges(&Limits::new(2, 2, 1 << 20).unwrap())
        .unwrap();
    assert_eq!(tasks.len(), 1);
    store.compact(&catalog, &tasks[0], false);
    let all = Task {
        output: Resolution::Raw,
        inputs: vec![0, 1],
    };
    let raw = store.run(&store.catalog(), &all).unwrap().unwrap();
    let facts = read(&raw.bytes, MOST_SAMPLES as usize);
    assert_eq!(facts.cells[&(name("a", DEPTH), START + 5)], Cell::Level(9));
}

/// A range can read a subset that it would be unsafe to merge back
/// into storage. Read the live blocks without creating a replacement.
fn check_gauges(store: &Store, expected: &BTreeMap<(Name, u64), Cell>) {
    let catalog = store.catalog();
    let mut raw = vec![];
    for at in 0..catalog.len() {
        let bytes = store.get(catalog.hash(at).unwrap());
        let index = open(bytes);
        if index.resolution() == Resolution::Raw {
            let span = index.written().unwrap();
            let (start, end) = index.time_range();
            for &(first, last, a, b, _) in &raw {
                assert!(
                    end <= a || b <= start || span.last < first || last < span.first,
                    "live raw rectangles intersect"
                );
            }
            raw.push((span.first, span.last, start, end, bytes));
        }
    }
    raw.sort_by_key(|it| it.1);
    let mut windows = BTreeSet::from([(0, u64::MAX)]);
    for (_, ts) in expected.keys() {
        windows.insert((*ts, ts + 1));
    }
    for (from, to) in windows {
        let mut actual = BTreeMap::new();
        for &(_, _, start, end, bytes) in &raw {
            if start < to && from < end {
                actual.extend(read(bytes, MOST_SAMPLES as usize).cells);
            }
        }
        actual.retain(|(_, t), _| from <= *t && *t < to);
        let mut wanted = expected.clone();
        wanted.retain(|(_, t), _| from <= *t && *t < to);
        assert_eq!(actual, wanted, "reading {from}..{to}");
    }
}

fn check_raw_plan(flushes: &[Flush], sizes: &[u64], covered: &[usize]) {
    let mut store = Store::default();
    let mut expected = BTreeMap::new();
    let mut listing = vec![];
    let mut flushes = flushes.to_vec();
    for (i, flush) in flushes.iter_mut().enumerate() {
        flush.ordinal = i as u64 + 1;
    }
    for (flush, size) in flushes.iter().zip(sizes) {
        expected.extend(flush.facts.cells.clone());
        let block = seal(flush, 20);
        listing.push(BlockInfo::of(&open(&block.bytes), block.hash, *size).unwrap());
        store.put(block);
    }
    check_gauges(&store, &expected);
    let covered: Vec<_> = covered.iter().map(|&at| flushes[at].clone()).collect();
    let minute = job(Resolution::OneMinute, &covered).unwrap().unwrap();
    listing
        .push(BlockInfo::of(&open(&minute.bytes), minute.hash, minute.bytes.len() as u64).unwrap());
    store.put(minute);
    let catalog = Catalog::new(listing).unwrap();
    for task in catalog
        .plan_merges(&Limits::new(2, 2, 1 << 20).unwrap())
        .unwrap()
    {
        store.compact(&catalog, &task, false);
        check_gauges(&store, &expected);
    }
}

fn correction(epoch: u128, cursor: u64, end: u64, scope: &str, value: i128) -> Flush {
    let mut flush = ring(epoch, cursor, cursor).cell(scope, DEPTH, 5, Cell::Level(value));
    flush.end_ms = START + end;
    flush
}

#[test]
fn raw_order_across_a_restart() {
    let flushes = [
        correction(8, 1, 20, "b", 1),
        correction(3, 1, 30, "a", 5),
        correction(3, 2, 10, "a", 9),
    ];
    check_raw_plan(&flushes, &[1200, 1300, 1500], &[0, 1, 2]);
}

#[test]
fn raw_order_in_a_narrow_window() {
    let mut last = ring(3, 2, 2).cell("b", DEPTH, 25, Cell::Level(1));
    last.start_ms = START + 21;
    last.end_ms = START + 30;
    let flushes = [
        correction(3, 1, 10, "a", 5),
        correction(8, 1, 20, "a", 9),
        last,
    ];
    check_raw_plan(&flushes, &[1200, 1300, 1500], &[0, 1, 2]);
}

#[test]
fn raw_order_cannot_skip_an_unready_or_differently_sized_correction() {
    let flushes = [
        correction(3, 1, 10, "a", 5),
        correction(3, 2, 20, "a", 9),
        correction(3, 3, 30, "b", 1),
    ];
    check_raw_plan(&flushes, &[1200, 6000, 1300], &[0, 1, 2]);
    check_raw_plan(&flushes, &[1200, 1250, 1300], &[0, 2]);
    check_raw_plan(&flushes, &[1200, 1500, 1300], &[0, 1, 2]);
}

#[test]
fn raw_order_survives_every_step() {
    fuzz::cases("raw order", 12, |rng| {
        let mut store = Store::default();
        let mut expected = BTreeMap::new();
        let fanout = 2 + rng.below(2) as u32;
        let limits = Limits::new(fanout, fanout + rng.below(2) as u32, 1 << 20).unwrap();
        let mut retry = vec![];
        for restart in 0..3 {
            let epoch = u128::from(rng.next()) + 1;
            // All epochs reach progressively later instants even when their last flush
            // is late. Their random epoch identifiers say nothing about write order.
            for cursor in 1..=5 {
                let mut flush = correction(
                    epoch,
                    cursor,
                    1000 * (restart + 1) + rng.below(800),
                    rng.pick(&["a", "b"]),
                    i128::from(rng.next() as i64),
                );
                flush.ordinal = restart * 5 + cursor;
                if cursor % 2 == 0 {
                    flush.source = Err(BlockHash {
                        high: epoch,
                        low: cursor.into(),
                    });
                }
                // Read another correction in a window that excludes all previous epochs.
                flush = flush.cell(
                    "c",
                    DEPTH,
                    1000 * (restart + 1) - 1,
                    Cell::Level(cursor.into()),
                );
                // Keep one eligible run so a planner that never merges cannot pass.
                let guaranteed = restart == 0 && cursor <= u64::from(fanout);
                if rng.one_in(3) && !guaranteed {
                    flush.start_ms -= 10;
                }
                if rng.one_in(4) && !guaranteed {
                    flush = flush.event(epoch, cursor, 5);
                    // A large, unrelated column changes the size band.
                    flush
                        .facts
                        .events
                        .values_mut()
                        .next()
                        .unwrap()
                        .3
                        .push(("text".into(), "x".repeat(1024)));
                }
                expected.extend(flush.facts.cells.clone());
                store.put(seal(&flush, 1));
                retry.push(flush);
            }
        }
        check_gauges(&store, &expected);
        let forever = Policy::new(retention(u64::MAX, u64::MAX, u64::MAX));
        let mut steps = 0;
        let mut merged = false;
        loop {
            let catalog = store.catalog();
            let mut tasks = catalog.plan_merges(&limits).unwrap();
            for tier in [Resolution::OneMinute, Resolution::OneHour] {
                if let Some(task) = catalog.plan_rollup(&limits, tier, u64::MAX).unwrap() {
                    tasks.push(task);
                }
            }
            if tasks.is_empty() {
                break;
            }
            for task in &tasks {
                catalog.job(task).unwrap();
            }
            let task = rng.pick(&tasks);
            merged |= task.output == Resolution::Raw;
            store.compact(&catalog, task, true);
            check_gauges(&store, &expected);
            let keys: Vec<_> = store.blocks.keys().copied().collect();
            for at in
                prune_listed(store.listing(), &forever, START + HOUR, &BlockSet::new()).unwrap()
            {
                store.blocks.remove(&keys[at]);
                check_gauges(&store, &expected);
            }
            if steps < 3 {
                store.put(seal(rng.pick(&retry), 1));
                check_gauges(&store, &expected);
            }
            steps += 1;
            assert!(
                steps < 100,
                "every step rolls up or reduces the number of live inputs"
            );
        }
        assert!(merged);
    });
}

#[test]
fn short_epochs_and_interleaved_imports_merge() {
    for imports in [false, true] {
        let mut store = Store::default();
        let flushes: Vec<_> = (1..=32)
            .map(|epoch| {
                let mut f = correction(epoch.into(), 1, 100 + epoch, "a", epoch.into());
                f.ordinal = epoch;
                if imports && epoch % 2 == 0 {
                    f.source = Err(BlockHash {
                        high: 0,
                        low: epoch.into(),
                    });
                }
                f
            })
            .collect();
        for flush in &flushes {
            store.put(seal(flush, 20));
        }
        store.put(job(Resolution::OneMinute, &flushes).unwrap().unwrap());
        let catalog = store.catalog();
        assert_eq!(catalog.len(), 33);
        let tasks = catalog
            .plan_merges(&Limits::new(2, 2, 1 << 20).unwrap())
            .unwrap();
        assert_eq!(tasks.len(), 16);
        for task in tasks {
            store.compact(&catalog, &task, false);
        }
        let expected = &flushes.last().unwrap().facts.cells;
        check_gauges(&store, expected);
        let keys: Vec<_> = store.blocks.keys().copied().collect();
        let policy = Policy::new(retention(0, u64::MAX, u64::MAX));
        let gone = prune_listed(store.listing(), &policy, START + HOUR, &BlockSet::new()).unwrap();
        assert_eq!(gone.len(), 15);
        for at in gone {
            store.blocks.remove(&keys[at]);
        }
        check_gauges(&store, expected);
    }
}
#[test]
fn a_deferred_raw_input_breaks_the_run_without_stopping_later_merges() {
    let mut blocks: Vec<_> = (1..=4)
        .map(|i| listed_span(Resolution::Raw, i, i, 100 + i))
        .collect();
    let mut deferred = BlockSet::new();
    deferred.insert(blocks[1].hash).unwrap();
    blocks.push(listed_span(Resolution::OneMinute, 1, 4, 105));
    let catalog = Catalog::new(blocks).unwrap();
    let tasks = catalog
        .merge_available(&Limits::new(2, 4, 1 << 20).unwrap(), &deferred)
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].inputs, [2, 3]);
}

#[test]
fn an_import_cannot_be_batched_past_a_late_correction() {
    let mut import = correction(1, 1, 20, "b", 1);
    import.source = Err(BlockHash { high: 0, low: 1 });
    let flushes = [
        import,
        correction(3, 1, 30, "a", 5),
        correction(3, 2, 10, "a", 9),
    ];
    check_raw_plan(&flushes, &[1200, 1300, 1500], &[0, 1, 2]);
}

#[test]
#[ignore = "optimized builds only"]
fn plan_and_merge() {
    use std::{hint::black_box, time::Instant};
    let mut rows: Vec<_> = (1..=20_000)
        .map(|i| listed_span(Resolution::Raw, i, i, i * 1000))
        .collect();
    rows.push(listed_span(Resolution::OneMinute, 1, 20_000, 20_000_001));
    let start = Instant::now();
    let catalog = Catalog::new(rows).unwrap();
    let limits = Limits::new(8, 32, 1 << 24).unwrap();
    assert!(!black_box(catalog.plan_merges(&limits).unwrap()).is_empty());
    println!("cold_plan_us {}", start.elapsed().as_micros());
    let start = Instant::now();
    for _ in 0..20 {
        assert!(!black_box(catalog.plan_merges(&limits).unwrap()).is_empty());
    }
    println!("plan_us {}", start.elapsed().as_micros() / 20);
    let mut store = Store::default();
    for i in 1..=32 {
        let mut f = ring(8, i, i);
        for j in 0..1000 {
            f = f.cell("a", DEPTH, j, Cell::Level(i as i128));
        }
        store.put(seal(&f, 1000));
    }
    let catalog = store.catalog();
    let task = Task {
        output: Resolution::Raw,
        inputs: (0..32).collect(),
    };
    let start = Instant::now();
    for _ in 0..50 {
        black_box(store.run(&catalog, &task).unwrap().unwrap());
    }
    println!("merge_us {}", start.elapsed().as_micros() / 50);
}

#[test]
fn a_merge_cannot_cross_an_earlier_or_later_spanning_block() {
    for spans in [
        [(1, 5), (3, 3), (6, 6)],
        [(4, 4), (2, 6), (1, 1)],
        [(1, 1), (3, 3), (3, 3)],
    ] {
        let mut raw = vec![];
        for (id, ((first, last), (start, end))) in spans
            .into_iter()
            .zip([
                (0, 3_700_000),
                (3_800_000, 3_900_000),
                (3_600_000, 3_650_000),
            ])
            .enumerate()
        {
            let mut info = listed_span(Resolution::Raw, id as u64 + 1, id as u64 + 1, end);
            info.start_ms = START + start;
            info.written = Some(WriteSpan { first, last });
            raw.push(info);
        }
        raw.push(listed_span(Resolution::OneMinute, 1, 3, 4_000_000));
        let catalog = Catalog::new(raw).unwrap();
        let limits = Limits::new(2, 2, 1 << 20).unwrap();
        assert!(catalog.plan_merges(&limits).unwrap().is_empty());
        // End order is X, M, B. Neither direction can skip M.
        assert_eq!(
            catalog
                .job(&Task {
                    output: Resolution::Raw,
                    inputs: vec![0, 2]
                })
                .err(),
            Some(CompactError::Partial)
        );
    }
}

/// Strip a single-byte first ordinal and width, then hash the old directory
/// again. The payload of an unnumbered raw block is unchanged.
fn unnumbered(flush: &Flush) -> Block {
    let mut bytes = seal(flush, 20).bytes;
    let trailer = bytes.len() - 40;
    let len = u32::from_le_bytes(bytes[trailer..trailer + 4].try_into().unwrap());
    let start = trailer - len as usize;
    assert_eq!(&bytes[start..start + 3], &[3, 1, 0]);
    bytes.truncate(trailer);
    bytes.splice(start..start + 3, [0]);
    bytes.extend((len - 2).to_le_bytes());
    let hash = BlockHash::of(&[b"MB04".as_slice(), &bytes[start..]].concat()).unwrap();
    bytes.extend(hash.high.to_be_bytes());
    bytes.extend(hash.low.to_be_bytes());
    bytes.extend(b"MB04");
    Block { hash, bytes }
}

#[test]
fn unnumbered_gauges_compare_against_the_covering_rollup() {
    for (end, last) in [(20, 5), (MINUTE + 1, 9)] {
        let mut store = Store::default();
        let mut first = ring(7, 1, 1).cell("a", DEPTH, 5, Cell::Level(5));
        first.end_ms = START + 10;
        let mut second = ring(8, 1, 1).cell("a", DEPTH, 5, Cell::Level(9));
        second.end_ms = START + end;
        let limits = Limits::new(2, 8, 1 << 20).unwrap();
        for flush in [first, second] {
            store.put(unnumbered(&flush));
            let catalog = store.catalog();
            let task = catalog
                .plan_rollup(&limits, Resolution::OneMinute, u64::MAX)
                .unwrap()
                .unwrap();
            store.compact(&catalog, &task, false);
        }
        let facts = store.facts(Resolution::OneMinute);
        assert!(
            matches!(facts.cells.values().next(),Some(Cell::Rollup{count:1,last:v,..}) if *v==last)
        );
        let catalog = store.catalog();
        let inputs = (0..catalog.len())
            .filter(|&i| open(store.get(catalog.hash(i).unwrap())).resolution() == Resolution::Raw)
            .collect();
        assert_eq!(
            catalog
                .job(&Task {
                    output: Resolution::Raw,
                    inputs
                })
                .err(),
            Some(CompactError::Partial)
        );
        assert!(
            catalog
                .plan_merges(&limits)
                .unwrap()
                .iter()
                .all(|task| task.output != Resolution::Raw)
        );
    }
}

#[test]
fn raw_plans_skip_partially_repeated_sources_even_with_distinct_write_spans() {
    let mut rows = vec![];
    for (i, (first, last)) in [(1, 4), (3, 6), (7, 7), (8, 8)].into_iter().enumerate() {
        let mut row = listed_span(Resolution::Raw, first, last, 100 + i as u64);
        let ordinal = i as u64 + 1;
        row.written = Some(WriteSpan {
            first: ordinal,
            last: ordinal,
        });
        rows.push(row);
    }
    rows.push(listed_span(Resolution::OneMinute, 1, 8, 200));
    let catalog = Catalog::new(rows).unwrap();
    let tasks = catalog
        .plan_merges(&Limits::new(2, 8, 1000).unwrap())
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].inputs, vec![2, 3]);
    catalog.job(&tasks[0]).unwrap();
}

#[test]
fn an_entire_raw_plan_keeps_replacements_apart() {
    let mut store = Store::default();
    for (write, start, end) in [(1, 0, 3700), (3, 3800, 3900), (5, 0, 100), (7, 3600, 3650)] {
        let mut f = ring(7, write, write).cell("a", DEPTH, start * 1000, Cell::Level(write.into()));
        f.start_ms = START + start * 1000;
        f.end_ms = START + end * 1000;
        store.put(seal(&f, 20));
    }
    let limits = Limits::new(2, 8, 1 << 20).unwrap();
    let catalog = store.catalog();
    let minutes = catalog
        .plan_rollup(&limits, Resolution::OneMinute, u64::MAX)
        .unwrap()
        .unwrap();
    store.compact(&catalog, &minutes, false);
    let catalog = store.catalog();
    let tasks = catalog.plan_merges(&limits).unwrap();
    assert!(tasks.iter().any(|task| task.output == Resolution::Raw));
    for task in tasks {
        catalog.job(&task).unwrap();
        store.compact(&catalog, &task, false);
    }
    let after = store.listing();
    for (i, a) in after.iter().enumerate() {
        let Some(x) = a.written else { continue };
        for b in &after[..i] {
            let Some(y) = b.written else { continue };
            assert!(
                x.last < y.first
                    || y.last < x.first
                    || a.end_ms <= b.start_ms
                    || b.end_ms <= a.start_ms
            );
        }
    }
}

#[test]
fn only_publishable_raw_runs_can_block_an_adjacent_hour() {
    for byte_cut in [false, true] {
        let mut rows = vec![];
        let mut add = |first: u64, start: u64, end: u64| {
            let mut row = listed_span(Resolution::Raw, first, first, end * 1000);
            row.start_ms = START + start * 1000;
            rows.push(row);
        };
        add(1, 0, 3700);
        add(2, 3800, 3900);
        add(3, 0, 100);
        if byte_cut {
            add(4, 100, 200);
        }
        add(5, 3600, 3650);
        add(6, 3900, 3950);
        rows.push(listed_span(Resolution::OneMinute, 1, 6, 4_000_000));
        let catalog = Catalog::new(rows).unwrap();
        let limits = Limits::new(3, 8, if byte_cut { 80 } else { 1000 }).unwrap();
        let tasks = catalog.plan_merges(&limits).unwrap();
        assert_eq!(tasks.len(), 1);
        catalog.job(&tasks[0]).unwrap();
        let ends: Vec<_> = tasks[0]
            .inputs
            .iter()
            .map(|&at| catalog.hash(at).unwrap().high / 1000)
            .collect();
        // listed_span puts the end time in the high half of the hash.
        if byte_cut {
            assert_eq!(ends, [3700, 100]);
        } else {
            assert_eq!(ends, [3900, 3650, 3950]);
        }
    }
}

#[test]
fn rollup_merges_event_tallies_in_canonical_order_across_mixed_scopes() {
    let mut f1 = ring(7, 1, 1)
        .cell(
            "a/svc",
            0,
            1_000,
            Cell::Count {
                sum: 10,
                resets: 0,
                start: Some(START),
            },
        )
        .cell("m/svc", 4, 2_000, Cell::Level(42));
    f1.facts.events.insert(
        ("z/events".into(), 1, 1, 1),
        ("deploy".into(), START + 1_500, Labels::new(), vec![]),
    );
    f1.facts.events.insert(
        ("a/audit".into(), 1, 1, 2),
        ("login".into(), START + 2_500, Labels::new(), vec![]),
    );

    let mut f2 = ring(7, 2, 2)
        .cell(
            "a/svc",
            0,
            31_000,
            Cell::Count {
                sum: 25,
                resets: 1,
                start: Some(START + 30_000),
            },
        )
        .cell("m/svc", 4, 32_000, Cell::Level(99));
    f2.facts.events.insert(
        ("z/events".into(), 1, 1, 3),
        ("deploy".into(), START + 31_500, Labels::new(), vec![]),
    );

    let out = job(Resolution::OneMinute, &[f1, f2])
        .unwrap()
        .expect("1m rollup");
    let index = Index::open(&out.bytes, out.bytes.len() as u64).unwrap();
    let scopes: Vec<String> = (0..index.chunk_count())
        .map(|i| {
            let info = index.chunk_info(i).unwrap();
            index.text(info.scope).unwrap().to_string()
        })
        .collect();
    assert_eq!(scopes, vec!["a/audit", "a/svc", "m/svc", "z/events"]);
    let actual = read(&out.bytes, MOST_SAMPLES as usize);
    assert_eq!(actual.cells.len(), 4);
    assert_eq!(
        actual.cells.get(&(
            ("z/events".into(), "deploy".into(), Labels::new(), EVENTS),
            START + MINUTE - 1
        )),
        Some(&Cell::Count {
            sum: 2,
            resets: 0,
            start: None
        })
    );
    assert_eq!(
        actual.cells.get(&(
            ("a/audit".into(), "login".into(), Labels::new(), EVENTS),
            START + MINUTE - 1
        )),
        Some(&Cell::Count {
            sum: 1,
            resets: 0,
            start: None
        })
    );
    assert_eq!(
        actual.cells.get(&(name("a/svc", 0), START + MINUTE - 1)),
        Some(&Cell::Count {
            sum: 35,
            resets: 1,
            start: Some(START + 30_000)
        })
    );
    assert_eq!(
        actual.cells.get(&(name("m/svc", 4), START + MINUTE - 1)),
        Some(&Cell::Rollup {
            min: 42,
            max: 99,
            sum: 141,
            count: 2,
            last: 99,
            last_ts: START + 32_000,
            written: 2,
        })
    );
}

#[test]
fn disjoint_fast_path_splits_chunks_and_spills_cleanly_on_gauge_correction() {
    let mut f1 = ring(7, 1, 1);
    let mut f2 = ring(7, 2, 2);
    // 15 samples per block -> 30 total > chunk_samples(20) forces columnar split_columns.
    for i in 0..15u64 {
        let t1 = i * 1_000;
        let t2 = (15 + i) * 1_000;
        f1 = f1
            .cell(
                "a",
                0,
                t1,
                Cell::Count {
                    sum: i + 1,
                    resets: 0,
                    start: Some(START),
                },
            )
            .cell("a", 4, t1, Cell::Level((i as i128) * 4))
            .cell("a", 5, t1, Cell::Level((i as i128) * 2 + 1));
        f2 = f2
            .cell(
                "a",
                0,
                t2,
                Cell::Count {
                    sum: i + 10,
                    resets: 0,
                    start: Some(START),
                },
            )
            .cell("a", 4, t2, Cell::Level((15 + i as i128) * 4))
            .cell("a", 5, t2, Cell::Level((15 + i as i128) * 2 + 1));
    }
    let merged = job(Resolution::Raw, &[f1.clone(), f2.clone()])
        .unwrap()
        .expect("raw merge");
    let rolled = job(Resolution::OneMinute, &[f1, f2])
        .unwrap()
        .expect("1m rollup");
    let index = Index::open(&merged.bytes, merged.bytes.len() as u64).unwrap();
    // Each of the 3 series has 30 samples split across 2 chunks of at most 20 samples.
    assert_eq!(index.chunk_count(), 6);
    let raw_facts = read(&merged.bytes, MOST_SAMPLES as usize);
    assert_eq!(raw_facts.cells.len(), 90);
    let roll_facts = read(&rolled.bytes, MOST_SAMPLES as usize);
    assert_eq!(roll_facts.cells.len(), 3);
    assert_eq!(
        roll_facts.cells.get(&(name("a", 4), START + MINUTE - 1)),
        Some(&Cell::Rollup {
            min: 0,
            max: 29 * 4,
            sum: (0..30i128).map(|i| i * 4).sum(),
            count: 30,
            last: 29 * 4,
            last_ts: START + 29_000,
            written: 2,
        })
    );
}

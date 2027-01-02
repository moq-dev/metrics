#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use fuzz::{Parity, Rng, mutate};
use metrics_live::*;
use std::collections::{BTreeMap, BTreeSet};

const NOW: u64 = 1_000_000;

const FOLDED: u8 = 1;
const EXCLUDED: u8 = 2;
const SHED: u8 = 4;
const LAGGED: u8 = 8;
const MISMATCH: u8 = 16;

fn finite(value: f64) -> Finite {
    Finite::new(value).expect("finite")
}

fn integer(value: u64) -> SampleValue {
    SampleValue::Counter(CounterValue::Integer(value))
}

fn float(value: f64) -> SampleValue {
    SampleValue::Counter(CounterValue::Float(NonNegativeFinite::new(value).unwrap()))
}

fn gauge(value: f64) -> SampleValue {
    SampleValue::Gauge(GaugeValue::Float(finite(value)))
}

fn histogram(scale: i8, sum: f64, runs: &[(i32, u64)]) -> ExpHistogram {
    let runs: Vec<_> = runs
        .iter()
        .map(|&(offset, count)| BucketRun { offset, count })
        .collect();
    let total = runs.iter().map(|run| run.count).sum();
    ExpHistogram::from_runs(
        Scale::new(scale).unwrap(),
        BucketLimit::new(160).unwrap(),
        NonNegativeFinite::new(0.0).unwrap(),
        0,
        &runs,
        &[],
        total,
        finite(sum),
        None,
    )
    .expect("histogram")
}

fn labels(pairs: &[(&str, &str)]) -> Labels {
    let mut labels = Labels::empty();
    for (key, value) in pairs {
        labels.insert(key, value).expect("valid label");
    }
    labels
}

fn clock(unix_ms: u64) -> CollectorTime {
    CollectorTime::new(unix_ms)
}

fn roomy() -> LimitsConfig {
    LimitsConfig::new(32_000_000, 256, 64, 32)
}

/// So few places that much of the traffic is folded.
fn narrow() -> LimitsConfig {
    let mut config = LimitsConfig::new(16_000_000, 16, 4, 3);
    config.max_prefixes = 24;
    config.max_tenants = 3;
    config.max_label_values = 2;
    config
}

/// A ring, an engine that follows it, and an emitter that numbers its batches.
struct Fixture {
    ring: HotRing,
    /// Gets the same as `ring`, but has room for more points.
    truth: Option<HotRing>,
    engine: Engine,
    source: Source,
    run: u128,
    sent: u64,
    now: u64,
}

impl Fixture {
    fn new(limits: LimitsConfig, live: LiveConfig) -> Fixture {
        let limits = Limits::new(limits).expect("limits that agree");
        let ring = HotRing::new(limits, new_seed(11, 12).unwrap(), clock(NOW)).unwrap();
        let engine = Engine::new(&ring, live, new_seed(13, 14).unwrap()).unwrap();
        Fixture {
            ring,
            truth: None,
            engine,
            source: Source::new(1, Grant::root(), PrincipalRole::System, Labels::empty()),
            run: 1,
            sent: 0,
            now: NOW,
        }
    }

    fn roomy() -> Fixture {
        Fixture::new(roomy(), LiveConfig::new())
    }

    fn batch(&mut self) -> Batch {
        self.sent += 1;
        Batch::new(RunId::new(self.run).unwrap(), self.sent)
    }

    fn ingest(&mut self, batch: &Batch) -> CommitSummary {
        if let Some(truth) = &mut self.truth {
            truth.ingest(clock(self.now), &self.source, batch);
        }
        match self.ring.ingest(clock(self.now), &self.source, batch) {
            IngestOutcome::Committed(summary) => summary,
            other => panic!("not committed: {other:?}"),
        }
    }

    fn send(
        &mut self,
        at: u64,
        scope: &str,
        name: &str,
        pairs: &[(&str, &str)],
        kind: SeriesKind,
        value: SampleValue,
    ) -> CommitSummary {
        let start = match kind {
            SeriesKind::CumulativeCounterInt => Some(1),
            _ => None,
        };
        let mut batch = self.batch();
        let sample = MetricSample::new_typed(at, scope, name, labels(pairs), kind, start, value);
        batch.push_sample(sample.expect("sample")).expect("room");
        self.ingest(&batch)
    }

    fn count(&mut self, scope: &str, name: &str, pairs: &[(&str, &str)], value: u64) {
        let kind = SeriesKind::DeltaCounterInt { window_ms: 1000 };
        self.send(self.now, scope, name, pairs, kind, integer(value));
    }

    fn gauge(&mut self, scope: &str, name: &str, pairs: &[(&str, &str)], value: f64) {
        self.send(
            self.now,
            scope,
            name,
            pairs,
            SeriesKind::GaugeFloat,
            gauge(value),
        );
    }

    fn end(&mut self, scope: &str, name: &str, pairs: &[(&str, &str)]) {
        let kind = SeriesKind::UntypedEndOfSeries;
        self.send(self.now, scope, name, pairs, kind, SampleValue::EndOfSeries);
    }

    fn event(&mut self, seq: u64, scope: &str, kind: &str, pairs: &[(&str, &str)]) {
        let mut batch = self.batch();
        let mut event = Event::new(seq, self.now, scope, kind, labels(pairs)).unwrap();
        event.push_field("reason", "because").unwrap();
        batch.push_event(event).unwrap();
        self.ingest(&batch);
    }

    fn subscribe(&mut self, query: &str) -> Result<ViewId, QueryError> {
        subscribe_query(
            &mut self.engine,
            &mut self.ring,
            clock(self.now),
            query,
            Grant::root(),
        )
    }

    fn view(&mut self, query: &str) -> (ViewId, Reader) {
        let id = self
            .subscribe(query)
            .unwrap_or_else(|error| panic!("{query}: {error:?}"));
        (id, Reader::default())
    }

    fn advance(&mut self) {
        self.engine
            .advance(&mut self.ring, clock(self.now))
            .unwrap();
    }

    fn sweep(&mut self) {
        self.ring.sweep(clock(self.now)).unwrap();
        if let Some(truth) = &mut self.truth {
            truth.sweep(clock(self.now)).unwrap();
        }
    }

    fn due(&self) -> Vec<ViewId> {
        let first = self.engine.next_due(None);
        std::iter::successors(first, |id| self.engine.next_due(Some(*id))).collect()
    }

    /// Lets a long time go by, in steps that the ring takes for the clock of a sound host.
    fn sleep(&mut self, ms: u64) {
        for _ in 0..20 {
            self.now += ms / 20;
            self.ring.sweep(clock(self.now)).unwrap();
        }
    }

    /// Goes on to a time, and lets the reader have the next frame.
    fn tick(&mut self, later: u64, id: ViewId, reader: &mut Reader) -> Result<u8, QueryError> {
        self.now += later;
        self.advance();
        let bytes = self.engine.frame(id)?;
        reader.read(&bytes);
        Ok(reader.quality)
    }

    /// What a view that is made now from the ring alone says.
    fn fresh(&mut self, query: &str, live: LiveConfig) -> Result<Reader, QueryError> {
        let mut engine = Engine::new(&self.ring, live, new_seed(77, 78).unwrap()).unwrap();
        let grant = Grant::root();
        let id = subscribe_query(&mut engine, &mut self.ring, clock(self.now), query, grant)?;
        let mut reader = Reader::default();
        reader.read(&engine.frame(id)?);
        Ok(reader)
    }
}

/// One value of a group key. Nothing for a folded one.
type Key = Option<String>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Seen {
    cursor: u64,
    timestamp_ms: u64,
    emitter_id: u64,
    run_id: u128,
    seq: u64,
    scope: String,
    kind: String,
    labels: Vec<(String, String)>,
    fields: Vec<(String, String)>,
}

/// Follows the frames of a view as someone does who only gets those.
#[derive(Default)]
struct Reader {
    rows: BTreeMap<u32, (Vec<Key>, Option<f64>)>,
    events: Vec<Seen>,
    next: Option<u64>,
    quality: u8,
    keyframes: u32,
    is_keyframe: bool,
    mismatched: u32,
    folded: u32,
    excluded: u32,
    /// Rows and events of the last frame alone.
    fresh: usize,
}

impl Reader {
    fn read(&mut self, bytes: &[u8]) {
        let frame = Frame::decode(bytes).expect("a frame of the engine");
        let meta = frame.meta();
        assert_eq!(meta.sequence, self.next.unwrap_or(meta.sequence), "a gap");
        assert!(meta.is_keyframe || self.next.is_some(), "no first keyframe");
        self.next = Some(meta.sequence + 1);
        self.quality = meta.quality.bits();
        self.is_keyframe = meta.is_keyframe;
        (self.mismatched, self.folded, self.excluded) =
            (meta.mismatched, meta.folded, meta.excluded);
        self.fresh = frame.row_count() as usize;
        if meta.is_keyframe {
            self.keyframes += 1;
            self.rows.clear();
            self.events.clear();
        }
        if meta.kind == FrameKind::Events {
            self.events
                .extend((0..frame.row_count()).map(|row| event_of(&frame, row)));
            return;
        }
        for index in 0..frame.removed_count() {
            let id = frame.removed_id(index).unwrap();
            assert!(self.rows.remove(&id).is_some(), "{id} was removed twice");
        }
        for row in 0..frame.row_count() {
            let id = frame.row_id(row).unwrap();
            let value = frame.row_value(row).map(|value| value.get());
            if row >= frame.named_count() {
                self.rows.get_mut(&id).expect("a row that is here").1 = value;
                continue;
            }
            let key = |column| {
                let text = frame.row_key(row, column).map(str::to_owned);
                assert_eq!(text.is_none(), frame.row_key_folded(row, column).unwrap());
                text
            };
            let keys = (0..frame.column_count()).map(key).collect();
            let old = self.rows.insert(id, (keys, value));
            assert!(old.is_none(), "{id} was named twice");
        }
    }

    fn table(&self) -> BTreeMap<Vec<Key>, Option<f64>> {
        let table: BTreeMap<_, _> = self.rows.values().cloned().collect();
        assert_eq!(table.len(), self.rows.len(), "two rows of one name");
        table
    }

    /// The value of the row whose only key is this.
    fn of(&self, key: &str) -> Option<f64> {
        *self
            .table()
            .get(&vec![Some(key.to_owned())])
            .unwrap_or_else(|| panic!("no {key} in {:?}", self.table()))
    }

    fn only(&self) -> Option<f64> {
        assert_eq!(self.rows.len(), 1);
        self.rows.values().next().unwrap().1
    }

    fn names(&self) -> Vec<String> {
        self.table()
            .into_keys()
            .map(|key| key[0].clone().unwrap_or("(folded)".to_owned()))
            .collect()
    }
}

fn event_of(frame: &Frame, row: u32) -> Seen {
    let text = |value: Option<&str>| value.expect("text").to_owned();
    Seen {
        cursor: frame.event_cursor(row).unwrap(),
        timestamp_ms: frame.event_timestamp_ms(row).unwrap(),
        emitter_id: frame.event_emitter_id(row).unwrap(),
        run_id: frame.event_run_id(row).unwrap(),
        seq: frame.event_seq(row).unwrap(),
        scope: text(frame.event_scope(row)),
        kind: text(frame.event_kind(row)),
        labels: (0..frame.event_label_count(row).unwrap())
            .map(|at| {
                (
                    text(frame.event_label_key(row, at)),
                    text(frame.event_label_value(row, at)),
                )
            })
            .collect(),
        fields: (0..frame.event_field_count(row).unwrap())
            .map(|at| {
                (
                    text(frame.event_field_key(row, at)),
                    text(frame.event_field_value(row, at)),
                )
            })
            .collect(),
    }
}

// What a query means, worked out from all that is in the ring, without any code of the engine.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Rate {
    Raw,
    Rate(u64),
    Increase(u64),
    Delta(u64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Aggregate {
    Sum,
    Avg,
    Min,
    Max,
    Count,
    Distinct,
    Quantile(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum GroupBy {
    Region,
    User,
    Prefix(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Selector {
    Exact,
    Direct,
    Recursive,
}

#[derive(Clone, Debug)]
struct Query {
    prefix: &'static str,
    selector: Selector,
    name: &'static str,
    /// A label and the value that it has or doesn't have.
    filter: Option<(&'static str, bool, &'static str)>,
    rate: Rate,
    aggregate: Aggregate,
    group_by: Vec<GroupBy>,
    /// How many, and whether by value.
    top: Option<(usize, bool)>,
    stale_ms: u64,
}

impl Query {
    fn text(&self) -> String {
        let selector = match self.selector {
            Selector::Exact => "",
            Selector::Direct => "/*",
            Selector::Recursive => "/**",
        };
        let mut text = format!("metrics('{}{selector}', '{}')", self.prefix, self.name);
        if let Some((key, is_equal, value)) = self.filter {
            text += &format!(
                " | where {key} {} '{value}'",
                if is_equal { "==" } else { "!=" }
            );
        }
        text += &match self.rate {
            Rate::Raw => " | raw".to_owned(),
            Rate::Rate(ms) => format!(" | rate({ms}ms)"),
            Rate::Increase(ms) => format!(" | increase({ms}ms)"),
            Rate::Delta(ms) => format!(" | delta({ms}ms)"),
        };
        text += &match self.aggregate {
            Aggregate::Sum => " | sum".to_owned(),
            Aggregate::Avg => " | avg".to_owned(),
            Aggregate::Min => " | min".to_owned(),
            Aggregate::Max => " | max".to_owned(),
            Aggregate::Count => " | count".to_owned(),
            Aggregate::Distinct => " | count_distinct(user)".to_owned(),
            Aggregate::Quantile(milli) => {
                format!(" | histogram_quantile({})", f64::from(milli) / 1e6)
            }
        };
        if !self.group_by.is_empty() {
            let keys: Vec<_> = self
                .group_by
                .iter()
                .map(|key| match key {
                    GroupBy::Region => "region".to_owned(),
                    GroupBy::User => "user".to_owned(),
                    GroupBy::Prefix(depth) => format!("prefix({depth})"),
                })
                .collect();
            text += &format!(" by ({})", keys.join(", "));
        }
        if let Some((k, by_value)) = self.top {
            text += &format!(" | topk({k}, {})", if by_value { "value" } else { "key" });
        }
        text + &format!(" | stale {}ms", self.stale_ms)
    }

    fn random(rng: &mut Rng) -> Query {
        let name = *rng.pick(&["bytes", "bytes", "load", "latency", "mixed"]);
        let window = 1000 * (1 + rng.below(4));
        let (rate, aggregates): (Rate, &[Aggregate]) = match name {
            "latency" => (
                Rate::Increase(window),
                &[
                    Aggregate::Sum,
                    Aggregate::Count,
                    Aggregate::Quantile(500_000),
                    Aggregate::Quantile(990_000),
                ],
            ),
            _ => (
                match (name, rng.below(2)) {
                    ("load", 0) => Rate::Raw,
                    ("load", _) => Rate::Delta(window),
                    (_, 0) => Rate::Rate(window),
                    _ => Rate::Increase(window),
                },
                &[
                    Aggregate::Sum,
                    Aggregate::Avg,
                    Aggregate::Min,
                    Aggregate::Max,
                    Aggregate::Count,
                    Aggregate::Distinct,
                ],
            ),
        };
        let mut group_by = vec![];
        for key in [
            GroupBy::Region,
            GroupBy::User,
            GroupBy::Prefix(rng.below(3) as usize + 1),
        ] {
            if rng.one_in(3) {
                group_by.push(key);
            }
        }
        let top = match rng.below(2) == 0 && !group_by.is_empty() {
            true => Some((1 + rng.below(3) as usize, rng.one_in(2))),
            false => None,
        };
        Query {
            prefix: *rng.pick(&["cdn", "cdn", "cdn/a", "cdn/a/one", "edge"]),
            selector: *rng.pick(&[
                Selector::Exact,
                Selector::Direct,
                Selector::Recursive,
                Selector::Recursive,
            ]),
            name,
            filter: *rng.pick(&[
                None,
                None,
                Some(("region", true, "eu")),
                Some(("region", false, "us")),
                Some(("user", false, "u1")),
            ]),
            rate,
            aggregate: *rng.pick(aggregates),
            group_by,
            top,
            stale_ms: 1000 * (1 + rng.below(8)),
        }
    }
}

/// What a query should say: every group, and the rest of the frame.
struct Answer {
    rows: BTreeMap<Vec<Key>, Option<f64>>,
    quality: u8,
    mismatched: u32,
    usable: u32,
    excluded: u32,
}

enum Points {
    Numbers(Vec<(u64, f64)>),
    Histograms(Vec<(u64, HistogramSummary, Vec<BucketRun>)>),
}

struct Group {
    /// What each counter or gauge counts for, or nothing without points in its window.
    values: Vec<Option<f64>>,
    histograms: Vec<(HistogramSummary, Vec<BucketRun>)>,
    users: BTreeSet<String>,
}

fn segments(scope: &str) -> usize {
    scope.split('/').count()
}

fn is_below(prefix: &str, scope: &str) -> bool {
    scope == prefix
        || scope
            .strip_prefix(prefix)
            .is_some_and(|it| it.starts_with('/'))
}

/// When refusals expire in the selected prefixes and in their ancestors within this tenant.
fn refusal_horizon(query: &Query) -> u64 {
    let window = match query.rate {
        Rate::Raw => 0,
        Rate::Rate(ms) | Rate::Increase(ms) | Rate::Delta(ms) => ms,
    };
    window.max(query.stale_ms)
}

fn tenant_until(ring: &HotRing, query: &Query) -> u64 {
    let selector = ScopeSelector::new(ScopeKind::Recursive, query.prefix).unwrap();
    ring.tenant_loss(&selector, false)
        .at
        .map_or(0, |at| at + refusal_horizon(query))
}

fn refused_until(ring: &HotRing, query: &Query) -> (u64, u64) {
    let horizon = refusal_horizon(query);
    let until = |prefix| {
        ring.last_cardinality_drop_ms(prefix)
            .map_or(0, |at| at + horizon)
    };
    let tenant = tenant_until(ring, query);
    let parts: Vec<_> = query.prefix.split('/').collect();
    let above = (1..parts.len()).rev().map(|count| parts[..count].join("/"));
    let above = above
        .filter_map(|scope| ring.find_prefix(&scope))
        .map(until)
        .chain([tenant])
        .max()
        .unwrap_or(0);
    let Some(top) = ring.find_prefix(query.prefix) else {
        return (0, above);
    };
    let mut selected = 0;
    let mut open = vec![(top, query.selector != Selector::Exact)];
    while let Some((prefix, is_deep)) = open.pop() {
        selected = selected.max(until(prefix));
        if is_deep {
            let children =
                std::iter::successors(ring.first_child(prefix), |at| ring.next_sibling(*at));
            open.extend(children.map(|child| (child, query.selector == Selector::Recursive)));
        }
    }
    (selected, above)
}

/// Everything the ring has, in no order that anything here depends on.
fn batch_of(ring: &HotRing, query: &Query, now: u64) -> Answer {
    let window = match query.rate {
        Rate::Raw => None,
        Rate::Rate(ms) | Rate::Increase(ms) | Rate::Delta(ms) => Some(ms),
    };
    let horizon = window.unwrap_or(0).max(query.stale_ms);
    let mut groups: BTreeMap<Vec<Key>, Group> = BTreeMap::new();
    let mut answer = Answer {
        rows: BTreeMap::new(),
        quality: 0,
        mismatched: 0,
        usable: 0,
        excluded: 0,
    };
    let keys = std::iter::successors(ring.next_series(None), |key| ring.next_series(Some(*key)));
    for key in keys.filter(|key| ring.series_name(*key) == Some(query.name)) {
        let scope = ring.series_scope(key).unwrap();
        let class = ring.series_class(key).unwrap();
        let is_overflow = class != SeriesClass::Exact;
        let known: BTreeMap<String, Key> = (0..ring.series_label_count(key).unwrap())
            .map(|at| {
                let value = match ring.series_label_folded(key, at).unwrap() {
                    true => None,
                    false => ring.series_label_value(key, at).map(str::to_owned),
                };
                (ring.series_label_key(key, at).unwrap().to_owned(), value)
            })
            .collect();
        // The value, or the empty text without the label. Nothing if it isn't known.
        let label = |name: &str| match known.get(name) {
            Some(value) => value.clone(),
            None if class == SeriesClass::Overflow(OverflowClass::CatchAll) => None,
            None => Some(String::new()),
        };
        let depth = segments(query.prefix);
        let is_selected = !scope.is_empty()
            && is_below(query.prefix, scope)
            && match query.selector {
                Selector::Recursive => true,
                Selector::Exact => !is_overflow && scope == query.prefix,
                Selector::Direct if is_overflow => scope == query.prefix,
                Selector::Direct => segments(scope) == depth + 1,
            };
        // Its samples can be from scopes below its own.
        let may_have_some = is_overflow
            && (scope.is_empty()
                || is_below(scope, query.prefix)
                || (query.selector == Selector::Direct
                    && is_below(query.prefix, scope)
                    && segments(scope) == depth + 1));
        if !is_selected && !may_have_some {
            continue;
        }
        let mut is_certain = is_selected;
        if let Some((name, is_equal, wanted)) = query.filter {
            match label(name) {
                None => is_certain = false,
                Some(value) if value.is_empty() || (value == wanted) != is_equal => continue,
                Some(_) => (),
            }
        }
        let kind = ring.series_kind(key).unwrap();
        let is_histogram = matches!(
            kind,
            StreamKind::DeltaHistogram | StreamKind::CumulativeHistogram
        );
        let is_gauge = matches!(kind, StreamKind::GaugeInteger | StreamKind::GaugeFloat);
        let has_meaning = match query.rate {
            Rate::Raw | Rate::Delta(_) => is_gauge,
            Rate::Rate(_) => !is_gauge && !is_histogram,
            Rate::Increase(_) => !is_gauge,
        } && match query.aggregate {
            Aggregate::Quantile(_) => is_histogram,
            Aggregate::Sum | Aggregate::Count => true,
            _ => !is_histogram,
        };
        if !has_meaning {
            answer.mismatched += u32::from(is_certain);
            continue;
        }

        let times: Vec<_> = (0..ring.series_point_count(key).unwrap())
            .map(|at| (at, ring.point_timestamp_ms(key, at).unwrap()))
            .collect();
        if !is_certain {
            if times.iter().any(|(_, at)| at + horizon > now) {
                answer.excluded += 1;
            }
            continue;
        }
        answer.usable += 1;
        let is_end = |at: u32| ring.point_kind(key, at) == Some(PointKind::EndOfSeries);
        let past = times.iter().filter(|(_, time)| *time <= now);
        let ended = past
            .clone()
            .filter(|(at, _)| is_end(*at))
            .map(|it| it.1)
            .max();
        let mut points: Vec<_> = past
            .filter(|(at, time)| !is_end(*at) && ended.is_none_or(|ended| *time > ended))
            .collect();
        points.sort_by_key(|(_, time)| *time);
        if points
            .last()
            .is_none_or(|(_, time)| time + query.stale_ms <= now)
        {
            continue;
        }
        if is_overflow {
            answer.quality |= FOLDED;
        }
        points.retain(|(_, time)| window.is_none_or(|window| time + window > now));
        let points = match is_histogram {
            true => Points::Histograms(
                points
                    .iter()
                    .map(|(at, time)| {
                        let summary = ring.point_histogram(key, *at).unwrap();
                        let runs = (0..summary.positive_runs)
                            .map(|run| ring.point_positive_run(key, *at, run).unwrap())
                            .collect();
                        (*time, summary, runs)
                    })
                    .collect(),
            ),
            false => Points::Numbers(
                points
                    .iter()
                    .map(|(at, time)| {
                        let value = match (ring.point_counter(key, *at), ring.point_gauge(key, *at))
                        {
                            (Some(CounterValue::Integer(value)), _) => value as f64,
                            (Some(CounterValue::Float(value)), _) => value.get(),
                            (_, Some(GaugeValue::Integer(value))) => value as f64,
                            (_, Some(GaugeValue::Float(value))) => value.get(),
                            _ => panic!("a point without a value"),
                        };
                        (*time, value)
                    })
                    .collect(),
            ),
        };
        let name: Vec<Key> = query
            .group_by
            .iter()
            .map(|by| match by {
                GroupBy::Region => label("region"),
                GroupBy::User => label("user"),
                GroupBy::Prefix(more) => {
                    let parts: Vec<_> = scope.split('/').take(depth + more).collect();
                    match is_overflow && parts.len() < depth + more {
                        true => None,
                        false => Some(parts.join("/")),
                    }
                }
            })
            .collect();
        let group = groups.entry(name).or_insert_with(|| Group {
            values: vec![],
            histograms: vec![],
            users: BTreeSet::new(),
        });
        match label("user") {
            Some(user) if user.is_empty() => (),
            // All folded values are one.
            user => drop(group.users.insert(user.unwrap_or("(folded)".to_owned()))),
        }
        match points {
            Points::Histograms(points) => group
                .histograms
                .extend(points.into_iter().map(|(_, summary, runs)| (summary, runs))),
            Points::Numbers(points) => group.values.push(match query.rate {
                Rate::Raw => Some(points.last().unwrap().1),
                Rate::Delta(_) => points
                    .first()
                    .map(|first| points.last().unwrap().1 - first.1),
                // The inputs are eighths. Accumulate them before applying the
                // rate so the scan never has to undo a rounded division.
                Rate::Increase(_) | Rate::Rate(_) => {
                    Some(points.iter().fold(0.0, |sum, it| sum + it.1))
                }
            }),
        }
    }
    if answer.excluded > 0 {
        answer.quality |= EXCLUDED;
    }
    if answer.mismatched > 0 {
        answer.quality |= MISMATCH;
    }
    for (name, group) in groups {
        let numbers = group.values.iter().flatten().copied();
        let scale = |sum: f64| match query.rate {
            Rate::Rate(ms) => sum * 1000.0 / ms as f64,
            _ => sum,
        };
        let scaled = scale(numbers.clone().fold(0.0, |sum, value| sum + value));
        let observed = group.histograms.iter();
        let value = match query.aggregate {
            Aggregate::Sum => {
                Some(scaled + observed.map(|(summary, _)| summary.sum.get()).sum::<f64>())
            }
            Aggregate::Avg => Some(scaled / group.values.len() as f64),
            Aggregate::Min => numbers.map(scale).reduce(f64::min),
            Aggregate::Max => numbers.map(scale).reduce(f64::max),
            Aggregate::Count => Some(
                group.values.len() as f64
                    + observed
                        .map(|(summary, _)| summary.count as f64)
                        .sum::<f64>(),
            ),
            Aggregate::Distinct => Some(group.users.len() as f64),
            Aggregate::Quantile(milli) => quantile(&group.histograms, milli),
        };
        answer.rows.insert(name, value);
    }
    answer
}

fn quantile(parts: &[(HistogramSummary, Vec<BucketRun>)], milli: u32) -> Option<f64> {
    let mut merged: Option<ExpHistogram> = None;
    for (summary, runs) in parts {
        let one = ExpHistogram::from_runs(
            Scale::new(summary.scale).unwrap(),
            BucketLimit::new(160).unwrap(),
            NonNegativeFinite::new(summary.zero_threshold.get()).unwrap(),
            summary.zero_count,
            runs,
            &[],
            summary.count,
            finite(0.0),
            None,
        )
        .unwrap();
        match &mut merged {
            Some(merged) => merged.merge(&one).unwrap(),
            None => merged = Some(one),
        }
    }
    let value = merged?.quantile(finite(f64::from(milli) / 1e6)).unwrap();
    value.map(|value| value.get())
}

/// Holds what a reader has against the batch answer.
fn check(query: &Query, got: &BTreeMap<Vec<Key>, Option<f64>>, want: &Answer, what: &str) {
    let context = || {
        format!(
            "{what}: {}\ngot  {got:?}\nwant {:?}",
            query.text(),
            want.rows
        )
    };
    for (name, value) in got {
        let expected = want.rows.get(name);
        assert!(expected.is_some(), "no group {name:?}: {}", context());
        assert_eq!(
            value.map(f64::to_bits),
            expected.unwrap().map(f64::to_bits),
            "{name:?}: {}",
            context()
        );
    }
    let Some((k, by_value)) = query.top else {
        assert_eq!(got.len(), want.rows.len(), "{}", context());
        return;
    };
    assert_eq!(got.len(), want.rows.len().min(k), "{}", context());
    if !by_value {
        // A folded value comes after every text.
        let order = |name: &Vec<Key>| -> Vec<(bool, Key)> {
            name.iter().map(|it| (it.is_none(), it.clone())).collect()
        };
        let mut names: Vec<_> = want.rows.keys().collect();
        names.sort_by_key(|name| order(name));
        let mut had: Vec<_> = got.keys().collect();
        had.sort_by_key(|name| order(name));
        assert_eq!(had, names[..had.len()], "{}", context());
        return;
    }
    // Groups of the same value can stand for each other. Those without one come last.
    let sorted = |values: Vec<Option<f64>>| {
        let mut values: Vec<_> = values
            .into_iter()
            .map(|it| it.unwrap_or(f64::NEG_INFINITY))
            .collect();
        values.sort_by(|a, b| b.total_cmp(a));
        values
    };
    let (had, all) = (
        sorted(got.values().copied().collect()),
        sorted(want.rows.values().copied().collect()),
    );
    for (one, two) in had.iter().zip(&all) {
        assert_eq!(one.to_bits(), two.to_bits(), "{}", context());
    }
}

const SCOPES: [&str; 7] = [
    "cdn",
    "cdn/a",
    "cdn/a/one",
    "cdn/a/two",
    "cdn/b/one",
    "cdn/c/x/y",
    "edge",
];

/// Sends something that any of the queries may be about. Amounts are eighths, so their sums are exact in any order.
fn random_sample(
    rng: &mut Rng,
    batch: &mut Batch,
    now: u64,
    totals: &mut BTreeMap<String, u64>,
    is_crowded: bool,
) {
    let scope = *rng.pick(if is_crowded { &SCOPES[1..2] } else { &SCOPES });
    let mut pairs = vec![];
    if !rng.one_in(5) {
        pairs.push((
            "region",
            *rng.pick(if is_crowded {
                &["eu"]
            } else {
                &["eu", "us", "ap"]
            }),
        ));
    }
    if !is_crowded && rng.one_in(2) {
        pairs.push(("user", *rng.pick(&["u1", "u2", "u3", "u4", "__other__"])));
    }
    let eighths = rng.below(8000) as f64 / 8.0;
    let at = match rng.below(10) {
        0 => now - rng.below(3000),
        1 => now + rng.below(2000),
        _ => now - rng.below(100),
    };
    let window_ms = 1000;
    let whole = rng.below(1000);
    let (name, kind, start, value) = match rng.below(12) {
        0 | 1 => (
            "bytes",
            SeriesKind::DeltaCounterInt { window_ms },
            None,
            integer(whole),
        ),
        2 => (
            "bytes",
            SeriesKind::DeltaCounterFloat { window_ms },
            None,
            float(eighths),
        ),
        3 | 4 => {
            // Now and then the emitter starts over, which the ring sees by the smaller total and the later start.
            let total = totals.entry(format!("{scope} {pairs:?}")).or_insert(0);
            *total = if rng.one_in(6) { whole } else { *total + whole };
            let start = if *total == whole { now - 1 } else { 1 };
            (
                "bytes",
                SeriesKind::CumulativeCounterInt,
                Some(start),
                integer(*total),
            )
        }
        5 => (
            "load",
            SeriesKind::GaugeInt,
            None,
            SampleValue::Gauge(GaugeValue::Integer(whole as i64 - 500)),
        ),
        6 | 7 => ("load", SeriesKind::GaugeFloat, None, gauge(500.0 - eighths)),
        8 | 9 => (
            "latency",
            SeriesKind::DeltaHistogram { window_ms },
            None,
            SampleValue::Histogram(histogram(
                *rng.pick(&[3, 3, 4, 2, 0]),
                eighths,
                &[
                    (rng.below(20) as i32, 1 + rng.below(9)),
                    (25 + rng.below(20) as i32, 1 + rng.below(9)),
                ],
            )),
        ),
        10 if scope.starts_with("cdn/a") => ("mixed", SeriesKind::GaugeFloat, None, gauge(eighths)),
        10 => (
            "mixed",
            SeriesKind::DeltaCounterInt { window_ms },
            None,
            integer(whole),
        ),
        _ => (
            *rng.pick(&["bytes", "load", "latency"]),
            SeriesKind::UntypedEndOfSeries,
            None,
            SampleValue::EndOfSeries,
        ),
    };
    let at = if kind == SeriesKind::CumulativeCounterInt {
        now
    } else {
        at
    };
    let sample = MetricSample::new_typed(at, scope, name, labels(&pairs), kind, start, value);
    batch.push_sample(sample.expect("sample")).expect("room");
}

/// `can_miss` is for rings and views without room for all points. A second ring then knows what is missing.
fn follow_random_traffic(
    rng: &mut Rng,
    limits: LimitsConfig,
    can_miss: bool,
    seen: &mut [u32; 10],
) {
    let is_lagging = rng.one_in(4);
    let mut limits = limits;
    limits.idle_ttl_ms = 9_000;
    limits.window_ms = 60_000;
    if is_lagging {
        limits.max_deltas = 8;
    }
    let mut live = LiveConfig::new();
    live.keyframe_every = 1 + rng.below(5) as u32;
    let truth = Limits::new(limits).unwrap();
    if can_miss {
        limits.max_points_per_series = *rng.pick(&[4, 8, 900]);
        live.max_points_per_series = *rng.pick(&[4, 8, 900]);
    }
    let mut f = Fixture::new(limits, live);
    if can_miss {
        let seed = new_seed(11, 12).unwrap();
        f.truth = Some(HotRing::new(truth, seed, clock(NOW)).unwrap());
    }
    let mut totals = BTreeMap::new();
    // A running view remembers refusals even after the ring prunes the whole tenant.
    let mut views: Vec<(Query, ViewId, Reader, u64)> = vec![];
    let advance = |f: &mut Fixture, views: &mut [(Query, ViewId, Reader, u64)]| {
        let lagged = f.ring.is_lagged();
        f.advance();
        let due = f.due();
        for (query, id, _, until) in views {
            if lagged || due.contains(id) {
                let (selected, above) = refused_until(&f.ring, query);
                let current = selected.max(above);
                *until = (*until).max(current);
            } else {
                *until = (*until).max(tenant_until(&f.ring, query));
            }
        }
        (lagged, due)
    };
    for step in 0..40 {
        if views.len() < 8 {
            let query = Query::random(rng);
            match f.subscribe(&query.text()) {
                Ok(id) if views.iter().all(|view| view.1 != id) => {
                    let (selected, above) = refused_until(&f.ring, &query);
                    views.push((query, id, Reader::default(), selected.max(above)));
                }
                Ok(id) => assert!(f.engine.unsubscribe(id)),
                Err(error) => assert_eq!(error, QueryError::TypeMismatch, "{}", query.text()),
            }
        }
        for _ in 0..rng.below(4) {
            let mut batch = f.batch();
            for _ in 0..1 + rng.below(if can_miss { 24 } else { 6 }) {
                random_sample(rng, &mut batch, f.now, &mut totals, can_miss);
            }
            f.ingest(&batch);
            if rng.one_in(3) {
                f.now += rng.below(300);
                advance(&mut f, &mut views);
            }
        }
        f.now += match rng.below(12) {
            0 => rng.below(12_000),
            1 => 0,
            _ => rng.below(1200),
        };
        if rng.one_in(3) {
            f.sweep();
        }
        let (was_lagged, due) = advance(&mut f, &mut views);
        for (query, id, reader, until) in &mut views {
            let what = format!("step {step}");
            let (selected, above) = refused_until(&f.ring, query);
            let want = batch_of(f.truth.as_ref().unwrap_or(&f.ring), query, f.now);
            let bytes = match f.engine.frame(*id) {
                Ok(bytes) => bytes,
                Err(error) => {
                    assert_eq!(error, QueryError::TypeMismatch, "{}", query.text());
                    assert!(want.usable == 0 && want.mismatched > 0, "{}", query.text());
                    seen[7] += 1;
                    continue;
                }
            };
            reader.read(&bytes);
            assert!(want.usable > 0 || want.mismatched == 0, "{}", query.text());
            let is_shed = reader.quality & SHED != 0;
            // A view that lacks a point says so. Any other has every value right, whatever the ring gave up since.
            if !can_miss || !is_shed {
                check(query, &reader.table(), &want, &what);
                seen[8] += u32::from(can_miss);
            }
            if !can_miss {
                assert!(!is_shed || *until > f.now, "{what}: {}", query.text());
            }
            // A prefix also has what was refused at those below it that are gone, whether the query is about them or not.
            if query.selector == Selector::Recursive && f.ring.find_prefix(query.prefix).is_some() {
                assert!(is_shed || selected <= f.now || !due.contains(id), "{what}");
            }
            seen[9] += u32::from(can_miss && is_shed);
            assert_eq!(
                (reader.mismatched, reader.excluded),
                (want.mismatched, want.excluded),
                "{what}: {}",
                query.text()
            );
            assert_eq!(
                reader.quality & !(SHED | LAGGED),
                want.quality,
                "{what}: {}",
                query.text()
            );
            assert!(!was_lagged || reader.quality & LAGGED != 0);
            for bit in 0..5 {
                seen[bit] += u32::from(reader.quality >> bit & 1);
            }
            // The bits of a view that is built anew are the same too, as sums only round once.
            if query.top.is_none() && rng.one_in(8) {
                let fresh = f.fresh(&query.text(), live).unwrap();
                if can_miss {
                    if fresh.quality & SHED == 0 {
                        check(query, &fresh.table(), &want, "anew");
                        seen[5] += 1;
                    }
                    continue;
                }
                assert_eq!(
                    fresh.quality & SHED != 0,
                    selected.max(above) > f.now,
                    "{what}: {}",
                    query.text()
                );
                let bits = |reader: &Reader| -> Vec<_> {
                    let table = reader.table().into_iter();
                    table
                        .map(|(name, it)| (name, it.map(f64::to_bits)))
                        .collect()
                };
                assert_eq!(bits(&fresh), bits(reader), "{what}: {}", query.text());
                seen[5] += 1;
            }
            seen[6] += u32::from(!reader.is_keyframe && !reader.rows.is_empty());
        }
    }
}

#[test]
fn random_traffic_says_what_a_scan_of_the_ring_says() {
    let mut seen = [0; 10];
    fuzz::cases("random_traffic", 60, |rng| {
        follow_random_traffic(rng, roomy(), false, &mut seen);
    });
    assert!(seen[3..8].iter().all(|count| *count > 10), "{seen:?}");
}

#[test]
fn a_view_without_all_points_says_so_or_has_the_right_values() {
    let mut seen = [0; 10];
    fuzz::cases("missing_points", 60, |rng| {
        follow_random_traffic(rng, roomy(), true, &mut seen);
    });
    assert!(seen[5..].iter().all(|count| *count > 10), "{seen:?}");
}

#[test]
fn changing_subscriptions_follow_each_series_and_each_scope_mark() {
    let mut rng = Rng::new(176);
    let limits = LimitsConfig {
        max_series_per_scope: 2,
        max_detail_series: 1,
        max_prefix_detail: 1,
        ..roomy()
    };
    let live = LiveConfig {
        idle_grace_ms: 0,
        ..LiveConfig::new()
    };
    let mut f = Fixture::new(limits, live);
    let base = Query {
        prefix: "cdn",
        selector: Selector::Recursive,
        name: "bytes",
        filter: None,
        rate: Rate::Increase(3000),
        aggregate: Aggregate::Sum,
        group_by: vec![],
        top: None,
        stale_ms: 4000,
    };
    // Wildcards select scopes. The metric name is exact, even when the
    // refusal of a different metric must set the quality bit on this view.
    let queries = [
        base.clone(),
        Query {
            name: "unused",
            ..base.clone()
        },
        Query {
            prefix: "edge",
            ..base.clone()
        },
        Query {
            selector: Selector::Direct,
            ..base.clone()
        },
        Query {
            prefix: "cdn/a",
            selector: Selector::Exact,
            ..base.clone()
        },
        Query {
            filter: Some(("region", true, "eu")),
            ..base
        },
    ];
    let mut views: Vec<_> = queries.iter().map(|q| f.view(&q.text())).collect();
    let mut seen = 0;
    f.count("cdn/a", "bytes", &[("region", "eu")], 1);
    f.count("cdn/a", "bytes", &[("region", "us")], 2);
    f.count("edge/a", "bytes", &[], 3);
    for step in 0..48 {
        f.now += 1000;
        let slot = rng.below(queries.len() as u64) as usize;
        let (old, _) = views[slot];
        assert!(f.engine.unsubscribe(old));
        f.advance();
        assert_eq!(f.engine.view_count() as usize, views.len() - 1);
        let user = format!("u{step}");
        f.count("cdn/a", "bytes", &[("region", "eu"), ("user", &user)], 4);
        views[slot] = f.view(&queries[slot].text());
        assert!(!f.engine.unsubscribe(old));
        match step % 8 {
            0 => f.gauge("cdn/a", "other", &[], 1.0),
            1 => f.end("cdn/a", "bytes", &[("region", "eu")]),
            _ => f.count("cdn/a", "bytes", &[("region", "eu")], rng.below(100)),
        }
        f.count("cdn/a/deep", "bytes", &[], rng.below(100));
        f.advance();
        for (query, (id, reader)) in queries.iter().zip(&mut views) {
            reader.read(&f.engine.frame(*id).unwrap());
            let want = batch_of(&f.ring, query, f.now);
            let (below, above) = refused_until(&f.ring, query);
            let shed = if below.max(above) > f.now { SHED } else { 0 };
            assert_eq!(reader.quality, want.quality | shed, "{step} {query:?}");
            assert_eq!(reader.excluded, want.excluded);
            assert_eq!(reader.mismatched, want.mismatched);
            let bits = |rows: BTreeMap<Vec<Key>, Option<f64>>| {
                rows.into_iter()
                    .map(|(k, v)| (k, v.map(f64::to_bits)))
                    .collect::<Vec<_>>()
            };
            assert_eq!(bits(reader.table()), bits(want.rows), "{step} {query:?}");
            seen |= reader.quality;
        }
    }
    assert_eq!(seen, FOLDED | EXCLUDED | SHED);
}

#[test]
fn overflow_says_what_a_scan_of_the_ring_says() {
    let mut seen = [0; 10];
    fuzz::cases("overflow", 60, |rng| {
        follow_random_traffic(rng, narrow(), false, &mut seen);
    });
    assert!(seen[..8].iter().all(|count| *count > 10), "{seen:?}");
}

#[test]
fn the_ring_and_the_engine_answer_the_recorded_cases_like_the_interpreter() {
    let mut count = 0;
    for line in include_str!("../rattle/metrics_live/mir/cases.txt").lines() {
        let parts: Vec<&str> = line.split(' ').collect();
        let input: Vec<u8> = (0..parts[1].len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&parts[1][at..at + 2], 16).unwrap())
            .collect();
        let answer = match parts[0] {
            "live_cases" => live_cases(&input),
            "tail_cases" => tail_cases(&input),
            _ => frame_case(&input),
        };
        assert_eq!(answer.to_string(), parts[2], "{line}");
        assert!(parts[0] == "frame_case" || answer != 0, "{line}");
        count += 1;
    }
    assert!(count > 9);
}

#[test]
fn a_rate_falls_as_its_samples_leave_the_window() {
    let mut f = Fixture::roomy();
    let (id, mut reader) =
        f.view("metrics('cdn/**', 'bytes') | rate(2s) | sum by (region) | stale 5s");
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    assert!(reader.rows.is_empty());
    f.count("cdn/a", "bytes", &[("region", "eu")], 100);
    f.tick(1000, id, &mut reader).unwrap();
    assert_eq!(reader.of("eu"), Some(50.0));
    f.count("cdn/b", "bytes", &[("region", "eu")], 300);
    f.tick(500, id, &mut reader).unwrap();
    assert_eq!(reader.of("eu"), Some(200.0));
    // A frame without changes has no rows, and the reader still has theirs.
    f.tick(100, id, &mut reader).unwrap();
    assert_eq!((reader.fresh, reader.of("eu")), (0, Some(200.0)));
    f.tick(400, id, &mut reader).unwrap();
    assert_eq!(reader.of("eu"), Some(150.0));
    f.tick(1000, id, &mut reader).unwrap();
    assert_eq!(reader.of("eu"), Some(0.0));
    // The second series is silent for five seconds then.
    f.tick(2999, id, &mut reader).unwrap();
    assert_eq!(reader.of("eu"), Some(0.0));
    f.tick(1001, id, &mut reader).unwrap();
    assert!(reader.rows.is_empty());
}

#[test]
fn a_counter_that_starts_over_only_adds() {
    let mut f = Fixture::roomy();
    let (id, mut reader) = f.view("metrics('cdn/**', 'bytes') | increase(60s) | sum");
    let send = |f: &mut Fixture, start: u64, total: u64| {
        f.now += 10;
        let mut batch = f.batch();
        let kind = SeriesKind::CumulativeCounterInt;
        let sample = MetricSample::new_typed(
            f.now,
            "cdn/a",
            "bytes",
            Labels::empty(),
            kind,
            Some(start),
            integer(total),
        );
        batch.push_sample(sample.unwrap()).unwrap();
        f.ingest(&batch);
    };
    send(&mut f, NOW, 100);
    send(&mut f, NOW, 150);
    f.tick(0, id, &mut reader).unwrap();
    assert_eq!(reader.only(), Some(150.0));
    send(&mut f, NOW + 25, 40);
    send(&mut f, NOW + 25, 60);
    f.tick(0, id, &mut reader).unwrap();
    assert_eq!(reader.only(), Some(210.0));
}

#[test]
fn an_ended_series_is_gone_at_once() {
    let mut f = Fixture::roomy();
    let (id, mut reader) = f.view("metrics('cdn/**', 'bytes') | increase(60s) | sum by (region)");
    let (raw, mut gauges) = f.view("metrics('cdn/**', 'load') | raw | sum");
    f.count("cdn/a", "bytes", &[("region", "eu")], 7);
    f.count("cdn/a", "bytes", &[("region", "us")], 9);
    f.gauge("cdn/a", "load", &[], 1.5);
    f.gauge("cdn/b", "load", &[], 2.0);
    f.tick(100, id, &mut reader).unwrap();
    f.tick(0, raw, &mut gauges).unwrap();
    assert_eq!(gauges.only(), Some(3.5));
    f.end("cdn/a", "bytes", &[("region", "eu")]);
    f.end("cdn/a", "load", &[]);
    f.tick(1, id, &mut reader).unwrap();
    f.tick(0, raw, &mut gauges).unwrap();
    assert_eq!(reader.names(), ["us"]);
    assert_eq!(gauges.only(), Some(2.0));
    // It comes back without what it had before.
    f.now += 10;
    f.count("cdn/a", "bytes", &[("region", "eu")], 2);
    f.tick(1, id, &mut reader).unwrap();
    assert_eq!(reader.of("eu"), Some(2.0));
}

#[test]
fn the_next_leader_takes_the_place_of_one_that_leaves() {
    let mut f = Fixture::roomy();
    let (id, mut reader) =
        f.view("metrics('cdn/**', 'load') | raw | max by (region) | topk(2, value) | stale 5s");
    for (region, value) in [("a", 9.0), ("b", 7.0), ("c", 5.0), ("d", 3.0)] {
        f.gauge("cdn/a", "load", &[("region", region)], value);
    }
    f.tick(100, id, &mut reader).unwrap();
    assert_eq!(reader.names(), ["a", "b"]);
    // One falls behind, one ends, and the rest go silent but for the last.
    f.gauge("cdn/a", "load", &[("region", "a")], 1.0);
    f.tick(100, id, &mut reader).unwrap();
    assert_eq!(reader.names(), ["b", "c"]);
    f.end("cdn/a", "load", &[("region", "b")]);
    f.tick(100, id, &mut reader).unwrap();
    assert_eq!(reader.names(), ["c", "d"]);
    assert_eq!(reader.of("d"), Some(3.0));
    f.tick(4700, id, &mut reader).unwrap();
    assert_eq!(reader.names(), ["a"]);
}

#[test]
fn the_extremes_go_with_the_series_that_have_them() {
    let mut f = Fixture::roomy();
    let (most, mut max) = f.view("metrics('cdn/**', 'load') | raw | max | stale 2s");
    let (least, mut min) = f.view("metrics('cdn/**', 'load') | raw | min | stale 2s");
    f.gauge("cdn/a", "load", &[], 50.0);
    f.gauge("cdn/b", "load", &[], -50.0);
    f.now += 1000;
    f.gauge("cdn/c", "load", &[], 4.0);
    f.gauge("cdn/d", "load", &[], 4.0);
    f.gauge("cdn/e", "load", &[], -0.0);
    f.tick(0, most, &mut max).unwrap();
    f.tick(0, least, &mut min).unwrap();
    assert_eq!((max.only(), min.only()), (Some(50.0), Some(-50.0)));
    f.tick(1000, most, &mut max).unwrap();
    f.tick(0, least, &mut min).unwrap();
    assert_eq!((max.only(), min.only()), (Some(4.0), Some(0.0)));
    // Two series have the most, so it stays with one of them.
    f.end("cdn/c", "load", &[]);
    f.tick(1, most, &mut max).unwrap();
    assert_eq!(max.only(), Some(4.0));
}

#[test]
fn a_long_window_expires_each_deadline_once_across_radix_boundaries() {
    let mut f = Fixture::roomy();
    let (id, mut reader) = f.view("metrics('cdn/**', 'load') | raw | sum | stale 15m");
    // The oldest deadline is cancelled. The remaining times share successively
    // shorter prefixes of the millisecond clock, with ties and a large jump.
    let mut due = BTreeMap::new();
    for (n, offset) in [0, 1, 15, 16, 17, 255, 256, 4095, 4096, 4096, 65535, 65536]
        .into_iter()
        .enumerate()
    {
        f.now = NOW + offset;
        let scope = format!("cdn/s{n}");
        f.gauge(&scope, "load", &[], 1.0);
        f.advance();
        due.insert(scope, f.now + 900_000);
    }
    f.gauge("cdn/s0", "load", &[], 1.0);
    f.advance();
    due.insert("cdn/s0".to_owned(), f.now + 900_000);
    let times: BTreeSet<_> = due.values().flat_map(|at| [at - 1, *at]).collect();
    for now in times {
        f.now = now;
        alloc::needs_no_memory(|| f.advance());
        reader.read(&f.engine.frame(id).unwrap());
        let active = due.values().filter(|at| **at > now).count();
        if active == 0 {
            assert!(reader.rows.is_empty());
        } else {
            assert_eq!(reader.only(), Some(active as f64), "{now}");
        }
    }
}

#[test]
fn extrema_repair_member_handles_across_duplicates_removals_and_reuse() {
    let mut f = Fixture::roomy();
    let (low, mut least) = f.view("metrics('cdn/**', 'load') | raw | min");
    let (high, mut most) = f.view("metrics('cdn/**', 'load') | raw | max");
    let mut values = [None; 31];
    let mut rng = Rng::new(947);
    for step in 0..1000 {
        f.now += 1;
        let i = if step < values.len() {
            step
        } else {
            rng.below(values.len() as u64) as usize
        };
        let scope = format!("cdn/s{i}");
        if step >= values.len() && rng.below(5) == 0 {
            f.end(&scope, "load", &[]);
            values[i] = None;
        } else {
            let n = rng.below(13) as i32 - 6;
            f.gauge(&scope, "load", &[], f64::from(n));
            values[i] = Some(n);
        }
        if step < values.len() {
            f.advance();
        } else {
            alloc::needs_no_memory(|| f.advance());
        }
        f.tick(0, low, &mut least).unwrap();
        f.tick(0, high, &mut most).unwrap();
        let active = values.iter().flatten().copied();
        assert_eq!(least.only(), active.clone().min().map(f64::from));
        assert_eq!(most.only(), active.max().map(f64::from));
    }
}

#[test]
fn delta_extrema_reuse_existing_ranks_without_allocating_an_exact_sum() {
    let mut f = Fixture::roomy();
    let (id, mut reader) = f.view("metrics('cdn/**', 'load') | delta(10s) | min | stale 1m");
    // Equal values still belong to separate members.
    for scope in ["cdn/a", "cdn/b", "cdn/c"] {
        f.gauge(scope, "load", &[], 0.125);
    }
    f.advance();
    f.now += 1000;
    f.gauge("cdn/b", "load", &[], -1.75);
    f.advance();
    f.now += 1000;
    f.gauge("cdn/a", "load", &[], -1.75);
    alloc::needs_no_memory(|| f.advance());
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    assert_eq!(reader.only(), Some(-1.875));
    f.now += 8000;
    alloc::needs_no_memory(|| f.advance());
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    assert_eq!(reader.only().unwrap().to_bits(), 0);
}

#[test]
fn sums_of_floats_never_drift() {
    let mut f = Fixture::roomy();
    let (id, mut reader) = f.view("metrics('cdn/**', 'load') | raw | sum | stale 1m");
    let mut rng = Rng::new(5);
    let wide = [1e300, -1e300, 1e-300, 0.1, -0.3, 5e-324, f64::MAX, -1.0];
    f.gauge("cdn/kept", "load", &[], 0.1);
    for _ in 0..300 {
        let scope = format!("cdn/s{}", rng.below(12));
        let value = *rng.pick(&wide) * (rng.below(1000) as f64 / 1000.0);
        f.gauge(&scope, "load", &[], value);
        f.now += 1;
    }
    for at in 0..12 {
        f.end(&format!("cdn/s{at}"), "load", &[]);
    }
    f.tick(1, id, &mut reader).unwrap();
    assert_eq!(reader.only(), Some(0.1));
    // Beyond every number there is a row that says there is none, and it recovers.
    f.gauge("cdn/a", "load", &[], f64::MAX);
    f.gauge("cdn/b", "load", &[], f64::MAX);
    f.tick(1, id, &mut reader).unwrap();
    assert_eq!(reader.only(), None);
    f.end("cdn/b", "load", &[]);
    f.tick(1, id, &mut reader).unwrap();
    assert_eq!(reader.only(), Some(f64::MAX));
}

#[test]
fn sums_round_once_like_exact_ones() {
    // Halfway cases go to the even neighbor, unless anything is left below them.
    let two_53 = 9_007_199_254_740_992.0;
    let tiny = 5e-324;
    let min_normal = f64::MIN_POSITIVE;
    let half_ulp = 2f64.powi(970);
    for (parts, sum) in [
        (vec![two_53, 1.0], Some(two_53)),
        (vec![two_53, 1.0, tiny], Some(two_53 + 2.0)),
        (vec![two_53 + 2.0, 1.0], Some(two_53 + 4.0)),
        (vec![-two_53, -1.0], Some(-two_53)),
        (vec![-two_53, -1.0, -tiny], Some(-two_53 - 2.0)),
        (vec![1e16, 1.0, -1e16], Some(1.0)),
        (vec![tiny, tiny, tiny], Some(3.0 * tiny)),
        (vec![min_normal, -tiny], Some(min_normal - tiny)),
        (vec![tiny, -tiny], Some(0.0)),
        (vec![f64::MAX, half_ulp / 2.0], Some(f64::MAX)),
        (vec![f64::MAX, half_ulp], None),
        (vec![-f64::MAX, -half_ulp], None),
        (vec![0.1, 0.2, 0.3], Some(0.6)),
    ] {
        let mut f = Fixture::roomy();
        for (at, part) in parts.iter().enumerate() {
            f.gauge(&format!("cdn/s{at}"), "load", &[], *part);
        }
        let (id, mut reader) = f.view("metrics('cdn/**', 'load') | raw | sum");
        f.tick(0, id, &mut reader).unwrap();
        let bits = |value: Option<f64>| value.map(f64::to_bits);
        assert_eq!(bits(reader.only()), bits(sum), "{parts:?}");
    }
}

#[test]
fn kinds_without_a_meaning_only_fail_a_query_if_all_do() {
    let mut f = Fixture::roomy();
    let query = "metrics('cdn/**', 'requests') | rate(5s) | sum";
    f.gauge("cdn/bad", "requests", &[], 5.0);
    assert_eq!(f.subscribe(query).err(), Some(QueryError::TypeMismatch));
    assert_eq!(f.engine.view_count(), 0);

    // One tenant can't take the view away from the others.
    f.count("cdn/good", "requests", &[], 50);
    let (id, mut reader) = f.view(query);
    assert_eq!(f.tick(0, id, &mut reader), Ok(MISMATCH));
    assert_eq!((reader.only(), reader.mismatched), (Some(10.0), 1));

    // Whoever comes later is told the same as the first one would be.
    let early = "metrics('cdn/**', 'later') | rate(5s) | sum";
    assert!(f.subscribe(early).is_ok());
    f.gauge("cdn/bad", "later", &[], 5.0);
    assert_eq!(f.subscribe(early).err(), Some(QueryError::TypeMismatch));

    // The view fails while only the others are left, and recovers with a keyframe.
    f.sleep(1_000_000);
    f.gauge("cdn/bad", "requests", &[], 5.0);
    assert_eq!(
        f.tick(0, id, &mut reader),
        Err(QueryError::TypeMismatch),
        "only the gauge is left"
    );
    f.count("cdn/good", "requests", &[], 5);
    assert_eq!(f.tick(0, id, &mut reader), Ok(MISMATCH));
    assert_eq!((reader.only(), reader.is_keyframe), (Some(1.0), true));
    // Without any series there is nothing to fail for.
    f.sleep(1_000_000);
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    assert!(reader.rows.is_empty());
}

#[test]
fn a_folded_label_is_no_text() {
    let mut config = roomy();
    config.max_series_per_scope = 2;
    config.max_label_values = 2;
    let mut f = Fixture::new(config, LiveConfig::new());
    let (id, mut reader) = f.view("metrics('cdn/**', 'bytes') | increase(5s) | sum by (region)");
    f.count("cdn/a", "bytes", &[("region", "__other__")], 1);
    for region in ["r1", "r2", "r3", "r4", "r5"] {
        f.count("cdn/a", "bytes", &[("region", region)], 10);
    }
    assert_eq!(f.tick(0, id, &mut reader), Ok(FOLDED));
    let table = reader.table();
    assert_eq!(table[&vec![Some("__other__".to_owned())]], Some(1.0));
    assert!(table[&vec![None]].unwrap() >= 10.0, "{table:?}");
    let total: f64 = table.values().flatten().sum();
    assert_eq!(total, 51.0);
}

#[test]
fn a_view_folds_the_groups_that_it_has_no_room_for() {
    let mut live = LiveConfig::new();
    live.max_groups = 3;
    let mut f = Fixture::new(roomy(), live);
    let (id, mut reader) = f.view("metrics('cdn/**', 'bytes') | increase(5s) | sum by (region)");
    for at in 0..10 {
        f.count("cdn/a", "bytes", &[("region", &format!("r{at}"))], 1);
    }
    assert_eq!(f.tick(0, id, &mut reader), Ok(FOLDED));
    assert_eq!((reader.rows.len(), reader.folded), (4, 7));
    assert_eq!(reader.table()[&vec![None]], Some(7.0));
    assert_eq!(f.engine.view_sizes(id).unwrap().groups, 4);
}

#[test]
fn a_name_without_a_group_stays_without_one_until_its_series_are_gone() {
    let mut config = roomy();
    (config.idle_ttl_ms, config.max_deltas) = (10_000, 64);
    let mut live = LiveConfig::new();
    live.max_groups = 1;
    let mut f = Fixture::new(config, live);
    let text = "metrics('cdn/**', 'bytes') | increase(5s) | sum by (region) | stale 5s";
    let (id, mut reader) = f.view(text);
    f.count("cdn/a", "bytes", &[("region", "a")], 1);
    f.now += 4000;
    f.count("cdn/a", "bytes", &[("region", "b")], 10);
    assert_eq!(f.tick(0, id, &mut reader), Ok(FOLDED));
    // A view that is built again has the same names, though the ring has its newest series first.
    for _ in 0..100 {
        f.count("cdn/a", "bytes", &[("region", "b")], 0);
    }
    assert!(f.ring.is_lagged());
    assert_eq!(f.tick(0, id, &mut reader), Ok(FOLDED | LAGGED));
    assert_eq!(reader.names(), ["(folded)", "a"]);
    f.now += 1000;
    // The first group goes, but the other name doesn't get its place for some of its series only.
    f.now += 6000;
    f.sweep();
    f.tick(0, id, &mut reader).unwrap();
    f.count("cdn/b", "bytes", &[("region", "b")], 20);
    f.count("cdn/a", "bytes", &[("region", "b")], 10);
    assert_eq!(f.tick(0, id, &mut reader), Ok(FOLDED));
    assert_eq!(reader.table(), BTreeMap::from([(vec![None], Some(30.0))]));
    // Without any of the folded series, nothing is folded.
    f.now += 9000;
    f.sweep();
    f.now += 1002;
    f.sweep();
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    assert_eq!((reader.folded, reader.rows.len()), (0, 0));
    f.count("cdn/a", "bytes", &[("region", "b")], 3);
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    assert_eq!(reader.of("b"), Some(3.0));
}

#[test]
fn overflow_that_may_match_is_told_and_not_counted() {
    let mut config = roomy();
    config.max_series_per_scope = 2;
    config.max_detail_series = 1;
    config.max_prefix_detail = 1;
    let mut f = Fixture::new(config, LiveConfig::new());
    let filtered = "metrics('cdn/**', 'bytes') | increase(5s) | sum | where region == 'eu'";
    let filtered = f.subscribe(filtered).unwrap();
    let exact = f
        .subscribe("metrics('cdn/a', 'bytes') | increase(5s) | sum")
        .unwrap();
    let beside = f
        .subscribe("metrics('edge/**', 'bytes') | increase(5s) | sum")
        .unwrap();
    f.count("cdn/a", "bytes", &[("region", "eu")], 1);
    f.count("edge", "bytes", &[("region", "eu")], 1);
    let mut readers = [Reader::default(), Reader::default(), Reader::default()];
    let ids = [filtered, exact, beside];
    for (id, reader) in ids.into_iter().zip(&mut readers) {
        assert_eq!(f.tick(0, id, reader), Ok(0));
        assert_eq!(reader.only(), Some(1.0));
    }
    for at in 0..40 {
        let user = format!("u{at}");
        f.count("cdn/a", "bytes", &[("region", "eu"), ("user", &user)], 1);
    }
    let [filtered, exact, beside] = &mut readers;
    let quality = f.tick(0, ids[0], filtered).unwrap();
    assert!(
        quality & EXCLUDED != 0 && filtered.excluded > 0,
        "{quality}"
    );
    assert!(filtered.only() < Some(41.0));
    assert_eq!(f.tick(0, ids[1], exact), Ok(EXCLUDED));
    assert_eq!(exact.only(), Some(2.0));
    // Another tenant's overflow is none of this one's business.
    assert_eq!(f.tick(0, ids[2], beside), Ok(0));
    // It says so until those samples are too old to matter, as by default a silent series is after 30 seconds.
    assert_eq!(f.tick(29_999, ids[1], exact), Ok(EXCLUDED));
    assert_eq!(f.tick(1, ids[1], exact), Ok(0));
}

#[test]
fn refused_series_are_told() {
    let mut config = roomy();
    config.max_series_per_scope = 1;
    let mut f = Fixture::new(config, LiveConfig::new());
    let (id, mut reader) = f.view("metrics('cdn/**', 'load') | raw | sum | stale 2s");
    let (other, mut beside) = f.view("metrics('edge/**', 'load') | raw | sum | stale 2s");
    f.gauge("cdn/a", "load", &[("region", "eu")], 1.0);
    f.gauge("cdn/a", "load", &[("region", "us")], 1.0);
    assert_eq!(f.tick(0, id, &mut reader), Ok(SHED));
    assert_eq!(f.tick(0, other, &mut beside), Ok(0));
    assert_eq!(f.tick(1999, id, &mut reader), Ok(SHED));
    assert_eq!(f.tick(1, id, &mut reader), Ok(0));
}

#[test]
fn a_view_that_drops_points_says_so() {
    let mut live = LiveConfig::new();
    live.max_points_per_series = 4;
    let mut f = Fixture::new(roomy(), live);
    let (id, mut reader) = f.view("metrics('cdn/**', 'bytes') | increase(5s) | sum");
    for _ in 0..4 {
        f.now += 1;
        f.count("cdn/a", "bytes", &[], 1);
    }
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    f.now += 1;
    f.count("cdn/a", "bytes", &[], 1);
    assert_eq!(f.tick(0, id, &mut reader), Ok(SHED));
    assert_eq!(reader.only(), Some(4.0));
    // It says so for as long as the point would have counted.
    assert_eq!(f.tick(4995, id, &mut reader), Ok(SHED));
    assert_eq!(reader.only(), Some(4.0));
    assert_eq!(f.tick(1, id, &mut reader), Ok(0));
    assert_eq!(reader.only(), Some(4.0));
}

#[test]
fn evicting_long_windows_needs_no_replay_buffer() {
    let mut config = roomy();
    config.idle_ttl_ms = 1500;
    let mut f = Fixture::new(config, LiveConfig::new());
    let (sum, mut bytes) = f.view("metrics('cdn/**', 'bytes') | increase(12s) | sum");
    let (delta, mut load) = f.view("metrics('cdn/**', 'load') | delta(12s) | sum");
    for i in 0..8 {
        for scope in ["cdn/a", "cdn/b"] {
            f.count(scope, "bytes", &[], 1);
            f.gauge(scope, "load", &[], f64::from(i));
        }
        f.advance();
        f.now += 1000;
    }
    f.count("cdn/b", "bytes", &[], 1);
    f.gauge("cdn/b", "load", &[], 8.0);
    assert_eq!(f.tick(0, sum, &mut bytes), Ok(0));
    assert_eq!(bytes.only(), Some(17.0));
    assert_eq!(f.tick(0, delta, &mut load), Ok(0));
    assert_eq!(load.only(), Some(15.0));
    f.now += 1000;
    f.sweep();
    assert_eq!(f.ring.series_count(), 2);
    alloc::needs_no_memory(|| f.advance());
    assert_eq!(f.tick(0, sum, &mut bytes), Ok(0));
    assert_eq!(bytes.only(), Some(9.0));
    assert_eq!(f.tick(0, delta, &mut load), Ok(0));
    assert_eq!(load.only(), Some(8.0));
}

#[test]
fn replaying_a_long_chain_under_allocation_refusal_is_local_to_its_view() {
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        for after in 0.. {
            let _step = alloc::Step::new("window replay", "refused allocation", after);
            let mut f = Fixture::roomy();
            let (all, mut total) = f.view("metrics('cdn/**', 'bytes') | increase(12s) | sum");
            let (other, mut single) = f.view("metrics('cdn/b', 'bytes') | increase(12s) | sum");
            for i in 0..12 {
                f.count("cdn/a", "bytes", &[], i + 1);
                f.count("cdn/b", "bytes", &[], 1);
                f.advance();
                f.now += 1000;
            }
            // Replaying the late point grows one member's buffer. The other
            // view only expires its first point and must not need a rebuild.
            f.send(
                f.now - 1500,
                "cdn/a",
                "bytes",
                &[],
                SeriesKind::DeltaCounterInt { window_ms: 1000 },
                integer(10),
            );
            let (_, refused) = alloc::refuse(after, refusal, || f.advance());
            assert_eq!(f.tick(0, other, &mut single), Ok(0));
            assert_eq!(single.only(), Some(11.0));
            let quality = f.tick(0, all, &mut total).unwrap();
            assert_eq!(quality, if refused == 0 { 0 } else { LAGGED });
            assert_eq!(total.only(), Some(98.0));
            assert_eq!(f.tick(10_500, all, &mut total), Ok(0));
            assert_eq!(total.only(), Some(13.0));
            if refused == 0 {
                assert!(after > 0);
                break;
            }
        }
    }
}

#[test]
fn delta_replaces_both_edges_then_drains_and_accepts_late_and_future_gauges() {
    let mut f = Fixture::roomy();
    let (id, mut reader) = f.view("metrics('cdn/**', 'load') | delta(6s) | sum | stale 9s");
    for i in 0..30 {
        f.gauge("cdn/a", "load", &[], f64::from(i * i));
        if i > 6 {
            alloc::needs_no_memory(|| f.advance());
        }
        assert_eq!(f.tick(0, id, &mut reader), Ok(0));
        let first = (i - 5).max(0);
        assert_eq!(reader.only(), Some(f64::from(i * i - first * first)));
        f.now += 1000;
    }
    for (at, value) in [(f.now - 1500, 9.0), (f.now + 500, 1000.0)] {
        f.send(
            at,
            "cdn/a",
            "load",
            &[],
            SeriesKind::GaugeFloat,
            gauge(value),
        );
    }
    assert_eq!(f.tick(500, id, &mut reader), Ok(0));
    assert_eq!(reader.only(), Some(375.0));
    assert_eq!(f.tick(6000, id, &mut reader), Ok(0));
    assert_eq!(reader.only().unwrap().to_bits(), 0);
    assert_eq!(f.tick(3000, id, &mut reader), Ok(0));
    assert!(reader.rows.is_empty());
}

#[test]
fn a_window_as_long_as_the_points_last_misses_none() {
    let mut live = LiveConfig::new();
    live.max_points_per_series = 4;
    let mut f = Fixture::new(roomy(), live);
    let (id, mut reader) = f.view("metrics('cdn/**', 'bytes') | increase(4s) | sum");
    let (raw, mut gauges) = f.view("metrics('cdn/**', 'load') | raw | sum");
    for step in 1..12 {
        f.now += 1000;
        f.count("cdn/a", "bytes", &[], 1);
        f.gauge("cdn/a", "load", &[], f64::from(step));
        // The oldest point leaves the window at the time of the one that needs its place.
        assert_eq!(f.tick(0, id, &mut reader), Ok(0));
        assert_eq!(reader.only(), Some(f64::from(step.min(4))));
        assert_eq!(f.tick(0, raw, &mut gauges), Ok(0));
        assert_eq!(gauges.only(), Some(f64::from(step)));
    }
}

#[test]
fn a_view_keeps_what_the_ring_had_no_room_for_and_a_new_one_says_that_it_lacks_it() {
    let mut config = roomy();
    config.max_points_per_series = 4;
    let text = "metrics('cdn/**', 'bytes') | increase(5s) | sum";
    let mut f = Fixture::new(config, LiveConfig::new());
    let (id, mut reader) = f.view(text);
    for _ in 0..5 {
        f.now += 10;
        f.count("cdn/a", "bytes", &[], 1);
    }
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    assert_eq!(reader.only(), Some(5.0));
    let fresh = f.fresh(text, LiveConfig::new()).unwrap();
    assert_eq!((fresh.only(), fresh.quality), (Some(4.0), SHED));
    // Once the missing point would have left, nothing is missing anymore.
    f.now += 4960;
    let fresh = f.fresh(text, LiveConfig::new()).unwrap();
    assert_eq!((fresh.only(), fresh.quality), (Some(4.0), 0));
}

#[test]
fn a_clock_that_jumps_changes_nothing() {
    let mut f = Fixture::roomy();
    let (id, mut reader) = f.view("metrics('cdn/**', 'bytes') | increase(5s) | sum");
    f.count("cdn/a", "bytes", &[], 7);
    let ahead = clock(f.now + 86_400_000);
    assert_eq!(
        f.engine.advance(&mut f.ring, ahead),
        Err(QueryError::Invalid)
    );
    assert_eq!(f.tick(10, id, &mut reader), Ok(0));
    assert_eq!(reader.only(), Some(7.0));
}

#[test]
fn a_series_with_more_labels_than_a_peer_can_send_counts() {
    let mut f = Fixture::roomy();
    let verified = labels(&[("node", "n1")]);
    f.source = Source::new(1, Grant::root(), PrincipalRole::System, verified);
    let keys: Vec<_> = (0..64).map(|at| format!("k{at}")).collect();
    let pairs: Vec<_> = keys.iter().map(|key| (key.as_str(), "v")).collect();
    f.count("cdn/a", "bytes", &pairs, 7);
    for filter in ["", " | where k7 == 'v'", " | where node == 'n1'"] {
        let (id, mut reader) = f.view(&format!(
            "metrics('cdn/**', 'bytes') | increase(5s) | sum{filter}"
        ));
        f.tick(0, id, &mut reader).unwrap();
        assert_eq!(reader.only(), Some(7.0), "{filter}");
    }
}

#[test]
fn a_rate_or_an_average_can_be_a_number_if_the_sum_is_none() {
    let mut f = Fixture::roomy();
    let kind = SeriesKind::DeltaCounterFloat { window_ms: 1000 };
    for scope in ["cdn/a", "cdn/b"] {
        f.gauge(scope, "load", &[], f64::MAX);
        f.send(f.now, scope, "bytes", &[], kind, float(f64::MAX));
    }
    for (text, value) in [
        ("'load') | raw | avg", Some(f64::MAX)),
        ("'load') | raw | sum", None),
        ("'bytes') | rate(1s) | avg", Some(f64::MAX)),
        ("'bytes') | rate(1s) | max", Some(f64::MAX)),
        ("'bytes') | rate(4s) | sum", Some(f64::MAX / 2.0)),
        ("'bytes') | rate(1s) | sum", None),
    ] {
        let (id, mut reader) = f.view(&format!("metrics('cdn/**', {text}"));
        f.tick(0, id, &mut reader).unwrap();
        assert_eq!(reader.only(), value, "{text}");
    }
}

#[test]
fn a_reader_of_the_ring_that_falls_behind_builds_anew() {
    let mut config = roomy();
    config.max_deltas = 4;
    let mut f = Fixture::new(config, LiveConfig::new());
    let (id, mut reader) = f.view("metrics('cdn/**', 'bytes') | increase(5s) | sum by (region)");
    let (events, mut stream) = f.view("events('cdn/**')");
    f.count("cdn/a", "bytes", &[("region", "old")], 1);
    f.event(1, "cdn/a", "seen", &[]);
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    f.tick(0, events, &mut stream).unwrap();
    for seq in 2..30 {
        f.count("cdn/a", "bytes", &[("region", "new")], 1);
        f.event(seq, "cdn/a", "seen", &[]);
    }
    assert!(f.ring.is_lagged());
    assert_eq!(f.tick(10, id, &mut reader), Ok(LAGGED));
    assert!(reader.is_keyframe);
    assert_eq!(
        (reader.of("new"), reader.of("old")),
        (Some(28.0), Some(1.0))
    );
    // Changes came from the ring itself, and no event twice.
    assert_eq!(f.tick(0, events, &mut stream), Ok(LAGGED));
    let seqs: Vec<_> = stream.events.iter().map(|event| event.seq).collect();
    assert_eq!(seqs, (1..30).collect::<Vec<_>>());
    assert_eq!(f.tick(10, id, &mut reader), Ok(0));
}

#[test]
fn quantiles_recycle_points_and_merge_without_allocating_on_update_or_expiry() {
    for offsets in [vec![0, 1, 2, 3], vec![-1_000_000_000, 1_000_000_000]] {
        let mut f = Fixture::roomy();
        let (id, mut reader) =
            f.view("metrics('cdn/**', 'latency') | increase(4s) | histogram_quantile(0.5)");
        for step in 0..20 {
            f.now += 1000;
            // Expire one point first, then fill the freed slot. A steady window uses
            // existing storage even when the offsets span two billion buckets.
            if step >= 5 {
                alloc::needs_no_memory(|| f.advance());
            } else {
                f.advance();
            }
            let runs: Vec<_> = offsets.iter().map(|&at| (at, step + 1)).collect();
            f.send(
                f.now,
                "cdn/a",
                "latency",
                &[],
                SeriesKind::DeltaHistogram { window_ms: 1000 },
                SampleValue::Histogram(histogram(20, 0.0, &runs)),
            );
            if step >= 5 {
                alloc::needs_no_memory(|| f.advance());
            } else {
                f.advance();
            }
            reader.read(&f.engine.frame(id).unwrap());
            assert_eq!(reader.quality, 0);
            let total = (step.saturating_sub(3)..=step).map(|i| i + 1).sum();
            let expected: Vec<_> = offsets.iter().map(|&at| (at, total)).collect();
            let want = histogram(20, 0.0, &expected).quantile(finite(0.5)).unwrap();
            assert_eq!(reader.only().map(f64::to_bits), want.map(|v| v.bits()));
        }
    }
}

#[test]
fn a_wide_point_does_not_leave_its_capacity_on_a_narrow_replacement() {
    let mut f = Fixture::roomy();
    let (id, mut reader) =
        f.view("metrics('cdn/**', 'latency') | increase(2s) | histogram_quantile(0.5)");
    let send = |f: &mut Fixture, width: i32| {
        let runs: Vec<_> = (0..width).map(|i| (i, 1)).collect();
        f.send(
            f.now,
            "cdn/a",
            "latency",
            &[],
            SeriesKind::DeltaHistogram { window_ms: 1000 },
            SampleValue::Histogram(histogram(3, 0.0, &runs)),
        );
    };
    send(&mut f, 160);
    f.tick(0, id, &mut reader).unwrap();
    f.now += 2000;
    f.advance();
    send(&mut f, 8);
    // Exclude the ring's own allocations and measure the change in the view.
    // The group's two buffers are already warm and the slot is free.
    let before = alloc::live();
    f.advance();
    let released = before - alloc::live();
    assert!(
        released >= (160 - 2 * 8) * std::mem::size_of::<BucketRun>() as i64,
        "{released}"
    );
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
}

#[test]
fn a_scale_rebuild_keeps_the_buffers_for_the_next_update() {
    let mut f = Fixture::roomy();
    let (id, mut reader) =
        f.view("metrics('cdn/**', 'latency') | increase(2s) | histogram_quantile(0.5)");
    for step in 0..20 {
        f.now += 1000;
        alloc::needs_no_memory(|| f.advance());
        // Expiring a coarse point leaves a finer one. Reading it rebuilds the
        // group at the finer scale before the next coarse point arrives.
        if step >= 2 {
            reader.read(&f.engine.frame(id).unwrap());
            let last = histogram((step - 1) % 2, 0.0, &[(1, 1), (5, 2)]);
            let want = last.quantile(finite(0.5)).unwrap();
            assert_eq!(reader.only().map(f64::to_bits), want.map(|v| v.bits()));
            assert_eq!(reader.quality, 0);
        }
        f.send(
            f.now,
            "cdn/a",
            "latency",
            &[],
            SeriesKind::DeltaHistogram { window_ms: 1000 },
            SampleValue::Histogram(histogram(step % 2, 0.0, &[(1, 1), (5, 2)])),
        );
        if step >= 6 {
            alloc::needs_no_memory(|| f.advance());
        } else {
            f.advance();
        }
    }
}

#[test]
fn removing_interior_buckets_reopens_a_gap_for_the_next_merge() {
    let mut f = Fixture::roomy();
    let (id, mut reader) =
        f.view("metrics('cdn/**', 'latency') | increase(2s) | histogram_quantile(0.5)");
    let send = |f: &mut Fixture, runs: &[(i32, u64)]| {
        f.send(
            f.now,
            "cdn/a",
            "latency",
            &[],
            SeriesKind::DeltaHistogram { window_ms: 1000 },
            SampleValue::Histogram(histogram(3, 1.0, runs)),
        );
        f.advance();
    };
    // The older point is contiguous. The second changes only the endpoints.
    send(&mut f, &[(-1, 1), (0, 1), (1, 1)]);
    f.now += 1000;
    send(&mut f, &[(-1, 2), (1, 2)]);
    f.now += 1000;
    alloc::needs_no_memory(|| f.advance());
    let check = |reader: &Reader, runs: &[(i32, u64)]| {
        let want = histogram(3, 0.0, runs).quantile(finite(0.5)).unwrap();
        assert_eq!(reader.only().map(f64::to_bits), want.map(|v| v.bits()));
        assert_eq!(reader.quality, 0);
    };
    reader.read(&f.engine.frame(id).unwrap());
    check(&reader, &[(-1, 2), (1, 2)]);
    send(&mut f, &[(0, 9)]);
    reader.read(&f.engine.frame(id).unwrap());
    check(&reader, &[(-1, 2), (0, 9), (1, 2)]);
}

#[test]
fn signed_quantiles_follow_the_sketch_across_zero_and_scale_changes() {
    let mut rng = Rng::new(91);
    let mut f = Fixture::roomy();
    let mut views = [0.1, 0.5, 0.9].map(|q| {
        let text = format!("metrics('cdn/**', 'latency') | increase(5s) | histogram_quantile({q})");
        let (id, reader) = f.view(&text);
        (q, id, reader)
    });
    let mut points = vec![];
    for step in 0..48 {
        f.now += 1000;
        let scale = Scale::new(*rng.pick(&[0, 2, 6, 20])).unwrap();
        let threshold = NonNegativeFinite::new(*rng.pick(&[0.0, 0.0, 1.0])).unwrap();
        let zeros = rng.below(10);
        let mut side = || {
            (0..8)
                .map(|n| BucketRun {
                    offset: (n - if threshold.get() == 0.0 { 4 } else { 0 }) * 4
                        + rng.below(4) as i32,
                    count: 1 + rng.below(10),
                })
                .collect::<Vec<_>>()
        };
        let (positive, negative) = (side(), side());
        let count = zeros
            + positive
                .iter()
                .chain(&negative)
                .map(|r| r.count)
                .sum::<u64>();
        let make = || {
            ExpHistogram::from_runs(
                scale,
                BucketLimit::new(160).unwrap(),
                threshold,
                zeros,
                &positive,
                &negative,
                count,
                finite(0.0),
                None,
            )
            .unwrap()
        };
        points.push(make());
        f.send(
            f.now,
            "cdn/a",
            "latency",
            &[],
            SeriesKind::DeltaHistogram { window_ms: 1000 },
            SampleValue::Histogram(make()),
        );
        f.advance();
        let mut merged = ExpHistogram::from_runs(
            scale,
            BucketLimit::new(160).unwrap(),
            NonNegativeFinite::new(0.0).unwrap(),
            0,
            &[],
            &[],
            0,
            finite(0.0),
            None,
        )
        .unwrap();
        for point in points.iter().rev().take(5).rev() {
            merged.merge(point).unwrap();
        }
        for (q, id, reader) in &mut views {
            reader.read(&f.engine.frame(*id).unwrap());
            assert_eq!(reader.quality, 0);
            let expected = merged.quantile(finite(*q)).unwrap();
            assert_eq!(
                reader.only().map(f64::to_bits),
                expected.map(|v| v.bits()),
                "{step} {q}"
            );
        }
    }
}

#[test]
fn quantiles_recover_from_buckets_of_other_scales() {
    let mut f = Fixture::roomy();
    let text = "metrics('cdn/**', 'latency') | increase(5s) | histogram_quantile(0.5)";
    let (id, mut reader) = f.view(text);
    let send = |f: &mut Fixture, scope: &str, scale: i8, runs: &[(i32, u64)]| {
        let kind = SeriesKind::DeltaHistogram { window_ms: 1000 };
        let value = SampleValue::Histogram(histogram(scale, 1.0, runs));
        f.send(f.now, scope, "latency", &[], kind, value);
    };
    send(&mut f, "cdn/coarse", 0, &[(3, 5)]);
    f.now += 1000;
    for at in 0..20 {
        send(&mut f, "cdn/fine", 6, &[(100 + at, 3)]);
        f.now += 100;
    }
    f.tick(0, id, &mut reader).unwrap();
    // The coarse one leaves, and the fine ones get their scale back though nothing else came.
    f.now += 2000;
    f.advance();
    // That takes memory, and without it the view is built again.
    let (frame, refused) = alloc::refuse(0, alloc::Refusal::Onward, || f.engine.frame(id));
    assert!(refused > 0);
    assert_eq!(frame.err(), Some(QueryError::Allocation));
    assert_eq!(f.tick(0, id, &mut reader), Ok(LAGGED));
    let fresh = f.fresh(text, LiveConfig::new()).unwrap();
    assert_eq!(reader.only(), fresh.only());
    send(&mut f, "cdn/coarse", 0, &[(3, 5)]);
    f.tick(10, id, &mut reader).unwrap();
    f.end("cdn/coarse", "latency", &[]);
    f.tick(10, id, &mut reader).unwrap();
    let fresh = f.fresh(text, LiveConfig::new()).unwrap();
    assert_eq!(reader.only(), fresh.only());
    // With more buckets than a histogram has, only merging tells whether a finer scale fits. Keyframes do that.
    let wide: Vec<_> = (0..120).map(|at| (at * 40, 1)).collect();
    send(&mut f, "cdn/fine", 6, &wide);
    let odd: Vec<_> = (0..120).map(|at| (at * 40 + 20, 1)).collect();
    f.tick(10, id, &mut reader).unwrap();
    send(&mut f, "cdn/odd", 6, &odd);
    f.tick(10, id, &mut reader).unwrap();
    f.end("cdn/odd", "latency", &[]);
    let from = reader.keyframes;
    while reader.keyframes == from {
        f.tick(1, id, &mut reader).unwrap();
    }
    let fresh = f.fresh(text, LiveConfig::new()).unwrap();
    assert_eq!(reader.only(), fresh.only());
    // Without observations there is a row for the series, but no number.
    f.tick(6000, id, &mut reader).unwrap();
    assert_eq!(reader.only(), None);
}

#[test]
fn events_come_once_each_even_after_a_restart() {
    let mut f = Fixture::roomy();
    f.event(1, "cdn/a", "session.failed", &[("region", "eu")]);
    let (id, mut reader) = f.view("events('cdn/**', 'session.failed') | where region == 'eu'");
    f.event(2, "cdn/a", "session.failed", &[("region", "eu")]);
    f.event(3, "cdn/a", "session.failed", &[("region", "us")]);
    f.event(4, "cdn/a", "other", &[("region", "eu")]);
    f.event(5, "edge", "session.failed", &[("region", "eu")]);
    f.event(2, "cdn/a", "session.failed", &[("region", "eu")]);
    f.tick(1, id, &mut reader).unwrap();
    let seqs = |reader: &Reader| -> Vec<_> {
        let events = reader.events.iter();
        events.map(|event| (event.run_id, event.seq)).collect()
    };
    assert_eq!(seqs(&reader), [(1, 1), (1, 2)]);
    let first = &reader.events[0];
    assert_eq!(
        (first.scope.as_str(), first.kind.as_str()),
        ("cdn/a", "session.failed")
    );
    assert_eq!(first.labels, [("region".to_owned(), "eu".to_owned())]);
    assert_eq!(first.fields, [("reason".to_owned(), "because".to_owned())]);
    // The emitter starts over and numbers from 1 again.
    (f.run, f.sent) = (2, 0);
    f.event(1, "cdn/a", "session.failed", &[("region", "eu")]);
    f.tick(1, id, &mut reader).unwrap();
    assert_eq!(seqs(&reader), [(1, 1), (1, 2), (2, 1)]);
    assert_eq!(reader.fresh, 1);
    // A late reader gets them all with the next keyframe.
    let mut late = Reader::default();
    while !late.is_keyframe {
        f.now += 1;
        f.advance();
        let bytes = f.engine.frame(id).unwrap();
        if Frame::decode(&bytes).unwrap().meta().is_keyframe {
            late.read(&bytes);
        }
    }
    assert_eq!(seqs(&late), seqs(&reader));
}

#[test]
fn a_view_that_has_no_room_for_an_event_says_so() {
    let mut live = LiveConfig::new();
    live.max_events = 3;
    let mut f = Fixture::new(roomy(), live);
    let (id, mut reader) = f.view("events('cdn/**')");
    for seq in 1..=3 {
        f.event(seq, "cdn/a", "seen", &[]);
    }
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    // Those that go now were in a frame.
    f.event(4, "cdn/a", "seen", &[]);
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    for seq in 5..=8 {
        f.event(seq, "cdn/a", "seen", &[]);
    }
    assert_eq!(f.tick(0, id, &mut reader), Ok(SHED));
    let seqs: Vec<_> = reader.events.iter().map(|event| event.seq).collect();
    assert_eq!(seqs, [1, 2, 3, 4, 6, 7, 8]);
    assert_eq!(f.engine.view_sizes(id).unwrap().members, 3);
}

#[test]
fn events_of_two_scopes_can_have_the_same_number() {
    let mut f = Fixture::roomy();
    let (id, mut reader) = f.view("events('cdn/**')");
    let (count, mut rows) = f.view("events('cdn/**') | count | every 1s");
    f.tick(0, count, &mut rows).unwrap();
    for scope in ["cdn/a", "cdn/b", "cdn/a"] {
        f.event(1, scope, "seen", &[]);
    }
    f.tick(1, id, &mut reader).unwrap();
    let scopes: Vec<_> = reader.events.iter().map(|it| it.scope.as_str()).collect();
    assert_eq!(scopes, ["cdn/a", "cdn/b"]);
    f.tick(0, count, &mut rows).unwrap();
    assert_eq!(rows.only(), Some(2.0));
}

#[test]
fn a_new_view_without_room_for_all_events_says_so_with_each_keyframe() {
    let mut live = LiveConfig::new();
    (live.max_events, live.keyframe_every) = (3, 1);
    let mut f = Fixture::new(roomy(), live);
    for seq in 1..=4 {
        f.event(seq, "cdn/a", "seen", &[]);
    }
    let (id, mut reader) = f.view("events('cdn/**')");
    assert_eq!(f.tick(0, id, &mut reader), Ok(SHED));
    assert_eq!(f.tick(1000, id, &mut reader), Ok(SHED));
    assert_eq!(reader.events.len(), 3);
    f.sleep(901_000);
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    assert!(reader.events.is_empty());
}

#[test]
fn event_drop_quality_is_scoped_and_keyframe_watermarks_have_a_strict_horizon() {
    let mut config = roomy();
    config.max_children_per_prefix = 2;
    config.window_ms = 1_000;
    let mut live = LiveConfig::new();
    live.keyframe_every = 1;
    let mut f = Fixture::new(config, live);
    f.event(1, "a/x", "seen", &[]);
    f.event(2, "a/y", "seen", &[]);
    f.event(3, "b/y", "seen", &[]);
    f.event(4, "a/z", "seen", &[]);

    // The root view sees the ancestor watermark, while the sibling view does not.
    let (raw, mut raw_reader) = f.view("events('a/**')");
    let (sibling, mut sibling_reader) = f.view("events('b/**')");
    let (count, mut count_reader) = f.view("events('a/**') | count | every 100ms");
    assert_eq!(f.tick(0, raw, &mut raw_reader), Ok(SHED));
    assert_eq!(f.tick(0, sibling, &mut sibling_reader), Ok(0));
    assert_eq!(f.tick(0, count, &mut count_reader), Ok(0));

    // Repeated drops at the same millisecond still advance the sequence watermark.
    f.event(5, "a/w", "seen", &[]);
    assert_eq!(f.tick(0, raw, &mut raw_reader), Ok(SHED));
    assert_eq!(f.tick(100, count, &mut count_reader), Ok(SHED));

    // A fresh raw keyframe retains the coarse signal strictly before the event window expires.
    let mut horizon_live = LiveConfig::new();
    horizon_live.keyframe_every = 1;
    let mut horizon = Fixture::new(config, horizon_live);
    horizon.event(1, "a/x", "seen", &[]);
    horizon.event(2, "a/y", "seen", &[]);
    horizon.event(3, "a/z", "seen", &[]);
    let (id, mut reader) = horizon.view("events('a/**')");
    assert_eq!(horizon.tick(999, id, &mut reader), Ok(SHED));
    assert_eq!(horizon.tick(1, id, &mut reader), Ok(0));
}

#[test]
fn a_count_lacks_no_event_from_before_it() {
    let mut live = LiveConfig::new();
    (live.max_events, live.keyframe_every) = (3, 1);
    let mut f = Fixture::new(roomy(), live);
    f.event(1, "cdn/quiet", "seen", &[]);
    let (id, mut reader) = f.view("events('cdn/**') | count");
    f.tick(0, id, &mut reader).unwrap();
    for seq in 2..12 {
        f.event(seq, "cdn/busy", "seen", &[]);
    }
    assert_eq!(f.tick(1000, id, &mut reader), Ok(0));
    assert_eq!(reader.only(), Some(10.0));
}

#[test]
fn a_view_that_is_built_again_keeps_no_place_for_names_that_are_gone() {
    let mut config = roomy();
    (config.idle_ttl_ms, config.max_deltas) = (5_000, 4);
    let mut live = LiveConfig::new();
    live.max_groups = 2;
    let mut f = Fixture::new(config, live);
    let (id, mut reader) = f.view("metrics('cdn/**', 'bytes') | increase(5s) | sum by (region)");
    for region in ["a", "b"] {
        f.count("cdn/a", "bytes", &[("region", region)], 1);
    }
    f.tick(0, id, &mut reader).unwrap();
    f.now += 5001;
    f.sweep();
    for region in ["c", "d", "c", "d"] {
        f.count("cdn/a", "bytes", &[("region", region)], 1);
    }
    assert!(f.ring.is_lagged());
    assert_eq!(f.tick(0, id, &mut reader), Ok(LAGGED));
    assert_eq!(reader.names(), ["c", "d"]);
}

/// Every event is in one frame when it is new, and a keyframe has what the ring has.
#[test]
fn random_events_come_once_and_leave_with_the_ring() {
    let (mut keyframes, mut lags, mut sheds, mut evicted) = (0, 0, 0, 0);
    fuzz::cases("random_events", 60, |rng| {
        let mut config = roomy();
        (config.max_events, config.max_events_per_scope) = (12, 5);
        config.max_deltas = *rng.pick(&[6, 4096]);
        config.window_ms = 20_000;
        config.idle_ttl_ms = 20_000;
        let mut live = LiveConfig::new();
        live.keyframe_every = 1 + rng.below(4) as u32;
        live.max_events = *rng.pick(&[6, 64]);
        let mut f = Fixture::new(config, live);
        let (id, mut reader) = f.view("events('cdn/**', 'seen')");
        let (mut had, mut stored) = (BTreeSet::new(), BTreeSet::new());
        let mut seq = 0;
        let mut is_whole = true;
        for _ in 0..60 {
            for _ in 0..rng.below(6) {
                seq += u64::from(rng.one_in(2));
                let scope = *rng.pick(&["cdn/a", "cdn/b", "cdn", "edge"]);
                let kind = *rng.pick(&["seen", "seen", "other"]);
                f.event(seq, scope, kind, &[]);
            }
            let ring = &f.ring;
            let all = std::iter::successors(ring.oldest_event(), |key| ring.newer_event(*key));
            let here: BTreeSet<_> = all
                .filter(|key| ring.event_scope(*key).unwrap().starts_with("cdn"))
                .filter(|key| ring.event_kind(*key) == Some("seen"))
                .map(|key| ring.event_cursor(key).unwrap())
                .collect();
            stored.extend(here.iter().copied());
            lags += u32::from(ring.is_lagged());
            let quality = f.tick(rng.below(3000), id, &mut reader).unwrap();
            let seen: BTreeSet<_> = reader.events.iter().map(|it| it.cursor).collect();
            assert_eq!(seen.len(), reader.events.len(), "an event came twice");
            is_whole &= quality & (SHED | LAGGED) == 0;
            sheds += u32::from(quality & SHED != 0);
            if reader.is_keyframe {
                keyframes += 1;
                // Those that no frame had before are in this one, though the ring may have let go of them.
                assert!(seen.iter().all(|it| here.contains(it) || !had.contains(it)));
                if quality & SHED == 0 {
                    assert!(here.is_subset(&seen), "{here:?} {seen:?}");
                }
                evicted += u32::from(had.iter().any(|it| !here.contains(it)));
            }
            had.extend(seen);
            if is_whole {
                assert!(stored.is_subset(&had));
            }
        }
    });
    let seen = [keyframes, lags, sheds, evicted];
    assert!(seen.iter().all(|count| *count > 10), "{seen:?}");
}

#[test]
fn a_group_of_events_is_silent_from_its_last_one_on() {
    let mut f = Fixture::roomy();
    let (id, mut reader) = f.view("events('cdn/**') | count by (region) | every 1s | stale 2s");
    f.tick(0, id, &mut reader).unwrap();
    f.now += 5000;
    f.event(1, "cdn/a", "seen", &[("region", "eu")]);
    f.tick(0, id, &mut reader).unwrap();
    assert_eq!(reader.of("eu"), Some(1.0));
    f.tick(1999, id, &mut reader).unwrap();
    assert_eq!(reader.of("eu"), Some(0.0));
    f.tick(1, id, &mut reader).unwrap();
    assert!(reader.rows.is_empty());
}

#[test]
fn counts_of_events_have_each_in_one_step() {
    let mut rng = Rng::new(3);
    let mut config = roomy();
    config.max_deltas = 6;
    let mut f = Fixture::new(config, LiveConfig::new());
    f.event(1, "cdn/a", "seen", &[("region", "eu")]);
    let (id, mut reader) = f.view("events('cdn/**') | count by (region) | every 1s | stale 5s");
    f.tick(0, id, &mut reader).unwrap();
    assert!(reader.rows.is_empty(), "the first step has no events");
    let (mut sent, mut counted, mut lags) = (0, 0.0, 0);
    for seq in 2..200 {
        f.event(seq, "cdn/a", "seen", &[("region", rng.pick(&["eu", "us"]))]);
        sent += 1;
        if rng.one_in(4) {
            lags += u32::from(f.ring.is_lagged());
            f.tick(1000, id, &mut reader).unwrap();
            counted += reader.table().values().flatten().sum::<f64>();
        }
    }
    assert!(lags > 3);
    f.tick(1000, id, &mut reader).unwrap();
    counted += reader.table().values().flatten().sum::<f64>();
    assert_eq!(counted, f64::from(sent));
    // A silent group is 0 for a while, and then gone.
    f.tick(1000, id, &mut reader).unwrap();
    assert!(!reader.rows.is_empty() && reader.table().values().all(|it| *it == Some(0.0)));
    f.tick(10_000, id, &mut reader).unwrap();
    assert!(reader.rows.is_empty());
}

#[test]
fn backfill_does_not_charge_ended_points_to_a_full_window() {
    let live = LiveConfig {
        max_points_per_series: 2,
        max_points_per_view: 2,
        ..LiveConfig::new()
    };
    let mut f = Fixture::new(roomy(), live);
    let query = "metrics('a', 'bytes') | increase(5s) | sum";
    f.count("a", "bytes", &[], 7);
    f.now += 1;
    f.count("a", "bytes", &[], 9);
    f.now += 1;
    f.end("a", "bytes", &[]);
    let reader = f.fresh(query, live).unwrap();
    assert_eq!(reader.quality, 0);
    assert!(reader.rows.is_empty());

    f.now += 1;
    f.count("a", "bytes", &[], 11);
    let reader = f.fresh(query, live).unwrap();
    assert_eq!(reader.quality, 0);
    assert_eq!(reader.only(), Some(11.0));
}

#[test]
fn backfill_counts_a_future_end_once_even_in_a_full_window() {
    let live = LiveConfig {
        max_points_per_series: 2,
        max_points_per_view: 2,
        ..LiveConfig::new()
    };
    let mut f = Fixture::new(roomy(), live);
    f.count("a", "bytes", &[], 7);
    f.send(
        NOW + 1000,
        "a",
        "bytes",
        &[],
        SeriesKind::UntypedEndOfSeries,
        SampleValue::EndOfSeries,
    );
    let (id, mut reader) = f.view("metrics('a', 'bytes') | increase(5s) | sum");
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    assert_eq!(reader.only(), Some(7.0));
    assert_eq!(f.tick(1000, id, &mut reader), Ok(0));
    assert!(reader.rows.is_empty());
}

#[test]
fn a_reused_slot_gets_the_new_series_identity() {
    let config = LimitsConfig {
        max_series: 1,
        max_series_per_scope: 1,
        idle_ttl_ms: 10,
        ..roomy()
    };
    let mut f = Fixture::new(config, LiveConfig::new());
    let (id, mut reader) = f.view("metrics('a', 'bytes') | increase(5s) | sum by (region)");
    for (index, name) in ["ignored", "bytes", "bytes", "ignored"]
        .into_iter()
        .enumerate()
    {
        f.now += 11;
        let key = index.to_string();
        f.count("a", name, &[("region", &key)], 1);
        assert_eq!(f.tick(0, id, &mut reader), Ok(0));
        if name == "ignored" {
            assert!(reader.rows.is_empty());
        } else {
            assert_eq!(reader.names(), [key]);
        }
    }
}

#[test]
fn drops_before_a_child_exists_reach_it_but_stop_at_the_tenant() {
    let config = LimitsConfig {
        max_children_per_prefix: 1,
        idle_ttl_ms: 10,
        ..roomy()
    };
    let mut f = Fixture::new(config, LiveConfig::new());
    f.gauge("a/old", "load", &[], 1.0);
    f.now += 5;
    f.gauge("a", "anchor", &[], 1.0);
    f.gauge("a/new", "load", &[], 2.0);
    f.event(1, "a/new", "seen", &[]);
    assert_eq!(
        (
            f.ring.stats().cardinality_dropped,
            f.ring.stats().events_dropped
        ),
        (1, 1)
    );
    f.now += 6;
    f.sweep();
    f.gauge("a/new/deep", "load", &[], 3.0);
    for query in [
        "metrics('a/new/deep', 'load') | raw | sum",
        "events('a/new/deep')",
    ] {
        assert_eq!(f.fresh(query, LiveConfig::new()).unwrap().quality, SHED);
    }
    f.now += 11;
    f.sweep();
    assert!(f.ring.find_prefix("a").is_none());
    for query in ["metrics('b/new', 'load') | raw | sum", "events('b/new')"] {
        assert_eq!(f.fresh(query, LiveConfig::new()).unwrap().quality, 0);
    }
}

#[test]
fn folded_events_keep_their_flag_and_leave_the_next_exact_slot_free() {
    let live = LiveConfig {
        max_groups: 1,
        ..LiveConfig::new()
    };
    let mut f = Fixture::new(roomy(), live);
    let (id, mut reader) = f.view("events('a') | count by (region) | every 1s | stale 3s");
    f.event(1, "a", "seen", &[("region", "old")]);
    assert_eq!(f.tick(0, id, &mut reader), Ok(0));
    f.now += 2000;
    f.event(2, "a", "seen", &[("region", "other")]);
    assert_eq!(f.tick(0, id, &mut reader), Ok(FOLDED));
    assert_eq!(reader.table()[&vec![None]], Some(1.0));
    assert_eq!(f.tick(1000, id, &mut reader), Ok(FOLDED));
    assert_eq!(reader.folded, 1);
    assert_eq!(reader.table(), BTreeMap::from([(vec![None], Some(0.0))]));
    f.event(3, "a", "seen", &[("region", "fresh")]);
    assert_eq!(f.tick(1000, id, &mut reader), Ok(FOLDED));
    assert_eq!(reader.of("fresh"), Some(1.0));
    assert_eq!(f.tick(1000, id, &mut reader), Ok(0));
    assert_eq!(reader.folded, 0);
    assert_eq!(reader.names(), ["fresh"]);
    f.event(4, "a", "seen", &[("region", "another")]);
    assert_eq!(f.tick(0, id, &mut reader), Ok(FOLDED));
    assert_eq!(reader.table()[&vec![None]], Some(1.0));
}

#[test]
fn waking_an_idle_view_gives_a_new_reader_all_rows() {
    let mut f = Fixture::roomy();
    let query = "metrics('a', 'load') | raw | sum";
    f.gauge("a", "load", &[], 7.0);
    let (id, mut old) = f.view(query);
    f.tick(0, id, &mut old).unwrap();
    assert!(f.engine.unsubscribe(id));
    let (same, mut new) = f.view(query);
    assert!(same == id);
    assert_eq!(f.tick(1000, same, &mut new), Ok(0));
    assert!(new.is_keyframe);
    assert_eq!(new.only(), Some(7.0));
}

#[test]
fn live_limits_reject_unaddressable_buffers_and_windows() {
    let live = LiveConfig::new();
    let f = Fixture::roomy();
    for invalid in [
        LiveConfig {
            max_views: u32::MAX,
            ..live
        },
        LiveConfig {
            max_groups: u32::MAX,
            ..live
        },
        LiveConfig {
            max_events: u32::MAX,
            ..live
        },
        LiveConfig {
            max_pending: u32::MAX,
            ..live
        },
        LiveConfig {
            max_points_per_series: u32::MAX,
            ..live
        },
        LiveConfig {
            max_window_ms: u64::MAX,
            ..live
        },
    ] {
        assert_eq!(
            Engine::new(&f.ring, invalid, new_seed(1, 2).unwrap()).err(),
            Some(QueryError::Limit)
        );
    }
}

#[test]
fn event_rollup_backfill_allocates_only_for_identities() {
    let cost = |with_fields: bool| {
        let mut f = Fixture::roomy();
        let mut batch = f.batch();
        let mut event = Event::new(1, NOW, "a", "seen", labels(&[])).unwrap();
        if with_fields {
            event
                .push_field("detail", "a payload the rollup never reads")
                .unwrap();
        }
        batch.push_event(event).unwrap();
        assert_eq!(f.ingest(&batch).events_stored, 1);
        f.advance();
        let before = alloc::allocations();
        f.subscribe("events('a') | count").unwrap();
        alloc::allocations() - before
    };
    assert_eq!(cost(true), cost(false));
}

#[test]
fn event_recovery_merges_only_selected_prefixes_in_cursor_order() {
    let run = |query: &str, noise: u64, expected: &[u64]| {
        let mut f = Fixture::new(
            LimitsConfig {
                max_deltas: 1,
                ..roomy()
            },
            LiveConfig::new(),
        );
        let (id, mut reader) = f.view(query);
        f.tick(0, id, &mut reader).unwrap();
        for (seq, scope) in ["a/x", "a/y", "a", "a/x/deep", "a/y", "a/x"]
            .into_iter()
            .enumerate()
        {
            f.event(seq as u64 + 1, scope, "seen", &[]);
        }
        for seq in 0..noise {
            f.event(seq + 7, "ab/x", "seen", &[("region", "other")]);
        }
        assert!(f.ring.is_lagged());
        let before = alloc::allocations();
        f.advance();
        let allocations = alloc::allocations() - before;
        reader.read(&f.engine.frame(id).unwrap());
        assert_eq!(reader.quality, LAGGED);
        let seqs: Vec<_> = reader.events.iter().map(|event| event.seq).collect();
        assert_eq!(seqs, expected, "{query}");
        allocations
    };
    for (query, expected) in [
        ("events('a/x')", &[1, 6][..]),
        ("events('a/*')", &[1, 2, 5, 6]),
        ("events('a/**')", &[1, 2, 3, 4, 5, 6]),
        ("events('overflow(a)')", &[]),
        ("events('absent/**')", &[]),
    ] {
        assert_eq!(
            run(query, 0, expected),
            run(query, 256, expected),
            "{query}"
        );
    }
}

#[test]
fn recovery_commits_each_event_before_its_identity_can_be_trimmed() {
    let setup = || {
        let mut f = Fixture::new(
            LimitsConfig {
                max_deltas: 1,
                ..roomy()
            },
            LiveConfig {
                max_events: 2,
                max_groups: 1,
                ..LiveConfig::new()
            },
        );
        let (id, mut reader) = f.view("events('a/**') | count by (region)");
        f.tick(0, id, &mut reader).unwrap();
        for seq in 1..=8 {
            let (scope, region) = if seq % 2 == 1 {
                ("a/x", "first")
            } else {
                ("a/y", "other")
            };
            f.event(seq, scope, "seen", &[("region", region)]);
        }
        assert!(f.ring.is_lagged());
        (f, id, reader)
    };
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        for after in 0.. {
            let _step = alloc::Step::new("event recovery", "refused allocation", after);
            let (mut f, id, mut reader) = setup();
            let (result, refused) = alloc::refuse(after, refusal, || {
                f.engine.advance(&mut f.ring, clock(f.now))
            });
            assert_eq!(result, Ok(()));
            if refused > 0 {
                assert_eq!(f.engine.frame(id).err(), Some(QueryError::Allocation));
            }
            assert_eq!(f.tick(0, id, &mut reader), Ok(LAGGED | FOLDED));
            assert_eq!(reader.of("first"), Some(4.0));
            assert_eq!(reader.table()[&vec![None]], Some(4.0));
            assert_eq!(reader.folded, 4);
            if refused == 0 {
                assert!(after > 0);
                break;
            }
        }
    }
}

#[test]
fn everyone_who_asks_the_same_shares_a_view() {
    let mut live = LiveConfig::new();
    (live.max_views, live.idle_grace_ms) = (2, 1000);
    let mut f = Fixture::new(roomy(), live);
    f.count("cdn/a", "bytes", &[], 1);
    let one = f
        .subscribe("metrics('cdn/**','bytes')|rate(1s)|sum by (b, a)")
        .unwrap();
    let two = f
        .subscribe("metrics('cdn/**', 'bytes') | rate(1000ms) | sum by (a, b)")
        .unwrap();
    assert!(one == two);
    let other = f.subscribe("events('cdn/**')").unwrap();
    assert!(other != one);
    assert_eq!(f.engine.view_count(), 2);
    assert_eq!(f.subscribe("events('edge')").err(), Some(QueryError::Limit));

    // All of them are due at the start, and then after each step.
    let due = |f: &Fixture| f.due().len();
    assert_eq!(due(&f), 2);
    f.engine.frame(one).unwrap();
    assert_eq!(due(&f), 1);
    f.now += 1000;
    f.advance();
    assert_eq!(due(&f), 2);

    assert!(f.engine.unsubscribe(one));
    f.now += 5000;
    f.advance();
    assert!(f.engine.unsubscribe(one), "one is still here");
    assert!(!f.engine.unsubscribe(one));
    assert_eq!(due(&f), 1);
    // Whoever comes back in time finds the same view.
    f.now += 999;
    assert!(f.subscribe("metrics('cdn/**', 'bytes') | rate(1s) | sum by (a, b)") == Ok(one));
    assert!(f.engine.unsubscribe(one));
    f.now += 1000;
    f.advance();
    assert_eq!(f.engine.view_count(), 1);
    // The view that takes its place has another name.
    let next = f.subscribe("events('edge')").unwrap();
    assert!(next != one);
    assert_eq!(f.engine.frame(one).err(), Some(QueryError::Invalid));
    assert!(f.engine.view_sizes(one).is_none());
}

#[test]
fn an_engine_follows_only_the_ring_it_was_made_for() {
    let mut f = Fixture::roomy();
    f.ring = HotRing::new(
        Limits::new(roomy()).unwrap(),
        new_seed(1, 2).unwrap(),
        clock(NOW),
    )
    .unwrap();
    let moved = f.engine.advance(&mut f.ring, clock(NOW));
    assert_eq!(moved, Err(QueryError::Invalid));
    let mut live = LiveConfig::new();
    live.max_window_ms = 10_000;
    let mut f = Fixture::new(roomy(), live);
    let long = "metrics('cdn', 'bytes') | rate(11s) | sum";
    assert_eq!(f.subscribe(long).err(), Some(QueryError::Limit));
}

const SWEPT: [&str; 6] = [
    "metrics('cdn/**', 'bytes') | rate(5s) | avg by (region, prefix(1)) | topk(2, value)",
    "metrics('cdn/**', 'load') | raw | max by (region) | topk(3, key)",
    "metrics('cdn/**', 'latency') | increase(5s) | histogram_quantile(0.9) by (region)",
    "metrics('cdn/**', 'bytes') | increase(5s) | count_distinct(region) | where region != 'ap'",
    "events('cdn/**', 'seen') | where region == 'eu'",
    "events('cdn/**') | count by (region) | every 1s",
];

/// A round of everything that the queries are about, with series that weren't there before.
fn busy(f: &mut Fixture, round: u64) {
    let pairs = [("region", ["n0", "n1", "n2", "n3"][round as usize])];
    f.count("cdn/new", "bytes", &pairs, 1);
    f.gauge("cdn/new", "load", &pairs, 1.0);
    for (at, region) in ["eu", "us", "ap"].into_iter().enumerate() {
        let scope = format!("cdn/s{at}");
        let pairs = [("region", region)];
        f.count(&scope, "bytes", &pairs, 5 + round);
        let kind = SeriesKind::DeltaCounterFloat { window_ms: 1000 };
        f.send(f.now, "cdn/f", "bytes", &pairs, kind, float(0.5));
        f.gauge(&scope, "load", &pairs, at as f64 - round as f64);
        let kind = SeriesKind::DeltaHistogram { window_ms: 1000 };
        let value =
            SampleValue::Histogram(histogram(3 - at as i8, 1.0, &[(4, 2), (9 + at as i32, 1)]));
        f.send(f.now, &scope, "latency", &pairs, kind, value);
        f.event(10 * round + at as u64, &scope, "seen", &pairs);
    }
}

#[test]
fn a_refused_allocation_leaves_all_views_as_they_were() {
    for query in SWEPT {
        let count = alloc::sweep(
            "subscribe",
            || {
                let mut f = Fixture::roomy();
                busy(&mut f, 0);
                f.advance();
                f
            },
            || (),
            |f, ()| f.subscribe(query),
            |error| *error == QueryError::Allocation || *error == QueryError::Invalid,
            |f, id| {
                let bytes = id.map(|id| f.engine.frame(id).unwrap());
                (f.engine.view_count(), bytes)
            },
        );
        assert!(count > 10, "{query}: {count}");
        for is_keyframe in [true, false] {
            alloc::sweep(
                "frame",
                || {
                    let mut f = Fixture::roomy();
                    let id = f.subscribe(query).unwrap();
                    busy(&mut f, 0);
                    f.advance();
                    if !is_keyframe {
                        f.engine.frame(id).unwrap();
                        f.now += 1000;
                        busy(&mut f, 1);
                        f.advance();
                    }
                    (f, id)
                },
                || (),
                |(f, id), ()| f.engine.frame(*id),
                |error| *error == QueryError::Allocation,
                |(f, id), bytes| {
                    (
                        f.engine.view_count(),
                        f.engine.next_due(None) == Some(*id),
                        bytes,
                    )
                },
            );
        }
    }
}

#[test]
fn a_view_that_lost_a_change_to_a_refused_allocation_recovers() {
    for query in SWEPT {
        for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
            let mut after = 0;
            loop {
                let _step = alloc::Step::new("advance", "refused allocation", after);
                let mut f = Fixture::roomy();
                let (id, mut reader) = f.view(query);
                busy(&mut f, 0);
                f.tick(0, id, &mut reader).unwrap();
                f.now += 1000;
                busy(&mut f, 1);
                let now = clock(f.now);
                let (result, refused) =
                    alloc::refuse(after, refusal, || f.engine.advance(&mut f.ring, now));
                assert_eq!(result, Ok(()));
                if refused == 0 {
                    assert!(after > 3, "{query}: {after}");
                    break;
                }
                // The view has nothing to say, or it is what it would have been.
                match f.engine.frame(id) {
                    Ok(bytes) => reader.read(&bytes),
                    Err(error) => {
                        assert_eq!(error, QueryError::Allocation, "{query}");
                        assert_eq!(f.tick(0, id, &mut reader), Ok(LAGGED), "{query}");
                    }
                }
                let mut calm = Fixture::roomy();
                let (id, mut want) = calm.view(query);
                busy(&mut calm, 0);
                calm.tick(0, id, &mut want).unwrap();
                calm.now += 1000;
                busy(&mut calm, 1);
                calm.tick(0, id, &mut want).unwrap();
                assert_eq!(reader.table(), want.table(), "{query} {after}");
                assert_eq!(reader.events, want.events, "{query} {after}");
                after += 1;
            }
        }
    }
}

/// Frames of every shape that the engine writes.
fn golden_frames() -> Vec<Vec<u8>> {
    let mut live = LiveConfig::new();
    (live.max_groups, live.keyframe_every) = (2, 3);
    let mut f = Fixture::new(roomy(), live);
    let ids = SWEPT.map(|query| f.subscribe(query).unwrap());
    let mut frames = vec![];
    for round in 0..4 {
        if round != 2 {
            busy(&mut f, round);
        }
        f.now += 1000 + 5000 * (round / 2);
        f.advance();
        frames.extend(ids.map(|id| f.engine.frame(id).unwrap()));
    }
    frames
}

#[test]
fn hostile_frames_and_scripts_are_the_same_everywhere() {
    let mut parity = Parity::new();
    let golden = golden_frames();
    let mut taken = 0;
    for frame in &golden {
        let answer = frame_case(frame);
        assert_ne!(answer, 0);
        let (error, refused) =
            alloc::refuse(0, alloc::Refusal::Onward, || Frame::decode(frame).err());
        assert_eq!((error, refused), (Some(QueryError::Allocation), 1));
        parity.add("frame", frame, &answer.to_string());
        for end in 0..frame.len() {
            assert_eq!(frame_case(&frame[..end]), 0, "cut off at {end}");
        }
    }
    fuzz::cases("hostile_frames", 4000, |rng| {
        let frame = {
            let frame = rng.pick(&golden).clone();
            mutate(rng, &frame)
        };
        let answer = frame_case(&frame);
        if answer == 0 {
            // Even a mutation past the header must fail before the frame is copied.
            let error = alloc::needs_no_memory(|| Frame::decode(&frame).err());
            assert_eq!(error, Some(QueryError::Invalid));
        }
        // Whatever is taken has no byte that means nothing, so another frame reads otherwise.
        if answer != 0 && !golden.contains(&frame) {
            taken += 1;
        }
        drop(frame);
    });
    assert!(taken > 0);
    let mut rng = Rng::new(9);
    for _ in 0..400 {
        let frame = rng.pick(&golden).clone();
        let frame = mutate(&mut rng, &frame);
        parity.add("frame", &frame, &frame_case(&frame).to_string());
    }
    for _ in 0..fuzz::iterations(60) {
        let script: Vec<u8> = (0..4 * rng.below(60)).map(|_| rng.next() as u8).collect();
        let answer = tail_cases(&script);
        assert!(answer != 0, "a script failed: {script:?}");
        parity.add("tail", &script, &answer.to_string());
        let answer = live_cases(&script);
        assert_ne!(answer, 0, "{script:?}");
        parity.add("script", &script, &answer.to_string());
    }
    parity.write();
}

/// A point or event as a reader of the ring sees it: its cursor, scope, class, time and value.
type Held = BTreeMap<u64, (String, u8, u64, String)>;

fn class_of(class: SeriesClass) -> u8 {
    match class {
        SeriesClass::Exact => 0,
        SeriesClass::Overflow(OverflowClass::Detail) => 1,
        SeriesClass::Overflow(OverflowClass::CatchAll) => 2,
    }
}

fn counter_text(value: CounterValue) -> String {
    match value {
        CounterValue::Integer(value) => value.to_string(),
        CounterValue::Float(value) => format!("{:?}", value.get()),
    }
}

fn gauge_text(value: GaugeValue) -> String {
    match value {
        GaugeValue::Integer(value) => value.to_string(),
        GaugeValue::Float(value) => format!("{:?}", value.get()),
    }
}

/// Notes everything of a name below `cdn` that the ring has now. Later calls replace what other samples joined.
fn hold(ring: &HotRing, name: &str, held: &mut Held) {
    let mut at = ring.next_series(None);
    while let Some(key) = at {
        at = ring.next_series(Some(key));
        let scope = ring.series_scope(key).unwrap();
        if ring.series_name(key) != Some(name) || !is_below("cdn", scope) {
            continue;
        }
        for index in 0..ring.series_point_count(key).unwrap() {
            let value = match (
                ring.point_counter(key, index),
                ring.point_gauge(key, index),
                ring.point_histogram(key, index),
            ) {
                (Some(value), _, _) => counter_text(value),
                (_, Some(value), _) => gauge_text(value),
                (_, _, Some(value)) => format!("{} {}", value.count, value.sum.get()),
                _ => "end".to_owned(),
            };
            let class = class_of(ring.series_class(key).unwrap());
            let time = ring.point_timestamp_ms(key, index).unwrap();
            held.insert(
                ring.point_cursor(key, index).unwrap(),
                (scope.to_owned(), class, time, value),
            );
        }
    }
}

fn hold_events(ring: &HotRing, held: &mut Held) {
    for key in std::iter::successors(ring.oldest_event(), |key| ring.newer_event(*key)) {
        let scope = ring.event_scope(key).unwrap();
        if is_below("cdn", scope) {
            let time = ring.event_timestamp_ms(key).unwrap();
            let seq = ring.event_seq(key).unwrap().to_string();
            held.insert(
                ring.event_cursor(key).unwrap(),
                (scope.to_owned(), 0, time, seq),
            );
        }
    }
}

/// What a frame of a tail has, and the quality of each scope.
fn read_tail(frame: &TailFrame) -> (Held, BTreeMap<String, u8>) {
    let mut held = Held::new();
    for series in 0..frame.series_count() {
        let mut last = 0;
        for at in 0..frame.point_count(series).unwrap() {
            let point = frame.point_meta(series, at).unwrap();
            assert!(point.cursor > last, "out of order");
            last = point.cursor;
            let value = match (
                frame.point_counter(series, at),
                frame.point_gauge(series, at),
                frame.point_histogram(series, at),
            ) {
                (Some(value), _, _) => counter_text(value),
                (_, Some(value), _) => gauge_text(value),
                (_, _, Some(value)) => format!("{} {}", value.count, value.sum.get()),
                _ => "end".to_owned(),
            };
            let row = (
                frame.series_scope(series).unwrap().to_owned(),
                class_of(frame.series_class(series).unwrap()),
                point.timestamp_ms,
                value,
            );
            assert!(held.insert(point.cursor, row).is_none(), "came twice");
        }
    }
    for at in 0..frame.event_count() {
        let row = (
            frame.event_scope(at).unwrap().to_owned(),
            0,
            frame.event_timestamp_ms(at).unwrap(),
            frame.event_seq(at).unwrap().to_string(),
        );
        let cursor = frame.event_cursor(at).unwrap();
        assert!(held.insert(cursor, row).is_none(), "came twice");
    }
    let quality = (0..frame.quality_count())
        .map(|at| {
            let scope = frame.quality_scope(at).unwrap().to_owned();
            (scope, frame.quality_at(at).unwrap().bits())
        })
        .collect();
    (held, quality)
}

impl Fixture {
    /// Seals the ring, and follows it from there.
    fn tail(&mut self, query: &str) -> ViewId {
        let after = self.ring.seal().cursor();
        self.tail_after(query, after)
            .unwrap_or_else(|error| panic!("{query}: {error:?}"))
    }

    fn tail_after(&mut self, query: &str, after: u64) -> Result<ViewId, QueryError> {
        let epoch = self.ring.ring_epoch();
        subscribe_query_after(
            &mut self.engine,
            &mut self.ring,
            clock(self.now),
            query,
            Grant::root(),
            epoch,
            after,
        )
    }

    fn follow(&mut self, later: u64, id: ViewId) -> TailFrame {
        self.now += later;
        self.advance();
        self.engine.tail_frame(id).expect("a frame")
    }
}

const TAILS: [(&str, &str); 4] = [
    ("metrics('cdn/**', 'bytes') | increase(5s) | sum", "bytes"),
    ("metrics('cdn/**', 'load') | raw | max", "load"),
    (
        "metrics('cdn/**', 'latency') | increase(5s) | count",
        "latency",
    ),
    ("events('cdn/**')", ""),
];

/// Each frame has exactly what the ring got between its two cursors, and each begins where the one before ended.
#[test]
fn a_tail_has_every_cursor_after_the_seal_once() {
    let mut seen = [0u32; 6];
    fuzz::cases("a_tail", 60, |rng| {
        let mut limits = if rng.one_in(2) { narrow() } else { roomy() };
        limits.idle_ttl_ms = 9_000;
        limits.window_ms = 60_000;
        limits.max_deltas = *rng.pick(&[8, 4096, 4096]);
        let mut f = Fixture::new(limits, LiveConfig::new());
        // Whoever looks after each batch misses nothing, however little room the ring has.
        let is_prompt = rng.one_in(2);
        let mut totals = BTreeMap::new();
        for _ in 0..rng.below(10) {
            let mut batch = f.batch();
            random_sample(rng, &mut batch, f.now, &mut totals, false);
            f.ingest(&batch);
        }
        let ids = TAILS.map(|(query, _)| f.tail(query));
        let mut until = [f.ring.seal().cursor(); 4];
        let mut held: [Held; 4] = Default::default();
        let mut seq = 0;
        for _ in 0..40 {
            let mut was_lagged = false;
            for _ in 0..rng.below(5) {
                let mut batch = f.batch();
                for _ in 0..1 + rng.below(6) {
                    let is_crowded = rng.one_in(3);
                    random_sample(rng, &mut batch, f.now, &mut totals, is_crowded);
                }
                f.ingest(&batch);
                if is_prompt {
                    was_lagged |= f.ring.is_lagged();
                    for ((_, name), held) in TAILS.iter().zip(&mut held).take(3) {
                        hold(&f.ring, name, held);
                    }
                    f.advance();
                }
                if rng.one_in(2) {
                    seq += 1;
                    f.event(seq, rng.pick(&SCOPES), "seen", &[]);
                }
                for ((_, name), held) in TAILS.iter().zip(&mut held).take(3) {
                    hold(&f.ring, name, held);
                }
                hold_events(&f.ring, &mut held[3]);
                if rng.one_in(3) {
                    f.now += rng.below(300);
                    was_lagged |= f.ring.is_lagged();
                    f.advance();
                }
            }
            f.now += 1000 + rng.below(1500);
            if rng.one_in(4) {
                f.sweep();
            }
            was_lagged |= f.ring.is_lagged();
            f.advance();
            for (at, id) in ids.into_iter().enumerate() {
                let frame = f.engine.tail_frame(id).unwrap();
                let meta = frame.meta();
                assert_eq!(meta.after, until[at], "a gap");
                assert!(meta.until >= meta.after);
                until[at] = meta.until;
                let (got, quality) = read_tail(&frame);
                let want: Held = held[at]
                    .iter()
                    .filter(|(cursor, _)| **cursor > meta.after && **cursor <= meta.until)
                    .map(|(cursor, row)| (*cursor, row.clone()))
                    .collect();
                assert!(held[at].range(meta.until + 1..).next().is_none());
                if was_lagged {
                    assert!(quality["cdn"] & LAGGED != 0);
                    seen[0] += 1;
                }
                // What the ring let go of before the tail could read it is gone, and it says so.
                let is_told = quality.iter().any(|(scope, it)| {
                    (scope == "cdn" || scope.starts_with("cdn/")) && it & (LAGGED | SHED) != 0
                });
                if (was_lagged || (!is_prompt && is_told)) && got != want {
                    assert!(got.iter().all(|row| want.get(row.0) == Some(row.1)));
                    seen[1] += 1;
                    continue;
                }
                assert_eq!(got, want, "{}", TAILS[at].0);
                seen[2] += u32::from(!got.is_empty());
                seen[3] += u32::from(got.values().any(|row| row.1 != 0));
                let is_folded = quality.values().any(|quality| quality & FOLDED != 0);
                assert!(is_folded || got.values().all(|row| row.1 == 0 || row.3 == "end"));
                let newest = got.values().map(|row| row.2).max().unwrap_or(0);
                seen[4] += u32::from(got.values().next_back().is_some_and(|row| row.2 < newest));
                seen[5] += u32::from(quality.is_empty());
            }
        }
    });
    let [lagged, _, whole, folded, late, exact] = seen;
    assert!(
        [lagged, whole, folded, late, exact]
            .iter()
            .all(|it| *it > 20),
        "{seen:?}"
    );
}

#[test]
fn a_tail_takes_a_late_sample_and_none_from_before_its_cursor() {
    let mut f = Fixture::roomy();
    let kind = SeriesKind::DeltaCounterInt { window_ms: 1000 };
    f.count("cdn/a", "bytes", &[("region", "eu")], 7);
    let after = f.ring.seal().cursor();
    f.count("cdn/a", "bytes", &[("region", "eu")], 8);
    // The reader sealed before the last sample came, so that one is new.
    let id = f.tail_after(TAILS[0].0, after).unwrap();
    f.send(
        NOW - 2000,
        "cdn/a",
        "bytes",
        &[("region", "eu")],
        kind,
        integer(9),
    );
    let frame = f.follow(0, id);
    assert_eq!((frame.meta().sequence, frame.meta().after), (0, after));
    assert_eq!((frame.series_count(), frame.quality_count()), (1, 0));
    assert_eq!(frame.series_scope(0), Some("cdn/a"));
    assert_eq!(frame.series_name(0), Some("bytes"));
    assert!(frame.series_kind(0) == Some(StreamKind::DeltaInteger));
    let label = (
        frame.series_label_key(0, 0),
        frame.series_label_value(0, 0),
        frame.series_label_folded(0, 0),
    );
    assert_eq!(label, (Some("region"), Some("eu"), Some(false)));
    let point = |at| {
        let time = frame.point_meta(0, at).unwrap().timestamp_ms;
        (time, counter_text(frame.point_counter(0, at).unwrap()))
    };
    let late = (NOW - 2000, "9".to_owned());
    assert_eq!([point(0), point(1)], [(NOW, "8".to_owned()), late]);
    let empty = f.follow(1000, id);
    assert_eq!(
        (empty.meta().sequence, empty.meta().after),
        (1, frame.meta().until)
    );
    assert_eq!((empty.series_count(), empty.event_count()), (0, 0));
}

#[test]
fn a_tail_keeps_what_the_ring_let_go_of() {
    let mut f = Fixture::roomy();
    let id = f.tail(TAILS[0].0);
    f.count("cdn/a", "bytes", &[("region", "eu")], 7);
    f.advance();
    f.sleep(2_000_000);
    assert_eq!(f.ring.series_count(), 0);
    let frame = f.follow(0, id);
    assert_eq!(read_tail(&frame).0.len(), 1);
    assert_eq!(f.engine.view_sizes(id).unwrap().groups, 0);
}

#[test]
fn a_tail_only_goes_on_from_a_seal_of_its_ring_and_is_its_own() {
    let mut f = Fixture::roomy();
    f.count("cdn/a", "bytes", &[], 1);
    let after = f.ring.seal().cursor();
    let invalid = Some(QueryError::Invalid);
    assert_eq!(f.tail_after(TAILS[0].0, after + 1).err(), invalid);
    let other = subscribe_query_after(
        &mut f.engine,
        &mut f.ring,
        clock(NOW),
        TAILS[0].0,
        Grant::root(),
        after as u128,
        after,
    );
    assert_eq!(other.err(), invalid);
    let foreign = subscribe_query_after(
        &mut f.engine,
        &mut f.ring,
        clock(NOW),
        TAILS[0].0,
        Grant::parse("edge").unwrap(),
        0,
        after,
    );
    assert_eq!(foreign.err(), Some(QueryError::Unauthorized));
    let one = f.tail(TAILS[0].0);
    let two = f.tail(TAILS[0].0);
    let shared = f.subscribe(TAILS[0].0).unwrap();
    assert!(one != two && f.engine.view_count() == 3);
    f.advance();
    assert_eq!(f.engine.frame(one).err(), Some(QueryError::Unsupported));
    assert_eq!(
        f.engine.tail_frame(shared).err(),
        Some(QueryError::Unsupported)
    );
    assert!(f.engine.unsubscribe(one) && !f.engine.unsubscribe(one));
    assert_eq!(f.engine.view_count(), 2);
    assert_eq!(f.engine.tail_frame(one).err(), invalid);
}

#[test]
fn tails_report_own_drops_but_never_those_of_a_pruned_tenant() {
    let mut f = Fixture::new(
        LimitsConfig {
            max_children_per_prefix: 1,
            idle_ttl_ms: 10,
            ..roomy()
        },
        LiveConfig::new(),
    );
    let a = [
        f.tail("metrics('a/**', 'load') | raw | sum"),
        f.tail("events('a/new')"),
    ];
    let b = [
        f.tail("metrics('b/new', 'load') | raw | sum"),
        f.tail("events('b/**')"),
    ];
    f.gauge("a/old", "load", &[], 1.0);
    f.gauge("a/new", "load", &[], 2.0);
    f.event(1, "a/new", "seen", &[]);
    for id in a {
        assert_eq!(
            read_tail(&f.follow(0, id)).1,
            BTreeMap::from([("a".into(), SHED)])
        );
    }

    f.now += 11;
    f.sweep();
    assert!(f.ring.find_prefix("a").is_none());
    let root = f.ring.root_prefix().unwrap();
    assert_eq!(f.ring.last_cardinality_drop_ms(root), Some(NOW));
    assert_eq!(f.ring.last_event_drop_ms(root), Some(NOW));
    f.gauge("b/old", "load", &[], 1.0);
    for id in b {
        assert_eq!(read_tail(&f.follow(0, id)).1, BTreeMap::new());
    }

    f.now += 1000;
    f.gauge("b/old", "load", &[], 1.0);
    f.gauge("b/new", "load", &[], 2.0);
    f.event(2, "b/new", "seen", &[]);
    for id in b {
        assert_eq!(
            read_tail(&f.follow(0, id)).1,
            BTreeMap::from([("b".into(), SHED)])
        );
    }
}

#[test]
fn a_tail_says_what_is_wrong_at_its_own_scope_once() {
    let mut config = roomy();
    config.max_series_per_scope = 2;
    config.max_detail_series = 1;
    config.max_prefix_detail = 1;
    let mut f = Fixture::new(config, LiveConfig::new());
    let id = f.tail("metrics('cdn/**', 'bytes') | increase(5s) | sum");
    let filtered = "metrics('cdn/**', 'bytes') | increase(5s) | sum | where region == 'eu'";
    let filtered = f.tail(filtered);
    f.count("cdn/fine", "bytes", &[("region", "eu")], 1);
    f.gauge("cdn/odd", "bytes", &[("region", "eu")], 1.0);
    for at in 0..40 {
        let user = format!("u{at}");
        f.count(
            "cdn/a/deep",
            "bytes",
            &[("region", "eu"), ("user", &user)],
            1,
        );
    }
    let quality = read_tail(&f.follow(0, id)).1;
    assert_eq!(quality["cdn/odd"], MISMATCH);
    assert_eq!(quality["cdn/a/deep"], FOLDED);
    assert!(!quality.contains_key("cdn/fine") && !quality.contains_key("cdn"));
    let quality = read_tail(&f.engine.tail_frame(filtered).unwrap()).1;
    assert!(quality["cdn/a/deep"] & EXCLUDED != 0);
    assert!(read_tail(&f.follow(1000, id)).1.is_empty());
    // A scope that has no room for a gauge refuses it.
    let load = f.tail(TAILS[1].0);
    for region in ["eu", "us", "ap"] {
        f.gauge("cdn/odd", "load", &[("region", region)], 1.0);
    }
    assert_eq!(read_tail(&f.follow(1000, load)).1["cdn/odd"], SHED);
    f.now += 1;
    assert!(read_tail(&f.follow(1000, load)).1.is_empty());
}

#[test]
fn a_tail_that_nobody_reads_is_bounded_and_says_what_it_lacks() {
    let mut live = LiveConfig::new();
    live.max_pending = 4;
    let mut f = Fixture::new(roomy(), live);
    let id = f.tail(TAILS[0].0);
    for _ in 0..10 {
        f.now += 1;
        f.count("cdn/a", "bytes", &[], 1);
        f.advance();
    }
    assert_eq!(f.engine.view_sizes(id).unwrap().members, 4);
    let (held, quality) = read_tail(&f.follow(0, id));
    assert_eq!((held.len(), quality["cdn"]), (4, SHED));
    f.now += 1000;
    f.count("cdn/a", "bytes", &[], 1);
    let (held, quality) = read_tail(&f.follow(0, id));
    assert_eq!((held.len(), quality.len()), (1, 0));
}

#[test]
fn a_tail_loses_nothing_to_a_refused_allocation() {
    for (query, _) in TAILS {
        let busied = || {
            let mut f = Fixture::roomy();
            busy(&mut f, 0);
            let after = f.ring.seal().cursor();
            busy(&mut f, 1);
            f.advance();
            (f, after)
        };
        alloc::sweep(
            "subscribe_after",
            busied,
            || (),
            |(f, after), ()| f.tail_after(query, *after),
            |error| *error == QueryError::Allocation || *error == QueryError::Invalid,
            |(f, _), id| {
                let held = id.map(|id| read_tail(&f.follow(0, id)));
                (f.engine.view_count(), held)
            },
        );
        alloc::sweep(
            "tail_frame",
            || {
                let (mut f, after) = busied();
                let id = f.tail_after(query, after).unwrap();
                f.advance();
                (f, id)
            },
            || (),
            |(f, id), ()| f.engine.tail_frame(*id),
            |error| *error == QueryError::Allocation,
            |_, frame| frame.map(|frame| (frame.meta().sequence, read_tail(&frame))),
        );
        for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
            for after in 0.. {
                let _step = alloc::Step::new("advance a tail", "refused allocation", after);
                let mut f = Fixture::roomy();
                let id = f.tail(query);
                busy(&mut f, 0);
                f.follow(0, id);
                f.now += 1000;
                busy(&mut f, 1);
                let mut want = Held::new();
                match TAILS.iter().find(|tail| tail.0 == query).unwrap().1 {
                    "" => hold_events(&f.ring, &mut want),
                    name => hold(&f.ring, name, &mut want),
                }
                let now = clock(f.now);
                let (result, refused) =
                    alloc::refuse(after, refusal, || f.engine.advance(&mut f.ring, now));
                assert_eq!(result, Ok(()));
                if refused == 0 {
                    assert!(after > 3, "{query}: {after}");
                    break;
                }
                let frame = f.engine.tail_frame(id).unwrap_or_else(|error| {
                    assert_eq!(error, QueryError::Allocation);
                    let frame = f.follow(0, id);
                    assert_eq!(read_tail(&frame).1["cdn"], LAGGED);
                    frame
                });
                want.retain(|cursor, _| *cursor > frame.meta().after);
                assert_eq!(read_tail(&frame).0, want, "{query} {after}");
            }
        }
    }
}

fn quality(engine: &mut Engine, id: ViewId) -> u8 {
    Frame::decode(&engine.frame(id).unwrap())
        .unwrap()
        .meta()
        .quality
        .bits()
}

#[test]
fn filtered_events_advance_the_cursor_but_never_hide_an_unseen_eviction() {
    let mut f = Fixture::new(
        LimitsConfig {
            max_events: 1,
            max_events_per_scope: 1,
            ..roomy()
        },
        LiveConfig::new(),
    );
    let (metric, _) = f.view("metrics('cdn/**', 'load') | raw | sum");
    let (exact, mut selected) = f.view("events('cdn/**', 'chosen')");
    let (all, mut every) = f.view("events('cdn/**')");
    let tail = f.tail("events('cdn/**', 'chosen')");
    // Drain without sealing the tail. Its cursor must include this skipped event.
    f.event(1, "cdn/a", "other", &[]);
    f.engine.absorb(&mut f.ring, clock(f.now)).unwrap();
    f.event(2, "cdn/a", "chosen", &[]);
    assert_eq!(f.tick(1, exact, &mut selected), Ok(0));
    assert_eq!(selected.events.len(), 1);
    assert_eq!(selected.events[0].seq, 2);
    assert_eq!(f.tick(0, all, &mut every), Ok(0));
    assert_eq!(every.events.len(), 2);
    let (held, marks) = read_tail(&f.engine.tail_frame(tail).unwrap());
    assert_eq!(held.len(), 1);
    assert!(marks.is_empty());
    // Neither stored event matches. The first one vanishes in the same drain.
    f.now += 1000;
    f.event(3, "cdn/a", "other", &[]);
    f.event(4, "cdn/a", "other", &[]);
    f.advance();
    assert_eq!(quality(&mut f.engine, exact), SHED);
    assert_eq!(quality(&mut f.engine, metric), 0);
    let (held, marks) = read_tail(&f.engine.tail_frame(tail).unwrap());
    assert!(held.is_empty());
    assert_eq!(marks["cdn/a"], SHED);
}

#[test]
fn unseen_evictions_follow_the_original_prefix_or_its_tenant() {
    for (prune, keep_unflushed) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut f = Fixture::new(
            LimitsConfig {
                keep_unflushed,
                max_events: 1,
                max_events_per_scope: 1,
                idle_ttl_ms: 10,
                ..roomy()
            },
            LiveConfig::new(),
        );
        let views = ["a/x", "a/y", "b/**"].map(|path| {
            let query = format!("events('{path}')");
            let metric = format!("metrics('{path}', 'load') | raw | sum");
            (
                f.view(&query).0,
                f.view(&format!("{query} | count")).0,
                f.tail(&query),
                f.view(&metric).0,
                f.tail(&metric),
            )
        });
        if !prune {
            f.gauge("a/x", "anchor", &[], 1.0);
        }
        f.gauge("a/x", "load", &[], 2.0);
        f.event(1, "a/x", "seen", &[]);
        if keep_unflushed {
            let token = f.ring.seal();
            f.ring.mark_flushed(token).unwrap();
        }
        f.now += 6;
        if !prune {
            f.event(2, "a/x", "seen", &[]);
        }
        f.now += 5;
        f.sweep();
        if prune {
            f.event(2, "b/x", "seen", &[]);
        }
        assert_eq!(f.ring.find_prefix("a").is_none(), prune);
        f.gauge("b/x", "load", &[], 3.0);
        f.advance();
        for (i, (raw, count, events, metric, points)) in views.into_iter().enumerate() {
            let lost = i == 0 || (prune && i == 1);
            let mark = if lost {
                BTreeMap::from([(if prune { "a" } else { "a/x" }.to_owned(), SHED)])
            } else {
                BTreeMap::new()
            };
            for id in [raw, count] {
                assert_eq!(quality(&mut f.engine, id), if lost { SHED } else { 0 });
            }
            for id in [events, points] {
                assert_eq!(read_tail(&f.engine.tail_frame(id).unwrap()).1, mark);
            }
            assert_eq!(quality(&mut f.engine, metric), 0);
        }
        // The last event was delivered. Evicting it in another drain loses nothing.
        if keep_unflushed {
            let token = f.ring.seal();
            f.ring.mark_flushed(token).unwrap();
        }
        f.now += 1000;
        f.event(3, "a/x", "seen", &[]);
        f.advance();
        for (raw, count, events, _, _) in views {
            for id in [raw, count] {
                assert_eq!(quality(&mut f.engine, id), 0);
            }
            assert!(
                read_tail(&f.engine.tail_frame(events).unwrap())
                    .1
                    .is_empty()
            );
        }
    }
}

#[test]
fn first_refusals_at_a_full_ring_reach_only_the_refused_tenants() {
    for limit in ["tenants", "prefixes", "bytes", "lag"] {
        for refused in [&["b"][..], &["c"], &["b", "c"]] {
            let mut config = roomy();
            config.max_tenants = 1;
            match limit {
                "prefixes" => {
                    config.max_tenants = 2;
                    config.max_prefixes = 3;
                }
                "bytes" => {
                    config.max_tenants = 4;
                    config.max_bytes = Fixture::new(config, LiveConfig::new()).ring.memory_bytes();
                }
                "lag" => config.max_deltas = 1,
                _ => (),
            }
            let mut f = Fixture::new(config, LiveConfig::new());
            let views = ["b", "c", "other"].map(|tenant| {
                let raw = format!("events('{tenant}/**')");
                let metric = format!("metrics('{tenant}/**', 'load') | raw | sum");
                (
                    tenant,
                    f.view(&raw).0,
                    f.view(&metric).0,
                    f.tail(&raw),
                    f.tail(&metric),
                )
            });
            if limit != "bytes" {
                f.gauge("a/x", "load", &[], 1.0);
            }
            if limit == "lag" {
                f.event(1, "a/x", "seen", &[]);
            }
            for tenant in refused {
                let scope = format!("{tenant}/new");
                f.gauge(&scope, "load", &[], 1.0);
                f.event(1, &scope, "seen", &[]);
            }
            let lag = if limit == "lag" { LAGGED } else { 0 };
            f.advance();
            for (tenant, raw, metric, events, points) in views {
                let shed = if refused.contains(&tenant) { SHED } else { 0 };
                for id in [raw, metric] {
                    assert_eq!(quality(&mut f.engine, id), shed | lag, "{limit} {tenant}");
                }
                for id in [events, points] {
                    let marks = read_tail(&f.engine.tail_frame(id).unwrap()).1;
                    assert_eq!(
                        marks.get(tenant).copied().unwrap_or(0),
                        shed | lag,
                        "{limit} {tenant}"
                    );
                }
                for query in [
                    format!("events('{tenant}/new')"),
                    format!("metrics('{tenant}/new', 'load') | raw | sum"),
                ] {
                    assert_eq!(f.fresh(&query, LiveConfig::new()).unwrap().quality, shed);
                }
            }
        }
    }
}

// This oracle keeps every tenant by name. One event fits at a scope, two tenants
// fit in the tree, and no two tenants in this set share a bucket.
#[test]
fn random_loss_by_tenant_matches_a_fifo_and_refusal_map() {
    fuzz::cases("tenant attribution", 48, |rng| {
        let names = ["a", "b", "c", "d", "e", "f"];
        let buckets = names.map(bucket);
        assert_eq!(
            buckets.into_iter().collect::<BTreeSet<_>>().len(),
            names.len()
        );
        let mut f = Fixture::new(
            LimitsConfig {
                max_tenants: 2,
                max_events_per_scope: 1,
                max_deltas: if rng.one_in(4) { 3 } else { 128 },
                idle_ttl_ms: 10,
                window_ms: 10,
                ..roomy()
            },
            LiveConfig::new(),
        );
        let views = names.map(|tenant| {
            let query = format!("events('{tenant}/**')");
            (
                tenant,
                f.view(&format!("{query} | count")).0,
                f.tail(&query),
            )
        });
        let mut resident = BTreeMap::new();
        let mut lost = BTreeSet::new();
        let mut dropped = BTreeSet::new();
        let mut lagged = false;
        for seq in 1..=24 {
            if rng.one_in(7) {
                f.now += 11;
                f.sweep();
                for (tenant, unseen) in std::mem::take(&mut resident) {
                    if unseen {
                        lost.insert(tenant);
                    }
                }
            }
            let tenant = *rng.pick(&names);
            f.event(seq, tenant, "seen", &[]);
            if resident.len() == 2 && !resident.contains_key(tenant) {
                dropped.insert(tenant);
            } else if resident.insert(tenant, true) == Some(true) {
                lost.insert(tenant);
            }
            if rng.one_in(4) {
                lagged |= f.ring.is_lagged();
                f.engine.absorb(&mut f.ring, clock(f.now)).unwrap();
                resident.values_mut().for_each(|v| *v = false);
            }
        }
        lagged |= f.ring.is_lagged();
        f.advance();
        for (tenant, count, tail) in views {
            let flags = quality(&mut f.engine, count);
            let marks = read_tail(&f.engine.tail_frame(tail).unwrap()).1;
            let actual = marks.get(tenant).copied().unwrap_or_default();
            assert!(marks.keys().all(|name| name == tenant));
            for got in [flags, actual] {
                assert_eq!(got & LAGGED != 0, lagged);
                let must_shed = dropped.contains(tenant) || (!lagged && lost.contains(tenant));
                let may_shed = dropped.contains(tenant) || lost.contains(tenant);
                assert!(!must_shed || got & SHED != 0, "missed {tenant}");
                assert!(may_shed || got & SHED == 0, "unrelated {tenant}");
            }
        }
    });
}

fn bucket(name: &str) -> u64 {
    SeededState::new(new_seed(11, 12).unwrap()).prefix(0, name) % 1024
}

fn collision(name: &str) -> String {
    (0..)
        .map(|n| format!("z{n}"))
        .find(|s| bucket(s) == bucket(name))
        .unwrap()
}

#[test]
fn a_long_step_remembers_a_drop_across_a_quiet_bucket_takeover() {
    for prune in [false, true] {
        let mut f = Fixture::new(
            LimitsConfig {
                max_tenants: 1,
                max_children_per_prefix: 1,
                idle_ttl_ms: 960_000,
                ..roomy()
            },
            LiveConfig {
                max_window_ms: 3_600_000,
                ..LiveConfig::new()
            },
        );
        let (metric, mut mr) = f.view("metrics('b/**', 'load') | increase(1h) | sum | every 30m");
        let (count, mut cr) = f.view("events('b/**') | count | every 1h");
        f.tick(0, metric, &mut mr).unwrap();
        f.tick(0, count, &mut cr).unwrap();
        f.gauge(if prune { "b/x" } else { "a/x" }, "anchor", &[], 1.0);
        f.gauge("b/new", "load", &[], 1.0);
        f.event(1, "b/new", "seen", &[]);
        f.engine.absorb(&mut f.ring, clock(f.now)).unwrap();
        f.sleep(1_200_000);
        f.gauge("a/x", "anchor", &[], 2.0);
        let other = collision("b");
        f.gauge(&other, "load", &[], 1.0);
        f.event(2, &other, "seen", &[]);
        // On prune the old timestamp was transferred just now. The bucket must be shared.
        let b = ScopeSelector::new(ScopeKind::Recursive, "b").unwrap();
        assert_eq!(f.ring.tenant_loss(&b, false).at.is_some(), prune);
        f.engine.absorb(&mut f.ring, clock(f.now)).unwrap();
        f.sleep(600_000);
        assert_eq!(f.tick(0, metric, &mut mr), Ok(SHED));
        f.sleep(1_800_000);
        assert_eq!(f.tick(0, count, &mut cr), Ok(SHED));
    }
}

#[test]
fn saturation_never_displaces_a_recent_loss() {
    let mut f = Fixture::new(
        LimitsConfig {
            max_tenants: 1,
            ..roomy()
        },
        LiveConfig::new(),
    );
    f.gauge("a", "anchor", &[], 1.0);
    let bytes = f.ring.memory_bytes();
    let names: Vec<_> = (0..2048).map(|i| format!("t{i}")).collect();
    for name in &names {
        f.gauge(name, "load", &[], 1.0);
        f.event(1, name, "seen", &[]);
    }
    assert_eq!(bytes, f.ring.memory_bytes());
    for name in &names {
        let selector = ScopeSelector::new(ScopeKind::Exact, name).unwrap();
        for events in [false, true] {
            assert_eq!(f.ring.tenant_loss(&selector, events).at, Some(NOW));
        }
    }
    f.sleep(901_000);
    f.gauge("a", "anchor", &[], 1.0);
    let other = collision(&names[0]);
    f.gauge(&other, "load", &[], 1.0);
    let old = ScopeSelector::new(ScopeKind::Recursive, &names[0]).unwrap();
    let new = ScopeSelector::new(ScopeKind::Recursive, &other).unwrap();
    assert_eq!(f.ring.tenant_loss(&old, false).at, None);
    assert_eq!(f.ring.tenant_loss(&new, false).at, Some(f.now));
    assert_eq!(f.ring.tenant_loss(&new, true).at, None);
}

#[test]
fn an_envelope_publishes_only_committed_marks_one_frame_at_a_time() {
    for bytes in [false, true] {
        let mut config = LimitsConfig {
            max_tenants: 1,
            ..roomy()
        };
        if bytes {
            config.max_bytes = Fixture::new(config, LiveConfig::new()).ring.memory_bytes();
        }
        let mut f = Fixture::new(config, LiveConfig::new());
        if !bytes {
            f.gauge("a", "anchor", &[], 1.0);
        }
        let batches = ["b/new", "c/new"].map(|scope| {
            let mut batch = f.batch();
            batch
                .push_event(Event::new(1, NOW, scope, "seen", Labels::empty()).unwrap())
                .unwrap();
            batch
                .push_sample(
                    MetricSample::new_typed(
                        NOW,
                        scope,
                        "load",
                        Labels::empty(),
                        SeriesKind::GaugeFloat,
                        None,
                        gauge(1.0),
                    )
                    .unwrap(),
                )
                .unwrap();
            batch
        });
        // Bits per frame in order: sample b, event b, sample c, event c.
        assert_eq!(
            publish_pair(
                f.ring,
                &mut f.engine,
                clock(NOW),
                &f.source,
                &batches[0],
                &batches[1]
            ),
            Some(0b1100_1111)
        );
    }
}

#[test]
fn eviction_in_a_later_frame_of_one_write_precedes_delivery() {
    let mut f = Fixture::new(
        LimitsConfig {
            max_events_per_scope: 1,
            ..roomy()
        },
        LiveConfig::new(),
    );
    let a = f.view("events('a/**') | count").0;
    let b = f.view("events('b/**') | count").0;
    let tail = f.tail("events('a/**')");
    let batches = [1, 2].map(|seq| {
        let mut batch = f.batch();
        batch
            .push_event(Event::new(seq, NOW, "a/x", "seen", Labels::empty()).unwrap())
            .unwrap();
        batch
    });
    assert_eq!(
        publish_pair(
            f.ring,
            &mut f.engine,
            clock(NOW),
            &f.source,
            &batches[0],
            &batches[1]
        ),
        Some(0)
    );
    assert_eq!(quality(&mut f.engine, a), SHED);
    assert_eq!(quality(&mut f.engine, b), 0);
    assert_eq!(
        read_tail(&f.engine.tail_frame(tail).unwrap()).1,
        BTreeMap::from([("a/x".into(), SHED)])
    );
}

#[test]
fn refusing_an_allocation_after_a_drop_leaves_no_signal() {
    let selector = ScopeSelector::new(ScopeKind::Recursive, "b").unwrap();
    alloc::sweep(
        "refusal before event staging",
        || {
            let mut f = Fixture::new(
                LimitsConfig {
                    max_tenants: 1,
                    ..roomy()
                },
                LiveConfig::new(),
            );
            f.gauge("a", "anchor", &[], 1.0);
            let mut batch = f.batch();
            batch
                .push_sample(
                    MetricSample::new_typed(
                        NOW,
                        "b/new",
                        "load",
                        Labels::empty(),
                        SeriesKind::GaugeFloat,
                        None,
                        gauge(1.0),
                    )
                    .unwrap(),
                )
                .unwrap();
            batch
                .push_event(Event::new(1, NOW, "a", "kept", Labels::empty()).unwrap())
                .unwrap();
            batch
                .push_event(Event::new(1, NOW, "b/new", "seen", Labels::empty()).unwrap())
                .unwrap();
            (f, batch)
        },
        || (),
        |(f, batch), ()| match f.ring.ingest(clock(NOW), &f.source, batch) {
            IngestOutcome::Committed(_) => Ok(()),
            IngestOutcome::Backpressure(reason) => Err(reason),
            other => panic!("{other:?}"),
        },
        |reason| matches!(reason, BackpressureReason::AllocationFailed),
        |(f, _), result| {
            let root = f.ring.root_prefix().unwrap();
            let marks = [
                f.ring.tenant_loss(&selector, false).at,
                f.ring.tenant_loss(&selector, true).at,
                f.ring.last_cardinality_drop_ms(root),
                f.ring.last_event_drop_ms(root),
            ];
            assert_eq!(marks, [result.map(|()| NOW); 4]);
            (marks, f.ring.memory_bytes())
        },
    );
}

#[test]
fn simultaneous_byte_pressure_keeps_independent_tenant_history() {
    let mut config = roomy();
    config.max_bytes = Fixture::new(config, LiveConfig::new()).ring.memory_bytes();
    fuzz::cases("byte refusal attribution", 16, |rng| {
        let mut f = Fixture::new(config, LiveConfig::new());
        let names: Vec<_> = (0..32).map(|i| format!("p{i}")).collect();
        let mut losses = BTreeMap::<(&str, bool), u64>::new();
        for _ in 0..40 {
            f.now += rng.below(100);
            // Two distinct tenants lose writes in the same millisecond.
            let first = rng.below(32);
            for i in [first, (first + 1 + rng.below(31)) % 32] {
                let tenant = names[i as usize].as_str();
                let events = rng.one_in(2);
                if events {
                    f.event(f.sent + 1, tenant, "step", &[]);
                } else {
                    f.gauge(tenant, "load", &[], 1.0);
                }
                losses.insert((tenant, events), f.now);
            }
            if rng.one_in(2) {
                f.sweep();
            }
            if rng.one_in(2) {
                f.advance();
            }
            for tenant in &names {
                let selector = ScopeSelector::new(ScopeKind::Exact, tenant).unwrap();
                let same = |name: &str| bucket(name) == bucket(tenant);
                let shared = losses
                    .keys()
                    .filter(|(name, _)| same(name))
                    .map(|(name, _)| name)
                    .collect::<BTreeSet<_>>()
                    .len()
                    > 1;
                for events in [false, true] {
                    let expected = losses
                        .iter()
                        .filter(|((name, kind), _)| {
                            *kind == events && (*name == tenant || (shared && same(name)))
                        })
                        .map(|(_, at)| *at)
                        .max();
                    assert_eq!(f.ring.tenant_loss(&selector, events).at, expected);
                }
            }
        }
    });
}

#[test]
fn pressure_that_cannot_displace_a_pin_marks_nobody() {
    let mut f = Fixture::new(
        LimitsConfig {
            keep_unflushed: true,
            max_events: 1,
            max_events_per_scope: 1,
            max_points_per_series: 1,
            ..roomy()
        },
        LiveConfig::new(),
    );
    let views = ["a", "b"].map(|name| {
        let events = format!("events('{name}')");
        let metric = format!("metrics('{name}', 'load') | raw | sum");
        (
            f.view(&events).0,
            f.view(&metric).0,
            f.tail(&events),
            f.tail(&metric),
        )
    });
    f.gauge("a", "load", &[], 1.0);
    f.event(1, "a", "seen", &[]);
    f.now += 1;
    let mut metric = f.batch();
    metric
        .push_sample(
            MetricSample::new_typed(
                f.now,
                "a",
                "load",
                Labels::empty(),
                SeriesKind::GaugeFloat,
                None,
                gauge(2.0),
            )
            .unwrap(),
        )
        .unwrap();
    let mut events = f.batch();
    events
        .push_event(Event::new(2, f.now, "b", "seen", Labels::empty()).unwrap())
        .unwrap();
    for batch in [metric, events] {
        assert!(matches!(
            f.ring.ingest(clock(f.now), &f.source, &batch),
            IngestOutcome::Backpressure(BackpressureReason::Unflushed)
        ));
    }
    f.advance();
    for (raw, metric, events, points) in views {
        for id in [raw, metric] {
            assert_eq!(quality(&mut f.engine, id), 0);
        }
        for id in [events, points] {
            assert!(read_tail(&f.engine.tail_frame(id).unwrap()).1.is_empty());
        }
    }
}

#[test]
fn unseen_overflow_evictions_include_beside_scopes_but_never_the_shared_root() {
    for (detail, scope) in [(1, "a/x"), (0, "a"), (0, "")] {
        let mut f = Fixture::new(
            LimitsConfig {
                max_series_per_scope: 1,
                max_tenants: 1,
                max_prefix_detail: detail,
                idle_ttl_ms: 10,
                ..roomy()
            },
            LiveConfig::new(),
        );
        f.gauge("a/x", "anchor", &[], 1.0);
        let tails = ["a/x", "a/x/**", "a/*", "b/**"]
            .map(|path| f.tail(&format!("metrics('{path}', 'hits') | increase(5s) | sum")));
        let outcome = f.send(
            NOW,
            if scope.is_empty() { "c/x" } else { "a/x" },
            "hits",
            &[],
            SeriesKind::DeltaCounterInt { window_ms: 1000 },
            integer(1),
        );
        assert_eq!(outcome.folded, 1);
        // Refresh only the anchor. The overflow goes before the first drain.
        f.now += 6;
        f.gauge("a/x", "anchor", &[], 2.0);
        f.now += 5;
        f.sweep();
        assert!(f.ring.find_prefix("a/x").is_some());
        f.advance();
        for (i, id) in tails.into_iter().enumerate() {
            let marks = read_tail(&f.engine.tail_frame(id).unwrap()).1;
            let expected = if i < 3 && !scope.is_empty() {
                BTreeMap::from([(scope.to_string(), SHED)])
            } else {
                BTreeMap::new()
            };
            assert_eq!(marks, expected, "overflow {scope:?}, tail {i}");
        }
    }
}

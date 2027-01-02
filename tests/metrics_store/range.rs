//! What readers get from a store that is driven as a host does, held against a list of all that was ever sent.
//!
//! The list knows of no block, tier or cursor. So whatever moves samples between tiers has to change no answer.

use crate::alloc;
use crate::fuzz::{self, Rng};
use crate::host::{AppendOutcome, DriverError, StoreDriver};
use crate::world::*;
use metrics_store::*;
use std::collections::{BTreeMap, BTreeSet};

mod pair;
mod refused;

const DAY: u64 = 24 * HOUR;
/// The start of an hour, so that ranges from it suit every tier.
const START: u64 = NOW - NOW % DAY;

fn selector(kind: ScopeKind, scope: &str) -> ScopeSelector {
    ScopeSelector::new(kind, scope).unwrap()
}

fn plan_of(
    selector: ScopeSelector,
    kind: QueryKind,
    predicates: Vec<LabelPredicate>,
    every_ms: u64,
) -> AuthorizedPlan {
    // An event has no window, so that has to be the usual one.
    let window = if matches!(&kind, QueryKind::Events { rollup: None, .. }) {
        WindowSpec {
            every_ms: 1000,
            staleness_ms: 30_000,
        }
    } else {
        WindowSpec {
            every_ms,
            staleness_ms: every_ms.max(5 * MINUTE),
        }
    };
    authorize_plan(
        Plan::new(selector, kind, predicates, window).unwrap(),
        Grant::root(),
    )
    .unwrap()
}

fn metric(name: &str, rate: RateOp, aggregate: AggregateOp) -> QueryKind {
    QueryKind::Metrics {
        name: name.to_owned(),
        rate,
        aggregate,
        group_by: Vec::new(),
        topk: None,
    }
}

fn events(kind: Option<&str>, is_count: bool) -> QueryKind {
    let rollup = is_count.then(|| EventRollup::Count {
        group_by: Vec::new(),
    });
    QueryKind::Events {
        kind: kind.map(str::to_owned),
        rollup,
    }
}

/// `increase(window) | every step` of all scopes from one down.
fn increase(scope: &str, name: &str, window_ms: u64, every_ms: u64) -> AuthorizedPlan {
    plan_of(
        selector(ScopeKind::Recursive, scope),
        metric(name, RateOp::Increase { window_ms }, AggregateOp::Sum),
        Vec::new(),
        every_ms,
    )
}

/// Short windows, so that each tier loses something soon.
fn tiers() -> CompactConfig {
    CompactConfig {
        raw_ms: 3 * HOUR,
        minute_ms: 12 * HOUR,
        hour_ms: 60 * HOUR,
        ..CompactConfig::new()
    }
}

type SeriesId = (String, String, Vec<(String, String)>);
type EventId = (String, u64, u128, u64);

/// What a reader has by now, and whether its frames followed each other.
#[derive(Clone, Debug, Default, PartialEq)]
struct Answer {
    counts: BTreeMap<SeriesId, BTreeMap<u64, u64>>,
    levels: BTreeMap<SeriesId, BTreeMap<u64, i64>>,
    events: BTreeMap<EventId, (u64, String)>,
    quality: BTreeMap<String, u8>,
}

impl Answer {
    fn take(&mut self, frame: &RangeFrame) {
        for series in 0..frame.series_count() {
            let labels = (0..frame.series_label_count(series).unwrap())
                .map(|label| {
                    (
                        frame.series_label_key(series, label).unwrap().to_owned(),
                        frame.series_label_value(series, label).unwrap().to_owned(),
                    )
                })
                .collect();
            let id = (
                frame.series_scope(series).unwrap().to_owned(),
                frame.series_metric(series).unwrap().to_owned(),
                labels,
            );
            assert!(
                frame.point_count(series).unwrap() + frame.end_count(series).unwrap() > 0,
                "an empty series"
            );
            for at in 0..frame.point_count(series).unwrap() {
                let ts_ms = frame.point(series, at).unwrap().ts_ms;
                if let Some(level) = frame.point_signed(series, at) {
                    self.levels
                        .entry(id.clone())
                        .or_default()
                        .insert(ts_ms, level);
                    continue;
                }
                let histogram = || {
                    frame
                        .point_histogram(series, at)
                        .unwrap()
                        .map(|histogram| histogram.count())
                };
                let count = frame.point_integer(series, at).or_else(histogram).unwrap();
                *self
                    .counts
                    .entry(id.clone())
                    .or_default()
                    .entry(ts_ms)
                    .or_default() += count;
            }
        }
        for at in 0..frame.event_count() {
            let id = (
                frame.event_scope(at).unwrap().to_owned(),
                frame.event_emitter_id(at).unwrap(),
                frame.event_run_id(at).unwrap(),
                frame.event_seq(at).unwrap(),
            );
            let found = (
                frame.event_ts_ms(at).unwrap(),
                frame.event_kind(at).unwrap().to_owned(),
            );
            assert_eq!(
                self.events.insert(id.clone(), found),
                None,
                "{id:?} came twice"
            );
        }
        for at in 0..frame.quality_count() {
            *self
                .quality
                .entry(frame.quality_scope(at).unwrap().to_owned())
                .or_default() |= frame.quality_at(at).unwrap().bits();
        }
    }

    fn of(frame: &RangeFrame) -> Self {
        let mut answer = Self::default();
        answer.take(frame);
        answer
    }

    /// As it is in buckets of a width: what was counted in each, and the last level.
    fn by(&self, width_ms: u64) -> Self {
        let mut by = Self {
            events: self.events.clone(),
            ..Self::default()
        };
        for (id, points) in &self.counts {
            for (ts_ms, count) in points {
                *by.counts
                    .entry(id.clone())
                    .or_default()
                    .entry(ts_ms / width_ms)
                    .or_default() += count;
            }
        }
        for (id, points) in &self.levels {
            for (ts_ms, level) in points {
                by.levels
                    .entry(id.clone())
                    .or_default()
                    .insert(ts_ms / width_ms, *level);
            }
        }
        by
    }

    fn total(&self) -> u64 {
        self.counts.values().flat_map(BTreeMap::values).sum()
    }
}

fn width_of(tier: Resolution) -> u64 {
    match tier {
        Resolution::Raw => 1,
        Resolution::OneMinute => MINUTE,
        Resolution::OneHour => HOUR,
    }
}

/// One thing that was sent.
#[derive(Clone, Debug)]
enum Sent {
    Count(SeriesId, u64, u64),
    Level(SeriesId, u64, i64),
    Event(EventId, u64, String),
}

impl Sent {
    fn ts_ms(&self) -> u64 {
        match self {
            Sent::Count(_, ts_ms, _) | Sent::Level(_, ts_ms, _) | Sent::Event(_, ts_ms, _) => {
                *ts_ms
            }
        }
    }
}

/// A question that the list can answer too.
#[derive(Clone, Debug)]
struct Question {
    scope: ScopeKind,
    prefix: &'static str,
    ask: What,
    every_ms: u64,
    start_ms: u64,
    end_ms: Option<u64>,
    code: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    /// The increase of a counter or histogram in a window.
    Increase(&'static str, u64),
    Level,
    Events,
    EventCount,
}

impl Question {
    fn range(&self) -> TimeRange {
        match self.end_ms {
            Some(end_ms) => TimeRange::closed(self.start_ms, end_ms).unwrap(),
            None => TimeRange::live(self.start_ms),
        }
    }

    fn plan(&self) -> AuthorizedPlan {
        let kind = match self.ask {
            What::Increase("shape", window_ms) => metric(
                "shape",
                RateOp::Increase { window_ms },
                AggregateOp::HistogramQuantile { milli: 990 },
            ),
            What::Increase(name, window_ms) => {
                metric(name, RateOp::Increase { window_ms }, AggregateOp::Sum)
            }
            What::Level => metric("load", RateOp::Raw, AggregateOp::Max),
            What::Events => events(None, false),
            What::EventCount => events(Some("start"), true),
        };
        let predicates = self.code.map(|code| LabelPredicate {
            key: "code".to_owned(),
            op: PredicateOp::Equal(code.to_owned()),
        });
        plan_of(
            selector(self.scope, self.prefix),
            kind,
            predicates.into_iter().collect(),
            self.every_ms,
        )
    }

    /// Whether a tier has it exactly, from what it is and nothing else.
    fn suits(&self, width_ms: u64) -> bool {
        let is_aligned = [Some(self.start_ms), self.end_ms, Some(self.every_ms)]
            .into_iter()
            .flatten()
            .all(|ms| ms % width_ms == 0);
        width_ms == 1
            || is_aligned
                && match self.ask {
                    What::Increase(_, window_ms) => window_ms % width_ms == 0,
                    What::Level | What::EventCount => true,
                    What::Events => false,
                }
    }

    fn has_scope(&self, scope: &str) -> bool {
        let below = scope
            .strip_prefix(self.prefix)
            .and_then(|rest| rest.strip_prefix('/'));
        match self.scope {
            ScopeKind::Exact => scope == self.prefix,
            ScopeKind::Direct => below.is_some_and(|below| !below.contains('/')),
            _ => scope == self.prefix || below.is_some(),
        }
    }

    fn has(&self, sent: &Sent) -> bool {
        let has_code = |labels: &[(String, String)]| {
            self.code
                .is_none_or(|code| labels.iter().any(|(_, value)| value == code))
        };
        let is_asked = match (sent, self.ask) {
            (Sent::Count((scope, name, labels), ..), What::Increase(asked, _)) => {
                name == asked && self.has_scope(scope) && has_code(labels)
            }
            (Sent::Level((scope, ..), ..), What::Level) => self.has_scope(scope),
            (Sent::Event((scope, ..), ..), What::Events) => self.has_scope(scope),
            (Sent::Event((scope, ..), _, kind), What::EventCount) => {
                self.has_scope(scope) && kind == "start"
            }
            _ => false,
        };
        is_asked
            && sent.ts_ms() >= self.start_ms
            && self.end_ms.is_none_or(|end_ms| sent.ts_ms() < end_ms)
    }

    /// The answer of the list, in which nothing is rolled up.
    fn answer<'a>(&self, all: impl IntoIterator<Item = &'a Sent>) -> Answer {
        let mut answer = Answer::default();
        for sent in all.into_iter().filter(|sent| self.has(sent)) {
            match sent.clone() {
                Sent::Count(id, ts_ms, count) => {
                    *answer
                        .counts
                        .entry(id)
                        .or_default()
                        .entry(ts_ms)
                        .or_default() += count
                }
                Sent::Level(id, ts_ms, level) => {
                    answer.levels.entry(id).or_default().insert(ts_ms, level);
                }
                Sent::Event(id, ts_ms, kind) if self.ask == What::Events => {
                    answer.events.insert(id, (ts_ms, kind));
                }
                Sent::Event((scope, ..), ts_ms, kind) => {
                    *answer
                        .counts
                        .entry((scope, kind, Vec::new()))
                        .or_default()
                        .entry(ts_ms)
                        .or_default() += 1
                }
            }
        }
        answer
    }
}

/// A subscription, what it got, and what it is known to miss.
struct Follower {
    id: StreamId,
    question: Question,
    answer: Answer,
    width_ms: u64,
    last: Option<RangeMeta>,
    /// The handoff of the frame before that.
    before_ms: u64,
    /// How much of the list was history already when it came, which only later readers see.
    missed: BTreeSet<usize>,
}

impl Follower {
    fn new(id: StreamId, question: Question) -> Self {
        Self {
            id,
            question,
            answer: Answer::default(),
            width_ms: 1,
            last: None,
            before_ms: 0,
            missed: BTreeSet::new(),
        }
    }

    fn take(&mut self, frame: &RangeFrame) {
        let meta = frame.meta();
        match &self.last {
            None => {
                assert_eq!((meta.sequence, meta.after), (0, 0));
                self.width_ms = width_of(meta.resolution);
            }
            Some(last) => {
                assert_eq!((meta.sequence, meta.after), (last.sequence + 1, last.until));
                assert!(meta.until > last.until || frame.quality_count() > 0);
                assert!(meta.handoff_ms >= last.handoff_ms);
                assert_eq!(meta.resolution, Resolution::Raw);
            }
        }
        self.last = Some(meta);
        self.answer.take(frame);
        let (counts, levels) = (
            self.answer.counts.values().flat_map(BTreeMap::keys),
            self.answer.levels.values().flat_map(BTreeMap::keys),
        );
        let newest = counts
            .chain(levels)
            .chain(self.answer.events.values().map(|event| &event.0))
            .max();
        assert!(
            newest.is_none_or(|newest| *newest < meta.handoff_ms),
            "something is past the handoff"
        );
    }

    fn next(&mut self, driver: &mut StoreDriver, now_ms: u64) -> Option<RangeFrame> {
        self.before_ms = self.last.map_or(0, |last| last.handoff_ms);
        let frame = driver.next_frame(self.id, now_ms).unwrap()?;
        self.take(&frame);
        Some(frame)
    }

    fn check(&self, all: &[Sent]) {
        let seen = all
            .iter()
            .enumerate()
            .filter(|(at, _)| !self.missed.contains(at))
            .map(|(_, sent)| sent);
        assert_eq!(
            self.answer.by(self.width_ms),
            self.question.answer(seen).by(self.width_ms),
            "{:?}",
            self.question
        );
        assert!(self.answer.quality.is_empty(), "{:?}", self.answer.quality);
    }

    /// Once its store is gone it is only behind, and has nothing that wasn't sent.
    fn check_behind(&self, all: &[Sent]) {
        let all = self.question.answer(all).by(self.width_ms);
        for (id, points) in &self.answer.by(self.width_ms).counts {
            for (ts_ms, count) in points {
                assert!(all.counts[id][ts_ms] >= *count);
            }
        }
    }
}

const SCOPES: [&str; 5] = ["a", "a/x", "a/x/1", "a/y", "b/x"];

/// What came up in all cases, as a test of cases that never do shows nothing.
#[derive(Debug, Default)]
struct Reached {
    /// Answers that are from each tier, and those that nothing keeps any more.
    tiers: [u64; 3],
    refused: u64,
    cut_off: u64,
    /// Restarts with every block that there ever was.
    shown: u64,
    /// Subscriptions whose history is from rollups, the frames after it, and what came late in them.
    stitched: u64,
    frames: u64,
    late: u64,
}

impl Reached {
    fn follow(&mut self, follower: &Follower, frame: &RangeFrame) {
        if frame.meta().sequence == 0 {
            self.stitched += u64::from(frame.meta().resolution != Resolution::Raw);
            return;
        }
        self.frames += 1;
        let answer = Answer::of(frame);
        let times = answer.counts.values().flat_map(BTreeMap::keys);
        let times = times.chain(answer.events.values().map(|event| &event.0));
        self.late += times.filter(|ts_ms| **ts_ms < follower.before_ms).count() as u64;
    }

    fn add(&mut self, other: &Reached) {
        for (sum, more) in self.tiers.iter_mut().zip(other.tiers) {
            *sum += more;
        }
        self.refused += other.refused;
        self.cut_off += other.cut_off;
        self.shown += other.shown;
        self.stitched += other.stitched;
        self.frames += other.frames;
        self.late += other.late;
    }

    fn check(&self) {
        let Reached {
            tiers: [raw, minute, hour],
            refused,
            cut_off,
            shown,
            stitched,
            frames,
            late,
        } = *self;
        let all = [
            raw, minute, hour, refused, cut_off, shown, stitched, frames, late,
        ];
        assert!(all.iter().all(|count| *count >= 5), "{self:?}");
    }
}

/// A store, its clock and all that was sent to it.
struct Fleet {
    reached: Reached,
    world: World,
    driver: StoreDriver,
    now_ms: u64,
    all: Vec<Sent>,
    /// How much of it came before the last restart.
    since: usize,
    batch_id: u64,
    seq: u64,
    totals: BTreeMap<&'static str, u64>,
    /// The time of the last level of each series that isn't history.
    newest: BTreeMap<SeriesId, u64>,
    followers: Vec<Follower>,
}

impl Fleet {
    fn new(rng: &mut Rng) -> Self {
        let world = World::seeded(rng);
        let driver = world.open(small(LOGGED), START).unwrap();
        Self {
            reached: Reached::default(),
            world,
            driver,
            now_ms: START,
            all: Vec::new(),
            since: 0,
            batch_id: 0,
            seq: 0,
            totals: BTreeMap::new(),
            newest: BTreeMap::new(),
            followers: Vec::new(),
        }
    }

    /// Lets time pass for a host that calls `tick` often, so that nothing leaves the window before it is stored.
    fn wait(&mut self, ms: u64) {
        let flush_ms = 30 * SECOND;
        if ms >= flush_ms {
            self.driver.tick(self.now_ms + flush_ms).unwrap();
        }
        self.now_ms += ms;
        self.driver.advance_clock(self.now_ms);
    }

    /// Sends a batch of anything, most of it new, some late and some of it history.
    fn send(&mut self, rng: &mut Rng) {
        self.batch_id += 1;
        let mut frame = Frame::new(1, self.batch_id);
        let window_ms = self.driver.engine().window_ms();
        let first = self.all.len();
        for _ in 0..1 + rng.below(8) {
            let late_ms = match rng.below(12) {
                0..=6 => rng.below(2 * SECOND),
                7..=9 => rng.below(window_ms),
                10 => 0,
                _ => rng.below(6 * HOUR),
            };
            let ts_ms = self.now_ms.saturating_sub(late_ms).max(START - DAY);
            let scope = *rng.pick(&SCOPES);
            match rng.below(6) {
                0 | 1 => {
                    let (code, count) = (*rng.pick(&["200", "500"]), 1 + rng.below(9));
                    frame = frame.sample(
                        ts_ms,
                        scope,
                        "requests",
                        &[("code", code)],
                        metrics_wire::SeriesKind::DeltaCounterInt { window_ms: 1000 },
                        None,
                        integer(count),
                    );
                    self.all.push(Sent::Count(
                        id(scope, "requests", &[("code", code)]),
                        ts_ms,
                        count,
                    ));
                }
                2 => {
                    // The ring takes no level from before its last one. Equal times are corrections.
                    let level = rng.below(1000) as i64 - 500;
                    let id = id(scope, "load", &[]);
                    let is_live = ts_ms + window_ms >= self.now_ms;
                    let newest = self.newest.entry(id.clone()).or_default();
                    if is_live && ts_ms < *newest {
                        continue;
                    }
                    if is_live {
                        *newest = ts_ms;
                    }
                    frame = frame.gauge(ts_ms, scope, "load", level);
                    self.all.push(Sent::Level(id, ts_ms, level));
                }
                3 => {
                    let more = rng.below(5);
                    let is_new = self.all[first..].iter().any(|sent| matches!(sent, Sent::Count((other, name, _), ..) if other == scope && name == "bytes"));
                    if is_new {
                        continue;
                    }
                    let total = self.totals.entry(scope).or_default();
                    *total += more;
                    frame = frame.total(self.now_ms, scope, "bytes", *total, Some(START - DAY));
                    self.all
                        .push(Sent::Count(id(scope, "bytes", &[]), self.now_ms, more));
                }
                4 if rng.one_in(2) => {
                    let (id, count) = (id(scope, "shape", &[]), 1 + rng.below(4));
                    frame = frame.shape(ts_ms, scope, "shape", count);
                    self.all.push(Sent::Count(id, ts_ms, count));
                }
                4 => {
                    // One that comes again in another batch, while the ring has it. Rollups only have numbers, so two
                    // of them can't tell that they counted the same event.
                    let is_here = |at: u64| at + window_ms >= self.now_ms;
                    let sent = self.all[self.since..]
                        .iter()
                        .rev()
                        .find_map(|sent| match sent {
                            Sent::Event((scope, _, _, seq), at, kind) if is_here(*at) => {
                                Some((scope, *seq, *at, kind))
                            }
                            _ => None,
                        });
                    if let Some((scope, seq, at, kind)) = sent {
                        frame = frame.event(seq, at, scope, kind);
                    }
                }
                _ => {
                    self.seq += 1;
                    let kind = *rng.pick(&["start", "stop"]);
                    frame = frame.event(self.seq, ts_ms, scope, kind);
                    self.all.push(Sent::Event(
                        (scope.to_owned(), 1, 1, self.seq),
                        ts_ms,
                        kind.to_owned(),
                    ));
                }
            }
        }
        commit(&mut self.driver, self.now_ms, &system(1), &frame.encode());
        for at in first..self.all.len() {
            if self.all[at].ts_ms() + window_ms < self.now_ms {
                for follower in &mut self.followers {
                    follower.missed.insert(at);
                }
            }
        }
    }

    fn compact(&mut self) {
        for tenant in [Some("a"), Some("b"), None] {
            let compacted = self.driver.compact(tenant, tiers(), self.now_ms).unwrap();
            assert_eq!(compacted.stranded, 0);
        }
    }

    /// Loses the process, maybe in the middle of a compaction.
    fn crash(&mut self, rng: &mut Rng) {
        if rng.one_in(2) {
            let fault = Fault {
                at: 1 + rng.below(4),
                loss: *rng.pick(&LOSSES),
                is_crash: true,
            };
            self.world.arm(Some(fault));
            let result = self.driver.compact(Some("a"), tiers(), self.now_ms);
            self.reached.cut_off += u64::from(result.is_err());
        }
        for follower in std::mem::take(&mut self.followers) {
            follower.check_behind(&self.all);
        }
        self.since = self.all.len();
        self.world.arm(None);
        if rng.one_in(3) {
            self.world.show_deleted();
            self.reached.shown += 1;
        }
        self.driver = self.world.open(small(LOGGED), self.now_ms).unwrap();
    }

    fn question(&self, rng: &mut Rng) -> Question {
        let every_ms = *rng.pick(&[10 * SECOND, MINUTE, 5 * MINUTE, 90 * SECOND, HOUR]);
        let ask = match rng.below(6) {
            0 | 1 => What::Increase("requests", *rng.pick(&[every_ms, 30 * SECOND, HOUR])),
            2 => What::Increase(*rng.pick(&["bytes", "shape"]), every_ms),
            3 => What::Level,
            4 => What::Events,
            _ => What::EventCount,
        };
        let step = *rng.pick(&[1, MINUTE, HOUR, HOUR]);
        let ago_ms = *rng.pick(&[HOUR, 3 * HOUR, 6 * HOUR, 16 * HOUR]);
        let since = (self.now_ms - rng.below(ago_ms)).max(START - 6 * HOUR);
        let start_ms = since - since % step;
        let until = start_ms + rng.below(2 * (self.now_ms - start_ms) + 2 * HOUR);
        let end_ms = (until - until % step).max(start_ms + step);
        Question {
            scope: *rng.pick(&[
                ScopeKind::Recursive,
                ScopeKind::Recursive,
                ScopeKind::Exact,
                ScopeKind::Direct,
            ]),
            prefix: *rng.pick(&["a", "a", "a/x", "b/x", "c"]),
            ask,
            every_ms,
            start_ms,
            end_ms: Some(end_ms),
            code: (matches!(ask, What::Increase("requests", _)) && rng.one_in(3)).then_some("500"),
        }
    }

    /// Whether a tier still has all of a question that suits it.
    fn is_kept(&self, question: &Question) -> bool {
        let config = tiers();
        [
            (1, config.raw_ms),
            (MINUTE, config.minute_ms),
            (HOUR, config.hour_ms),
        ]
        .iter()
        .any(|(width_ms, kept_ms)| {
            question.suits(*width_ms) && question.start_ms + kept_ms >= self.now_ms
        })
    }

    fn ask(&mut self, question: &Question) {
        let held = self.driver.engine().lease_count();
        let result = self
            .driver
            .query(question.plan(), question.range(), tiers(), self.now_ms);
        let engine = self.driver.engine();
        assert_eq!(engine.reader_count(), self.followers.len());
        assert_eq!(engine.lease_count(), held);
        let frame = match result {
            Ok(frame) => frame,
            Err(DriverError::Query(QueryError::ResolutionUnavailable))
                if !self.is_kept(question) =>
            {
                self.reached.refused += 1;
                return;
            }
            Err(error) => panic!("{question:?} at {}: {error}", self.now_ms),
        };
        assert!(self.is_kept(question), "{question:?} is past its time");
        let width_ms = width_of(frame.meta().resolution);
        assert!(
            question.suits(width_ms),
            "{question:?} can't be read from buckets of {width_ms}"
        );
        let answer = Answer::of(&frame);
        if frame.series_count() + frame.event_count() > 0 {
            self.reached.tiers[frame.meta().resolution as usize] += 1;
        }
        assert_eq!(
            answer.by(width_ms),
            question.answer(&self.all).by(width_ms),
            "{question:?} at {}",
            self.now_ms
        );
        assert!(answer.quality.is_empty(), "{:?}", answer.quality);
    }

    fn follow(&mut self, mut question: Question) {
        question.end_ms = None;
        match self
            .driver
            .subscribe(question.plan(), question.range(), tiers(), self.now_ms)
        {
            Ok(id) => {
                assert!(self.is_kept(&question));
                self.followers.push(Follower::new(id, question));
            }
            Err(DriverError::Query(QueryError::ResolutionUnavailable)) => {
                assert!(!self.is_kept(&question), "{question:?}")
            }
            Err(error) => panic!("{question:?}: {error}"),
        }
    }

    fn poll(&mut self) {
        for follower in &mut self.followers {
            while let Some(frame) = follower.next(&mut self.driver, self.now_ms) {
                self.reached.follow(follower, &frame);
            }
        }
    }
}

fn id(scope: &str, name: &str, labels: &[(&str, &str)]) -> SeriesId {
    let labels = labels
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    (scope.to_owned(), name.to_owned(), labels)
}

/// The main one: whatever is late, flushed, rolled up, merged, deleted or cut off by a crash, every answer is the one of
/// the list, or is refused exactly if no tier that suits it keeps its range.
#[test]
fn every_answer_is_that_of_a_plain_list() {
    let mut reached = Reached::default();
    fuzz::cases("a_range", 40, |rng| {
        let mut fleet = Fleet::new(rng);
        for _ in 0..60 + rng.below(140) {
            let ms = match rng.below(8) {
                0 => rng.below(40 * MINUTE),
                1 | 2 => rng.below(4 * MINUTE),
                _ => rng.below(3 * SECOND),
            };
            fleet.wait(ms);
            match rng.below(24) {
                20 | 21 => fleet.poll(),
                0..=9 => fleet.send(rng),
                10 | 11 => {
                    fleet.driver.flush(fleet.now_ms).unwrap();
                }
                12 => fleet.compact(),
                13 if rng.one_in(3) => fleet.crash(rng),
                14 | 22 if fleet.followers.len() < 3 => {
                    let question = fleet.question(rng);
                    fleet.follow(question);
                }
                15 => fleet.poll(),
                _ => {
                    let question = fleet.question(rng);
                    fleet.ask(&question);
                }
            }
        }
        fleet.wait(2 * SECOND);
        fleet.poll();
        for follower in &fleet.followers {
            follower.check(&fleet.all);
        }
        for follower in std::mem::take(&mut fleet.followers) {
            assert!(fleet.driver.unsubscribe(follower.id));
        }
        assert_eq!(
            (
                fleet.driver.engine().reader_count(),
                fleet.driver.engine().lease_count()
            ),
            (0, 0)
        );
        reached.add(&fleet.reached);
    });
    eprintln!("{reached:?}");
    // A few cases or a single one can't reach everything.
    if std::env::var("METRICS_FUZZ_SEED").is_err() && fuzz::iterations(40) >= 40 {
        reached.check();
    }
}

const NOON: u64 = START + 12 * HOUR;

fn delta(ts_ms: u64, scope: &str, name: &str, count: u64) -> Sent {
    Sent::Count(id(scope, name, &[]), ts_ms, count)
}

/// Sends integer increases and events, each under its own batch.
fn send(driver: &mut StoreDriver, now_ms: u64, batch: (u128, u64), all: &[Sent]) {
    let mut frame = Frame::new(batch.0, batch.1);
    for sent in all {
        frame = match sent {
            Sent::Count((scope, name, _), ts_ms, count) => frame.delta(*ts_ms, scope, name, *count),
            Sent::Level((scope, name, _), ts_ms, level) => frame.gauge(*ts_ms, scope, name, *level),
            Sent::Event((scope, _, _, seq), ts_ms, kind) => frame.event(*seq, *ts_ms, scope, kind),
        };
    }
    driver.advance_clock(now_ms);
    commit(driver, now_ms, &system(1), &frame.encode());
}

fn event(ts_ms: u64, scope: &str, run_id: u128, seq: u64) -> Sent {
    Sent::Event(
        (scope.to_owned(), 1, run_id, seq),
        ts_ms,
        "start".to_owned(),
    )
}

fn scan(operator: RawOperator, name: &str, step_ms: u64) -> RawScan {
    let selector = selector(ScopeKind::Recursive, "a");
    RawScan::new(
        ReadGrant::new(Grant::root(), PrincipalRole::System).unwrap(),
        Some(selector),
        Some(name.to_owned()),
        Vec::new(),
        step_ms,
        step_ms,
        operator,
    )
    .unwrap()
}

fn refusal<T>(result: Result<T, DriverError>) -> QueryError {
    match result {
        Err(DriverError::Query(error)) => error,
        Err(error) => panic!("{error}"),
        Ok(_) => panic!("it was answered"),
    }
}

/// The tier and the span of each stored block of tenant `a`, by its name.
fn blocks(world: &World) -> Vec<(String, u64, u64, String)> {
    let state = world.state();
    let names = state.objects.keys().filter(|name| name.starts_with("a/"));
    names
        .map(|name| {
            let parts: Vec<&str> = name.split(['/', '-']).collect();
            (
                parts[1].to_owned(),
                parts[2].parse().unwrap(),
                parts[3].parse().unwrap(),
                name.clone(),
            )
        })
        .collect()
}

/// Two raw blocks become a longer one, whose rollups are still those of each. A part of the hour that only one of them has
/// may not be counted from the merged block as well.
#[test]
fn a_part_of_a_merged_block_is_counted_once() {
    let world = World::default();
    let config = CompactConfig {
        fanout: 2,
        max_inputs: 2,
        ..CompactConfig::new()
    };
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    let mut all = Vec::new();
    for (batch, from_ms) in [(1, NOON), (2, NOON + 30 * MINUTE)] {
        let mut sent = Vec::new();
        for minute in 0..10 {
            let ts_ms = from_ms + minute * MINUTE + 7;
            sent.push(delta(ts_ms, "a/x", "requests", minute + 1));
            sent.push(event(ts_ms, "a/x", 1, batch * 100 + minute));
        }
        send(&mut driver, from_ms + 10 * MINUTE, (1, batch), &sent);
        all.extend(sent);
        driver.flush(from_ms + 10 * MINUTE).unwrap();
        driver
            .compact(Some("a"), config, from_ms + 10 * MINUTE)
            .unwrap();
    }
    // Only the merged raw block stays, beside the rollups from before it.
    let tier = |tier: &str| {
        let all = blocks(&world).into_iter();
        all.filter(|block| block.0 == tier).collect::<Vec<_>>()
    };
    let (raw, minutes) = (tier("raw"), tier("1m"));
    assert_eq!((raw.len(), minutes.len()), (1, 2), "{:?}", blocks(&world));
    assert!(raw[0].1 < minutes[0].2 && minutes[0].2 < minutes[1].1);
    assert!(raw[0].2 > minutes[1].1);

    let mut driver = world.open(small(LOGGED), NOON + 40 * MINUTE).unwrap();
    for (from_ms, until_ms) in [(0, 10), (0, 40), (30, 35), (5, 32), (10, 30)] {
        for ask in [
            What::Increase("requests", MINUTE),
            What::EventCount,
            What::Events,
        ] {
            let question = Question {
                scope: ScopeKind::Recursive,
                prefix: "a",
                ask,
                every_ms: MINUTE,
                start_ms: NOON + from_ms * MINUTE,
                end_ms: Some(NOON + until_ms * MINUTE),
                code: None,
            };
            let frame = driver
                .query(
                    question.plan(),
                    question.range(),
                    config,
                    NOON + 40 * MINUTE,
                )
                .unwrap();
            let width_ms = width_of(frame.meta().resolution);
            assert_eq!(
                width_ms == 1,
                ask == What::Events || frame.series_count() == 0,
                "{question:?}"
            );
            assert_eq!(
                Answer::of(&frame).by(width_ms),
                question.answer(&all).by(width_ms),
                "{question:?}"
            );
        }
    }
}

/// A compaction may stop at any point, and what it deleted may show up again. All generations of the coarsest tier are
/// then there together with what they were made of.
#[test]
fn every_generation_of_a_block_at_once_is_counted_once() {
    let world = World::default();
    let config = CompactConfig {
        fanout: 2,
        max_inputs: 2,
        ..tiers()
    };
    let mut driver = world.open(small(LOGGED), START).unwrap();
    let mut all = Vec::new();
    for hour in 0..6 {
        let now_ms = START + hour * HOUR + 40 * MINUTE;
        let sent = [
            delta(now_ms - 5, "a/x", "requests", 1 << hour),
            event(now_ms - 5, "a/x", 1, hour),
        ];
        send(&mut driver, now_ms, (1, hour), &sent);
        all.extend(sent);
        driver.flush(now_ms).unwrap();
        driver.compact(Some("a"), config, now_ms).unwrap();
    }
    let now_ms = START + 6 * HOUR;
    let left = blocks(&world).len();
    world.show_deleted();
    let hours = blocks(&world)
        .iter()
        .filter(|block| block.2 - block.1 >= HOUR)
        .count();
    assert!(
        blocks(&world).len() > left + 10 && hours > 6,
        "{:?}",
        blocks(&world)
    );
    for (every_ms, tier) in [(HOUR, Resolution::OneHour), (MINUTE, Resolution::OneMinute)] {
        for ask in [What::Increase("requests", every_ms), What::EventCount] {
            let question = Question {
                scope: ScopeKind::Recursive,
                prefix: "a",
                ask,
                every_ms,
                start_ms: START,
                end_ms: Some(now_ms),
                code: None,
            };
            let frame = driver
                .query(question.plan(), question.range(), config, now_ms)
                .unwrap();
            assert_eq!(frame.meta().resolution, tier);
            let width_ms = width_of(tier);
            assert_eq!(
                Answer::of(&frame).by(width_ms),
                question.answer(&all).by(width_ms)
            );
        }
    }
    assert_eq!(
        driver.compact(Some("a"), config, now_ms).unwrap().stranded,
        0
    );
}

/// What needs steps that a rollup doesn't have is read from raw blocks, and refused once those are gone.
#[test]
fn a_finer_question_is_refused_once_raw_blocks_are_gone() {
    let world = World::default();
    let config = CompactConfig::new();
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    let mut sent = Vec::new();
    for at in 0..30 {
        let ts_ms = NOON + at * 10 * SECOND;
        sent.push(delta(ts_ms, "a/x", "requests", at + 1));
        sent.push(Sent::Level(id("a/x", "load", &[]), ts_ms, at as i64));
    }
    let mut now_ms = NOON + 5 * MINUTE;
    send(&mut driver, now_ms, (1, 1), &sent);
    driver.flush(now_ms).unwrap();
    driver.compact(Some("a"), config, now_ms).unwrap();
    let range = || TimeRange::closed(NOON, NOON + 6 * MINUTE).unwrap();
    let rate = |window_ms, every_ms| {
        let kind = metric("requests", RateOp::Rate { window_ms }, AggregateOp::Sum);
        plan_of(
            selector(ScopeKind::Recursive, "a"),
            kind,
            Vec::new(),
            every_ms,
        )
    };
    let change = || {
        let kind = metric(
            "load",
            RateOp::Delta { window_ms: MINUTE },
            AggregateOp::Sum,
        );
        plan_of(
            selector(ScopeKind::Recursive, "a"),
            kind,
            Vec::new(),
            MINUTE,
        )
    };
    let mut batch = 1;
    let mut later = |driver: &mut StoreDriver, now_ms: u64| {
        batch += 1;
        send(
            driver,
            now_ms,
            (1, batch),
            &[delta(now_ms, "a/x", "requests", 1)],
        );
        driver.flush(now_ms).unwrap();
    };
    for is_kept in [true, false] {
        for plan in [
            rate(10 * SECOND, MINUTE),
            rate(90 * SECOND, 90 * SECOND),
            rate(MINUTE, 90 * SECOND),
            change(),
        ] {
            let result = driver.query(plan, range(), config, now_ms);
            if is_kept {
                let frame = result.unwrap();
                assert_eq!(
                    (frame.meta().resolution, frame.point_count(0)),
                    (Resolution::Raw, Some(30))
                );
            } else {
                assert_eq!(refusal(result), QueryError::ResolutionUnavailable);
            }
        }
        for operator in [RawOperator::Irate, RawOperator::Raw] {
            let result =
                driver.scan_raw_series(scan(operator, "requests", MINUTE), range(), config, now_ms);
            if is_kept {
                assert_eq!(result.unwrap().point_count(0), Some(30));
            } else {
                assert_eq!(refusal(result), QueryError::ResolutionUnavailable);
            }
        }
        // The same numbers come from the rollups, whether raw blocks are left or not.
        for frame in [
            driver
                .query(rate(MINUTE, MINUTE), range(), config, now_ms)
                .unwrap(),
            driver
                .query(
                    increase("a", "requests", 2 * MINUTE, MINUTE),
                    range(),
                    config,
                    now_ms,
                )
                .unwrap(),
            driver
                .scan_raw_series(
                    scan(RawOperator::Increase, "requests", MINUTE),
                    range(),
                    config,
                    now_ms,
                )
                .unwrap(),
        ] {
            assert_eq!(
                (frame.meta().resolution, frame.point_count(0)),
                (Resolution::OneMinute, Some(5))
            );
            assert_eq!(Answer::of(&frame).total(), 30 * 31 / 2);
        }
        let unaligned = TimeRange::closed(NOON + 1, NOON + 6 * MINUTE).unwrap();
        let result = driver.query(rate(MINUTE, MINUTE), unaligned, config, now_ms);
        assert_eq!(result.is_ok(), is_kept);
        now_ms += 8 * DAY;
        driver.advance_clock(now_ms);
        if !is_kept {
            break;
        }
        // The last block of a tier always stays, so there has to be another one.
        later(&mut driver, now_ms);
        driver.compact(Some("a"), config, now_ms).unwrap();
        let mut raw = blocks(&world).into_iter().filter(|block| block.0 == "raw");
        assert!(raw.all(|block| block.1 > NOON + DAY));
    }
    // Each tier in turn has the same increase of the hour, and then nothing has it.
    // Only the hours are left after a month.
    let hour = || TimeRange::closed(NOON, NOON + HOUR).unwrap();
    for (days, tier) in [
        (8, Some(Resolution::OneHour)),
        (31, Some(Resolution::OneHour)),
        (401, None),
    ] {
        now_ms = now_ms.max(NOON + days * DAY + HOUR);
        later(&mut driver, now_ms);
        driver.compact(Some("a"), config, now_ms).unwrap();
        let result = driver.query(
            increase("a", "requests", HOUR, HOUR),
            hour(),
            config,
            now_ms,
        );
        match tier {
            Some(tier) => {
                let frame = result.unwrap();
                assert_eq!(
                    (frame.meta().resolution, Answer::of(&frame).total()),
                    (tier, 465)
                );
            }
            None => assert_eq!(refusal(result), QueryError::ResolutionUnavailable),
        }
        assert_eq!(
            driver
                .query(rate(MINUTE, MINUTE), hour(), config, now_ms)
                .is_ok(),
            days == 8
        );
    }
}

/// Hours in which nothing came are no gap in what is stored.
#[test]
fn quiet_hours_and_wide_ranges_are_answered() {
    let world = World::default();
    let config = CompactConfig::new();
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    let all = [
        delta(NOON, "a/x", "requests", 3),
        delta(NOON + 3 * HOUR, "a/x", "requests", 4),
    ];
    for (at, sent) in all.iter().enumerate() {
        send(
            &mut driver,
            sent.ts_ms(),
            (1, at as u64),
            std::slice::from_ref(sent),
        );
        driver.flush(sent.ts_ms()).unwrap();
    }
    let now_ms = NOON + 3 * HOUR + SECOND;
    for (range, total) in [
        (TimeRange::closed(START, START + 2 * DAY).unwrap(), 7),
        (TimeRange::live(START), 7),
        (TimeRange::closed(NOON + 1, NOON + 3 * HOUR + 1).unwrap(), 4),
        (TimeRange::closed(NOON + HOUR, NOON + 2 * HOUR).unwrap(), 0),
        (TimeRange::live(NOON + HOUR), 4),
    ] {
        for every_ms in [10 * SECOND, MINUTE] {
            let frame = driver
                .query(
                    increase("a", "requests", every_ms, every_ms),
                    range,
                    config,
                    now_ms,
                )
                .unwrap();
            assert_eq!(Answer::of(&frame).total(), total);
            assert_eq!(frame.quality_count(), 0);
        }
    }
    let frame = driver
        .query(
            increase("nobody", "requests", MINUTE, MINUTE),
            TimeRange::live(START),
            config,
            now_ms,
        )
        .unwrap();
    assert_eq!((frame.series_count(), frame.meta().handoff_ms), (0, START));
}

/// A verified restart sets the retention clock, even if an earlier boot used a future date.
#[test]
fn a_future_checkpoint_does_not_expire_current_queries() {
    let world = World::default();
    let future = NOW + 365 * DAY;
    let mut driver = world.open(small(LOGGED), future).unwrap();
    send(
        &mut driver,
        future,
        (1, 1),
        &[delta(future, "a/x", "requests", 3)],
    );
    driver.flush(future).unwrap();
    drop(driver);
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    send(
        &mut driver,
        NOW,
        (2, 1),
        &[delta(NOW, "a/x", "requests", 7)],
    );
    driver.flush(NOW).unwrap();
    let frame = driver
        .query(
            increase("a", "requests", SECOND, SECOND),
            TimeRange::closed(NOW, NOW + SECOND).unwrap(),
            CompactConfig::new(),
            NOW,
        )
        .unwrap();
    assert_eq!(Answer::of(&frame).total(), 7);
}

/// One stream from an hour rollup through a minute rollup, a raw block and the ring to what comes in live.
#[test]
fn one_stream_goes_from_the_coarsest_tier_to_the_live_ring() {
    let world = World::default();
    let config = tiers();
    let mut driver = world.open(small(LOGGED), START).unwrap();
    let mut all = Vec::new();
    let mut batch = 0;
    let mut put = |driver: &mut StoreDriver, all: &mut Vec<Sent>, now_ms, sent: Vec<Sent>| {
        batch += 1;
        send(driver, now_ms, (1, batch), &sent);
        all.extend(sent);
    };
    let sample = |ts_ms, seq| {
        vec![
            delta(ts_ms, "a/x", "requests", 1u64 << seq),
            event(ts_ms, "a/x", 1, seq),
            event(ts_ms, "a/x", 1, seq + 100),
        ]
    };
    // One hour is over and the next one isn't, so that has no rollup of it yet. Then comes what no compaction saw.
    for (now_ms, seq) in [
        (START + 10 * MINUTE, 1),
        (START + 65 * MINUTE, 2),
        (START + 2 * HOUR, 3),
    ] {
        put(&mut driver, &mut all, now_ms, sample(now_ms - SECOND, seq));
        driver.flush(now_ms).unwrap();
        if seq < 3 {
            driver.compact(Some("a"), config, now_ms + MINUTE).unwrap();
        }
    }
    let mut now_ms = START + 2 * HOUR + MINUTE;
    put(&mut driver, &mut all, now_ms, sample(now_ms, 4));

    let question = |ask| Question {
        scope: ScopeKind::Recursive,
        prefix: "a",
        ask,
        every_ms: HOUR,
        start_ms: START,
        end_ms: None,
        code: None,
    };
    let mut followers = Vec::new();
    for ask in [
        What::Increase("requests", HOUR),
        What::EventCount,
        What::Events,
    ] {
        let question = question(ask);
        let id = driver
            .subscribe(question.plan(), question.range(), config, now_ms)
            .unwrap();
        followers.push(Follower::new(id, question));
    }
    // What comes before anyone reads the history is no part of it, however late it is.
    put(
        &mut driver,
        &mut all,
        now_ms,
        vec![delta(now_ms - 10 * MINUTE, "a/x", "requests", 1 << 20)],
    );
    let mut histories = Vec::new();
    for follower in &mut followers {
        let frame = follower.next(&mut driver, now_ms).unwrap();
        histories.push((frame.meta().resolution, Answer::of(&frame).by(HOUR)));
    }
    let stored = &all[..all.len() - 1];
    for ((tier, answer), follower) in histories.iter().zip(&followers) {
        assert_eq!(*answer, follower.question.answer(stored).by(HOUR));
        assert_eq!(
            *tier == Resolution::Raw,
            follower.question.ask == What::Events
        );
    }
    // Each tier that is in the way has something that no other one has.
    let mut tiers = [false; 3];
    for chunk in world.stored().of("requests") {
        tiers[chunk.resolution as usize] |= !chunk.counts.is_empty();
    }
    assert_eq!(tiers, [true; 3]);

    for step in 1..=5u64 {
        now_ms += SECOND;
        // Some from before all that was seen, some of the very same instant, and a flush in the middle of it.
        let sent = vec![
            delta(
                now_ms - step * 2 * MINUTE,
                "a/x",
                "requests",
                1 << (20 + step),
            ),
            delta(now_ms, "a/y", "requests", step),
            event(now_ms - MINUTE, "a/x", 1, 10 + step),
            event(now_ms - MINUTE, "a/x", 1, 20 + step),
        ];
        put(&mut driver, &mut all, now_ms, sent);
        if step == 3 {
            driver.flush(now_ms).unwrap();
            driver.compact(Some("a"), config, now_ms).unwrap();
        }
        if step != 2 {
            for follower in &mut followers {
                while follower.next(&mut driver, now_ms).is_some() {}
            }
        }
    }
    now_ms += 2 * SECOND;
    for follower in &mut followers {
        while follower.next(&mut driver, now_ms).is_some() {}
        assert!(follower.last.unwrap().sequence >= 3);
        follower.check(&all);
    }
    // After a restart another reader has all of it, and what a new run sends isn't taken for that of the old one.
    drop(driver);
    let mut driver = world.open(small(LOGGED), now_ms).unwrap();
    let question = question(What::Events);
    let id = driver
        .subscribe(question.plan(), question.range(), config, now_ms)
        .unwrap();
    let mut follower = Follower::new(id, question);
    follower.next(&mut driver, now_ms).unwrap();
    let again = [
        event(now_ms, "a/x", 2, 1),
        event(now_ms, "a/x", 2, 2),
        event(now_ms - MINUTE, "a/x", 2, 3),
    ];
    send(&mut driver, now_ms, (2, 1), &again);
    all.extend(again);
    // The old one comes again in a new batch. The ring doesn't know it any more, but the stream does.
    let old = all[1].clone();
    let recent = all
        .iter()
        .rfind(|sent| matches!(sent, Sent::Event((_, _, 1, _), ..)))
        .unwrap()
        .clone();
    assert!(old.ts_ms() < now_ms - HOUR);
    send(&mut driver, now_ms, (1, 1000), &[recent]);
    now_ms += 2 * SECOND;
    while follower.next(&mut driver, now_ms).is_some() {}
    follower.check(&all);
}

/// Events as they are come from raw blocks even if the hour is rolled up. A count takes what a rollup has as well, and
/// the rest from raw pages and the ring, without counting an event of a rollup that comes again.
#[test]
fn events_and_their_counts_have_each_event_once() {
    let world = World::default();
    let config = CompactConfig::new();
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    let mut all: Vec<_> = (0..5)
        .map(|seq| event(NOON + seq / 2, "a/x", 1, seq))
        .collect();
    send(&mut driver, NOON + SECOND, (1, 1), &all);
    driver.flush(NOON + SECOND).unwrap();
    driver
        .compact(Some("a"), config, NOON + 61 * SECOND)
        .unwrap();
    drop(driver);
    let mut driver = world.open(small(LOGGED), NOON + 62 * SECOND).unwrap();
    // Two of them again, and a new one: first as a raw block, then as what the ring has.
    let mut now_ms = NOON + 62 * SECOND;
    for (batch, seq, is_flushed) in [(2, 5, true), (3, 6, false)] {
        let new = event(NOON + seq, "a/x", 1, seq);
        send(
            &mut driver,
            now_ms,
            (1, batch),
            &[all[0].clone(), new.clone(), all[3].clone()],
        );
        all.push(new);
        if is_flushed {
            driver.flush(now_ms).unwrap();
        }
        now_ms += SECOND;
        for ask in [What::Events, What::EventCount] {
            let question = Question {
                scope: ScopeKind::Exact,
                prefix: "a/x",
                ask,
                every_ms: HOUR,
                start_ms: NOON,
                end_ms: Some(NOON + HOUR),
                code: None,
            };
            let frame = driver
                .query(question.plan(), question.range(), config, now_ms)
                .unwrap();
            let answer = Answer::of(&frame);
            let width_ms = width_of(frame.meta().resolution);
            assert_eq!(answer.by(width_ms), question.answer(&all).by(width_ms));
            if ask == What::EventCount {
                assert_eq!(
                    (frame.series_count(), answer.total(), width_ms),
                    (1, all.len() as u64, MINUTE)
                );
                assert_eq!(frame.series_kind(0), Some(SeriesKind::EventCount));
            } else {
                assert_eq!(
                    (frame.event_field_key(0, 0), frame.event_field_value(0, 0)),
                    (Some("reason"), Some("test"))
                );
                assert_eq!(width_ms, 1);
            }
        }
    }
    let raw = TimeRange::closed(NOON, NOON + HOUR).unwrap();
    now_ms += 8 * DAY;
    driver.advance_clock(now_ms);
    driver.flush(now_ms).unwrap();
    let plan = plan_of(
        selector(ScopeKind::Recursive, "a"),
        events(None, false),
        Vec::new(),
        MINUTE,
    );
    assert_eq!(
        refusal(driver.query(plan, raw, config, now_ms)),
        QueryError::ResolutionUnavailable
    );
}

const FOLDED: u8 = 1;
const EXCLUDED: u8 = 2;
const SHED: u8 = 4;
const LAGGED: u8 = 8;
const MISMATCHED: u8 = 16;

#[test]
fn an_uncertain_live_increase_warns_followers_and_range_readers() {
    for follow in [false, true] {
        let world = World::default();
        let config = small(LOGGED);
        let mut d = world.open(config, NOON).unwrap();
        let first = Frame::new(1, 1)
            .total(NOON, "a/x", "requests", 10, Some(NOON - 1))
            .total(NOON + 20, "a/x", "requests", 1000, None);
        commit(&mut d, NOON, &system(1), &first.encode());
        let compact = CompactConfig::new();
        let id = d
            .subscribe(host_plan(0), TimeRange::live(NOON), compact, NOON)
            .unwrap();
        let initial = d.next_frame(id, NOON).unwrap().unwrap();
        assert!(Answer::of(&initial).quality.is_empty());
        let other = d
            .subscribe(
                increase("b", "requests", SECOND, SECOND),
                TimeRange::live(NOON),
                compact,
                NOON,
            )
            .unwrap();
        d.next_frame(other, NOON).unwrap().unwrap();
        let later = Frame::new(1, 2)
            .total(NOON + 30, "a/x", "requests", 1003, Some(NOON + 7))
            .total(NOON + 30, "b", "requests", 8, Some(NOON));
        commit(&mut d, NOON, &system(1), &later.encode());
        let now = NOON + SECOND;
        let frame = if follow {
            let other = Answer::of(&d.next_frame(other, now).unwrap().unwrap());
            assert_eq!(other.total(), 8);
            assert!(other.quality.is_empty());
            d.next_frame(id, now).unwrap().unwrap()
        } else {
            drop(d);
            let mut d = world.open(config, now).unwrap();
            d.query(
                host_plan(0),
                TimeRange::closed(NOON, now).unwrap(),
                compact,
                now,
            )
            .unwrap()
        };
        let answer = Answer::of(&frame);
        assert_eq!(answer.total(), if follow { 3 } else { 1003 });
        assert_eq!(answer.quality.get("a/x"), Some(&LAGGED), "follow={follow}");
    }
}

#[test]
fn a_late_end_alone_keeps_its_warning_through_compaction() {
    let world = World::default();
    let mut d = world.open(small(LOGGED), NOON).unwrap();
    let first = Frame::new(1, 1)
        .total(NOON, "a", "requests", 10, None)
        .total(NOON + 20, "a", "requests", 1000, None);
    commit(&mut d, NOON, &system(1), &first.encode());
    d.flush(NOON).unwrap();
    let end = Frame::new(1, 2).sample(
        NOON + 5,
        "a",
        "requests",
        &[],
        crate::wire::SeriesKind::UntypedEndOfSeries,
        None,
        crate::wire::SampleValue::EndOfSeries,
    );
    commit(&mut d, NOON, &system(1), &end.encode());
    let compact = CompactConfig::new();
    let range = TimeRange::closed(NOON, NOON + MINUTE).unwrap();
    for now in [NOON + SECOND, NOON + 2 * MINUTE] {
        if now > NOON + MINUTE {
            d.compact(Some("a"), compact, now).unwrap();
        }
        let frame = d
            .query(
                increase("a", "requests", MINUTE, MINUTE),
                range,
                compact,
                now,
            )
            .unwrap();
        let answer = Answer::of(&frame);
        assert_eq!(answer.total(), 990);
        assert_eq!(answer.quality.get("a"), Some(&LAGGED));
    }
}

#[test]
fn a_refusal_at_the_root_is_only_the_refused_tenants_loss() {
    let mut config = small(LOGGED);
    config.max_children_per_prefix = 1;
    let world = World::default();
    let mut driver = world.open(config, NOON).unwrap();
    let range = TimeRange::closed(NOON, NOON + SECOND).unwrap();
    let check = |driver: &mut StoreDriver| {
        let plan = Plan::new(
            selector(ScopeKind::Recursive, "b"),
            metric("load", RateOp::Raw, AggregateOp::Sum),
            Vec::new(),
            WindowSpec {
                every_ms: SECOND,
                staleness_ms: 30_000,
            },
        )
        .unwrap();
        let plan = authorize_plan(plan, Grant::parse("b").unwrap()).unwrap();
        let frame = driver
            .query(plan, range, CompactConfig::new(), NOON)
            .unwrap();
        assert_eq!(frame.point_signed(0, 0), Some(7));
        assert_eq!(Answer::of(&frame).quality, BTreeMap::new());
    };
    commit(
        &mut driver,
        NOON,
        &system(1),
        &Frame::new(1, 1).gauge(NOON, "b/here", "load", 7).encode(),
    );
    check(&mut driver);
    commit(
        &mut driver,
        NOON,
        &system(1),
        &Frame::new(1, 2)
            .gauge(NOON, "a/no-room", "load", 8)
            .encode(),
    );
    let check = |driver: &mut StoreDriver| {
        check(driver);
        for (tenant, bits) in [("a", SHED), ("c", 0)] {
            refused::check(
                driver,
                tenant,
                range,
                CompactConfig::new(),
                NOON,
                SECOND,
                bits,
            );
        }
    };
    let root = |driver: &mut StoreDriver| {
        let scan = RawScan::new(
            ReadGrant::new(Grant::root(), PrincipalRole::System).unwrap(),
            None,
            Some("load".into()),
            vec![],
            SECOND,
            SECOND,
            RawOperator::Raw,
        )
        .unwrap();
        let frame = driver
            .scan_raw_series(scan, range, CompactConfig::new(), NOON)
            .unwrap();
        assert_eq!(
            Answer::of(&frame).quality,
            BTreeMap::from([(String::new(), SHED), ("a".into(), SHED)])
        );
    };
    root(&mut driver);
    check(&mut driver);
    assert!(driver.flush(NOON).unwrap());
    check(&mut driver);
    root(&mut driver);
}

/// Both the root and b/busy have refused a gauge and an event. Only the root has folded a delta.
/// The same marks are in the ring cut, each flush, the merged raw block and the rollup.
#[test]
fn loss_follows_the_selected_branch_up_to_the_tenant() {
    let mut config = small(LOGGED);
    config.max_children_per_prefix = 2;
    let world = World::default();
    let mut driver = world.open(config, NOON).unwrap();
    let tiers = CompactConfig {
        fanout: 2,
        ..CompactConfig::new()
    };
    let range = TimeRange::closed(NOON, NOON + MINUTE).unwrap();
    let write = |driver: &mut StoreDriver, batch, time| {
        let frame = Frame::new(1, batch)
            .delta(time, "b/quiet", "hits", 1)
            .delta(time, "b/busy/x", "hits", 1)
            .delta(time, "b/busy/y", "hits", 1)
            .delta(time, "c", "hits", 1)
            .gauge(time, "b/busy/z", "load", 2)
            .gauge(time, "a", "load", 3)
            .delta(time, "a", "spilled", 4)
            .event(batch, time, "b/quiet", "start")
            .event(batch, time, "b/busy/z", "start")
            .event(batch, time, "a", "start");
        commit(driver, time, &system(1), &frame.encode());
    };
    let local = BTreeMap::from([("b/busy".to_owned(), SHED | LAGGED)]);
    let mut all = local.clone();
    all.insert(String::new(), FOLDED | SHED | LAGGED);
    all.insert("a".to_owned(), SHED | LAGGED);
    let check = |driver: &mut StoreDriver, now, step, tier, batches: u64| {
        // An absent child still inherits its nearest ancestor's loss. A sibling does not.
        for (path, marks) in [
            ("b", &local),
            ("b/busy", &local),
            ("b/busy/z", &local),
            ("b/busyish", &BTreeMap::new()),
            ("b/quiet", &BTreeMap::new()),
        ] {
            for kind in [
                metric(
                    "hits",
                    RateOp::Increase { window_ms: step },
                    AggregateOp::Sum,
                ),
                events(None, false),
                events(Some("start"), true),
            ] {
                let plan = plan_of(selector(ScopeKind::Recursive, path), kind, vec![], step);
                let frame = driver.query(plan, range, tiers, now).unwrap();
                assert_eq!(&Answer::of(&frame).quality, marks, "{tier:?} {path}");
            }
        }
        let excluded = driver
            .query(
                increase("b/quiet", "spilled", step, step),
                range,
                tiers,
                now,
            )
            .unwrap();
        assert_eq!(excluded.series_count(), 0);
        assert_eq!(
            Answer::of(&excluded).quality,
            BTreeMap::from([(String::new(), EXCLUDED)])
        );
        // Selecting a tenant with the root grant is still scoped. Only an unrestricted scan sees everything.
        for (access, path, marks, hits) in [
            (
                ReadGrant::new(Grant::root(), PrincipalRole::System).unwrap(),
                None,
                &all,
                4,
            ),
            (
                ReadGrant::new(Grant::root(), PrincipalRole::System).unwrap(),
                Some("b"),
                &local,
                3,
            ),
            (
                ReadGrant::new(Grant::parse("b").unwrap(), PrincipalRole::Tenant).unwrap(),
                Some("b/busy/x"),
                &local,
                1,
            ),
        ] {
            let scan = RawScan::new(
                access,
                path.map(|s| selector(ScopeKind::Recursive, s)),
                Some("hits".to_owned()),
                vec![],
                step,
                step,
                RawOperator::Increase,
            )
            .unwrap();
            let frame = driver.scan_raw_series(scan, range, tiers, now).unwrap();
            assert_eq!(frame.meta().resolution, tier);
            let answer = Answer::of(&frame);
            assert_eq!(answer.total(), hits * batches);
            assert_eq!(&answer.quality, marks, "{tier:?} {path:?}");
        }
    };
    write(&mut driver, 1, NOON);
    check(&mut driver, NOON, SECOND, Resolution::Raw, 1);
    assert!(driver.flush(NOON).unwrap());
    check(&mut driver, NOON, SECOND, Resolution::Raw, 1);
    write(&mut driver, 2, NOON + SECOND);
    assert!(driver.flush(NOON + SECOND).unwrap());
    let now = NOON + 2 * MINUTE;
    for tenant in [None, Some("a"), Some("b"), Some("c")] {
        let result = driver.compact(tenant, tiers, now).unwrap();
        assert_eq!(result.deleted, 2);
    }
    check(&mut driver, now, SECOND, Resolution::Raw, 2);
    check(&mut driver, now, MINUTE, Resolution::OneMinute, 2);
}

/// What is wrong is said where it is, by the ring, a raw block, a rollup and a live frame alike.
#[test]
fn what_is_wrong_at_one_scope_says_nothing_of_another() {
    let mut config = small(LOGGED);
    config.max_series_per_scope = 3;
    config.max_children_per_prefix = 4;
    let tiers = CompactConfig::new();
    let world = World::default();
    let mut driver = world.open(config, NOON).unwrap();
    let kind = metrics_wire::SeriesKind::DeltaCounterInt { window_ms: 1000 };
    let batch = |batch_id: u64, ts_ms: u64| {
        let mut frame = Frame::new(1, batch_id)
            .delta(ts_ms, "a/quiet", "hits", 1)
            .delta(ts_ms, "a/quiet", "mixed", 1)
            .gauge(ts_ms, "a/other", "mixed", 5);
        for series in 0..40u64 {
            frame = frame.sample(
                ts_ms,
                "a/noisy",
                "hits",
                &[("id", &series.to_string())],
                kind,
                None,
                integer(1),
            );
        }
        // One tenant too many, which the root then has.
        for tenant in ["b", "c", "d", "e", "f"] {
            frame = frame.delta(ts_ms, tenant, "hits", 1);
        }
        frame.encode()
    };
    let ask = |scope: &str, name: &str, code: Option<&str>| {
        let equal = code.map(|code| LabelPredicate {
            key: "id".to_owned(),
            op: PredicateOp::Equal(code.to_owned()),
        });
        let kind = metric(
            name,
            RateOp::Increase { window_ms: MINUTE },
            AggregateOp::Sum,
        );
        plan_of(
            selector(ScopeKind::Recursive, scope),
            kind,
            equal.into_iter().collect(),
            MINUTE,
        )
    };
    let wrong = |marks: &[(&str, u8)]| {
        marks
            .iter()
            .map(|(scope, bits)| (scope.to_string(), *bits))
            .collect::<BTreeMap<_, _>>()
    };
    let check = |frame: RangeFrame, scope: &str, what: &str| {
        let answer = Answer::of(&frame);
        // The root's overflow may have something of any tenant.
        let mut expected = match scope {
            "a" | "a/noisy" => wrong(&[("a/noisy", FOLDED)]),
            _ => wrong(&[]),
        };
        expected.insert(String::new(), EXCLUDED);
        assert_eq!(answer.quality, expected, "{scope} {what}");
        let total = match scope {
            "a" => 41,
            "a/noisy" => 40,
            _ => 1,
        };
        assert_eq!(answer.total(), total, "{scope} {what}");
        let folded = (0..frame.series_count())
            .filter(|at| frame.series_class(*at) != Some(OverflowClass::Exact));
        for at in folded {
            assert_eq!(frame.series_scope(at), Some("a/noisy"));
        }
    };
    let range = TimeRange::closed(NOON, NOON + HOUR).unwrap();
    let mut followers = Vec::new();
    for scope in ["a", "a/noisy", "a/quiet", "b"] {
        followers.push((
            scope,
            driver
                .subscribe(ask(scope, "hits", None), TimeRange::live(NOON), tiers, NOON)
                .unwrap(),
        ));
    }
    for (_, id) in &followers {
        assert_eq!(
            driver
                .next_frame(*id, NOON)
                .unwrap()
                .unwrap()
                .series_count(),
            0
        );
    }
    commit(&mut driver, NOON, &system(1), &batch(1, NOON));
    for (scope, id) in followers {
        check(
            driver.next_frame(id, NOON + 2 * SECOND).unwrap().unwrap(),
            scope,
            "live",
        );
    }
    for what in ["ring", "raw", "rolled up"] {
        for scope in ["a", "a/noisy", "a/quiet", "b"] {
            let frame = driver
                .query(ask(scope, "hits", None), range, tiers, NOON + 2 * SECOND)
                .unwrap();
            let is_rolled = frame.meta().resolution == Resolution::OneMinute;
            assert_eq!(is_rolled, what == "rolled up");
            check(frame, scope, what);
        }
        // One of the labels may have been folded, so the answer may lack some of it. One that has room is whole.
        let frame = driver
            .query(
                ask("a/noisy", "hits", Some("0")),
                range,
                tiers,
                NOON + 2 * SECOND,
            )
            .unwrap();
        let quality = Answer::of(&frame).quality;
        assert_eq!(quality["a/noisy"], FOLDED | EXCLUDED, "{what}");
        // A gauge can't be increased, so it is left out where a counter has the name too. Alone it is refused.
        let frame = driver
            .query(ask("a", "mixed", None), range, tiers, NOON + 2 * SECOND)
            .unwrap();
        let answer = Answer::of(&frame);
        assert_eq!(
            (answer.total(), answer.quality.get("a/other")),
            (1, Some(&MISMATCHED)),
            "{what}"
        );
        assert_eq!(answer.quality.get("a/quiet"), None);
        let result = driver.query(
            ask("a/other", "mixed", None),
            range,
            tiers,
            NOON + 2 * SECOND,
        );
        assert_eq!(refusal(result), QueryError::TypeMismatch, "{what}");
        assert_eq!(driver.engine().reader_count(), 4);

        // A scan has every series by itself. Without a selector it has the root's overflow too.
        let one = driver
            .scan_raw_series(
                scan(RawOperator::Increase, "hits", MINUTE),
                range,
                tiers,
                NOON + 2 * SECOND,
            )
            .unwrap();
        let exact = (0..one.series_count())
            .filter(|at| one.series_class(*at) == Some(OverflowClass::Exact))
            .count();
        assert_eq!((Answer::of(&one).total(), exact), (41, 4), "{what}");
        let folded = (0..one.series_count())
            .find(|at| one.series_class(*at) != Some(OverflowClass::Exact))
            .unwrap();
        assert_eq!(
            (
                one.series_label_key(folded, 0),
                one.series_label_folded(folded, 0)
            ),
            (Some("id"), Some(true)),
            "{what}"
        );
        // The folded series at a/noisy could include a descendant. Other subtrees
        // and overflow above the credential must never contribute even a warning.
        for (op, excluded) in [
            (PredicateOp::Equal("a/noisy/x".into()), true),
            (PredicateOp::Prefix("a/noisy/x".into()), true),
            (
                PredicateOp::In(vec!["a/noisy/x".into(), "b/x".into()]),
                true,
            ),
            (PredicateOp::Glob("a/n?isy/*/x".into()), true),
            (PredicateOp::Glob("*eu*".into()), true),
            (PredicateOp::Glob("a/*canary".into()), true),
            (PredicateOp::Equal("a/noisy2/x".into()), false),
            (PredicateOp::Glob("a/quiet/*".into()), false),
            (PredicateOp::Equal("b".into()), false),
        ] {
            let mut narrowed = RawScan::new(
                ReadGrant::new(Grant::parse("a").unwrap(), PrincipalRole::Tenant).unwrap(),
                Some(selector(ScopeKind::Recursive, "a")),
                Some("hits".into()),
                Vec::new(),
                MINUTE,
                MINUTE,
                RawOperator::Increase,
            )
            .unwrap();
            narrowed.narrow_scope(op).unwrap();
            let frame = driver
                .scan_raw_series(narrowed, range, tiers, NOON + 2 * SECOND)
                .unwrap();
            assert_eq!(frame.series_count(), 0, "{what}");
            let quality = Answer::of(&frame).quality;
            assert!(!quality.contains_key(""), "{what}");
            assert_eq!(
                quality.get("a/noisy").copied().unwrap_or(0) & EXCLUDED != 0,
                excluded,
                "{what}"
            );
        }
        let everything = RawScan::new(
            ReadGrant::new(Grant::root(), PrincipalRole::System).unwrap(),
            None,
            Some("hits".to_owned()),
            Vec::new(),
            MINUTE,
            MINUTE,
            RawOperator::Increase,
        )
        .unwrap();
        let everything = driver
            .scan_raw_series(everything, range, tiers, NOON + 2 * SECOND)
            .unwrap();
        assert_eq!(Answer::of(&everything).total(), 46, "{what}");
        assert!(
            (0..everything.series_count()).any(|at| everything.series_scope(at) == Some("")),
            "{what}"
        );
        match what {
            "ring" => assert!(driver.flush(NOON + 2 * SECOND).unwrap()),
            _ => {
                for tenant in [Some("a"), Some("b"), Some("c"), Some("d"), None] {
                    driver.compact(tenant, tiers, NOON + 2 * MINUTE).unwrap();
                }
            }
        }
    }
    for grant in ["a", "b/c"] {
        let scan = RawScan::new(
            ReadGrant::new(Grant::parse(grant).unwrap(), PrincipalRole::Tenant).unwrap(),
            None,
            None,
            Vec::new(),
            1,
            1,
            RawOperator::Raw,
        );
        assert_eq!(
            scan.err(),
            Some(QueryError::Unauthorized),
            "only the root may scan everything"
        );
    }
    let other = RawScan::new(
        ReadGrant::new(Grant::parse("a").unwrap(), PrincipalRole::Tenant).unwrap(),
        Some(selector(ScopeKind::Recursive, "ab")),
        None,
        Vec::new(),
        1,
        1,
        RawOperator::Raw,
    );
    assert_eq!(other.err(), Some(QueryError::Unauthorized));
    // A relay root scan cannot select `.self` or its descendants explicitly.
    for path in [".self", ".self/node"] {
        let denied = RawScan::new(
            ReadGrant::new(Grant::root(), PrincipalRole::Relay).unwrap(),
            Some(selector(ScopeKind::Recursive, path)),
            None,
            Vec::new(),
            1,
            1,
            RawOperator::Raw,
        );
        assert_eq!(denied.err(), Some(QueryError::Unauthorized), "{path}");
    }
}

/// A compaction leaves every block alone that somebody still reads, and nobody holds one for longer than that.
#[test]
fn a_reader_holds_its_blocks_until_it_is_through() {
    let config = CompactConfig {
        fanout: 2,
        max_inputs: 2,
        ..tiers()
    };
    let filled = || {
        let world = World::default();
        let mut driver = world.open(small(LOGGED), NOON).unwrap();
        for at in 0..4 {
            let now_ms = NOON + at * MINUTE;
            send(
                &mut driver,
                now_ms,
                (1, at),
                &[delta(now_ms, "a/x", "requests", at + 1)],
            );
            driver.flush(now_ms).unwrap();
        }
        (world, driver)
    };
    let now_ms = NOON + 4 * MINUTE;
    let subscribe = |driver: &mut StoreDriver| {
        driver
            .subscribe(
                increase("a", "requests", SECOND, SECOND),
                TimeRange::live(NOON),
                config,
                now_ms,
            )
            .unwrap()
    };

    let (world, mut driver) = filled();
    let held = blocks(&world);
    let (one, other) = (subscribe(&mut driver), subscribe(&mut driver));
    assert_eq!(driver.engine().lease_count(), 8);
    // All four are merged and rolled up, but not deleted.
    assert!(driver.compact(Some("a"), config, now_ms).unwrap().written > 0);
    let is_there = |world: &World| {
        held.iter()
            .all(|block| world.state().objects.contains_key(&block.3))
    };
    assert!(is_there(&world) && blocks(&world).len() > 4);
    assert_eq!(
        Answer::of(&driver.next_frame(one, now_ms).unwrap().unwrap()).total(),
        10
    );
    assert_eq!(driver.engine().lease_count(), 4);
    driver.compact(Some("a"), config, now_ms).unwrap();
    assert!(is_there(&world), "the other one still reads them");
    assert!(driver.unsubscribe(other) && !driver.unsubscribe(other));
    assert_eq!(
        (
            driver.engine().lease_count(),
            driver.engine().reader_count()
        ),
        (0, 1)
    );
    assert!(driver.compact(Some("a"), config, now_ms).unwrap().deleted >= 4);
    assert!(!is_there(&world));
    assert!(
        driver
            .next_frame(one, now_ms + 2 * SECOND)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        refusal(driver.next_frame(other, now_ms)),
        QueryError::Invalid
    );

    // Whichever read fails, nothing is held after it, and the next try has everything.
    let (world, mut driver) = filled();
    for is_live in [true, false] {
        let mut done = false;
        for reads in 0..100 {
            // Nothing is in the cache of a store that was just opened.
            drop(driver);
            driver = world.open(small(LOGGED), now_ms).unwrap();
            world.state().reads_left = Some(reads);
            let plan = increase("a", "requests", SECOND, SECOND);
            let range = TimeRange::live(NOON);
            let result = if is_live {
                driver
                    .subscribe(plan, range, config, now_ms)
                    .and_then(|id| driver.next_frame(id, now_ms).map(Option::unwrap))
            } else {
                driver.query(plan, range, config, now_ms)
            };
            world.state().reads_left = None;
            assert_eq!(driver.engine().lease_count(), 0);
            assert_eq!(
                driver.engine().reader_count(),
                usize::from(is_live && result.is_ok())
            );
            match result {
                Ok(frame) => {
                    assert_eq!(Answer::of(&frame).total(), 10);
                    assert!(reads >= 4);
                    done = true;
                    break;
                }
                Err(error) => assert!(matches!(error, DriverError::Object(_)), "{error}"),
            }
            assert_eq!(
                Answer::of(
                    &driver
                        .query(
                            increase("a", "requests", SECOND, SECOND),
                            range,
                            config,
                            now_ms
                        )
                        .unwrap()
                )
                .total(),
                10
            );
        }
        assert!(done);
    }
}

/// A damaged block is never read as if it had less in it.
#[test]
fn a_reader_refuses_what_is_not_its_store() {
    let world = World::default();
    let config = CompactConfig::new();
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    send(
        &mut driver,
        NOON,
        (1, 1),
        &[delta(NOON, "a/x", "requests", 1)],
    );
    driver.flush(NOON).unwrap();
    let ask = |driver: &mut StoreDriver| {
        driver.query(
            increase("a", "requests", SECOND, SECOND),
            TimeRange::live(NOON),
            config,
            NOON,
        )
    };
    let name = blocks(&world).remove(0).3;
    let block = world.state().objects[&name].clone();

    for at in [0, 4, block.len() / 2, block.len() - 1] {
        let mut damaged = block.clone();
        damaged[at] ^= 1;
        world.state().objects.insert(name.clone(), damaged);
        let mut driver = world.open(small(LOGGED), NOON).unwrap();
        world.state().reads.clear();
        assert!(matches!(
            ask(&mut driver),
            Err(DriverError::Store(StoreError::Corrupt))
        ));
        assert_eq!(driver.engine().reader_count(), 0);
        assert_eq!(
            world.state().reads,
            [(Some(ByteRange::Suffix(65536)), block.len())]
        );
    }
    let mut legacy = block.clone();
    legacy[..4].copy_from_slice(b"MB03");
    legacy[block.len() - 4..].copy_from_slice(b"MB03");
    world.state().objects.insert(name.clone(), legacy.clone());
    let mut cold = world.open(small(LOGGED), NOON).unwrap();
    assert!(ask(&mut cold).is_err());
    assert!(cold.compact(Some("a"), config, NOON).is_err());
    assert_eq!(world.state().objects[&name], legacy);
    assert!(world.state().deleted.is_empty());
    world.state().objects.insert(name, block);
    world
        .state()
        .objects
        .insert("a/raw/odd.blk".to_owned(), Vec::new());
    assert_eq!(refusal(ask(&mut driver)), QueryError::Invalid);
    world.state().objects.remove("a/raw/odd.blk");
    // What is still being written has another name.
    world
        .state()
        .objects
        .insert("a/raw/odd.blk.tmp".to_owned(), Vec::new());
    assert_eq!(Answer::of(&ask(&mut driver).unwrap()).total(), 1);
}

/// A reader needs the listing, even when it can read the pending flush from memory.
#[test]
fn a_reader_releases_its_cut_if_the_listing_fails_during_a_flush() {
    for at in 1..=3 {
        let world = World::default();
        let config = CompactConfig::new();
        let mut driver = world.open(small(LOGGED), NOON).unwrap();
        // One of them is history, which only a block can have.
        send(
            &mut driver,
            NOON,
            (1, 1),
            &[
                delta(NOON, "a/x", "requests", 1),
                delta(NOON - HOUR, "a/x", "requests", 2),
            ],
        );
        let ask = |driver: &mut StoreDriver| {
            driver.query(
                increase("a", "requests", SECOND, SECOND),
                TimeRange::live(START),
                config,
                NOON,
            )
        };
        world.arm(Some(Fault {
            at,
            loss: Loss::Answer,
            is_crash: true,
        }));
        assert!(ask(&mut driver).is_err());
        assert!(world.is_down());
        assert_eq!(driver.engine().reader_count(), 0);
        world.arm(None);
        assert_eq!(Answer::of(&ask(&mut driver).unwrap()).total(), 3);
    }
}

/// A store that a host drives without a disk, and without compressing pages. It is what `metrics_store.mjs` has as well.
struct Host {
    engine: Engine,
    objects: BTreeMap<String, Vec<u8>>,
}

/// One thing that a reader is given, in the order that it wants them.
#[derive(Clone)]
enum Given {
    Name(String),
    Listed,
    Block(Vec<u8>),
    Plan,
    Page(Vec<u8>),
}

impl Host {
    fn new() -> Self {
        let engine = Engine::new(small(LOGGED), 1, 2, NOON).unwrap();
        Self {
            engine,
            objects: BTreeMap::new(),
        }
    }

    fn take(&mut self, now_ms: u64, source: &[u8], frame: &[u8]) {
        let mut envelope = Envelope::new(source).unwrap();
        envelope.push_frame(frame).unwrap();
        self.engine.admit(now_ms, &envelope).unwrap();
        self.engine.apply(now_ms, &envelope).unwrap();
    }

    fn flush(&mut self, now_ms: u64) {
        assert!(self.engine.seal(now_ms).unwrap());
        while let Some(page) = self.engine.page().map(<[u8]>::to_vec) {
            self.engine.supply(page).unwrap();
        }
        self.engine.close().unwrap();
        for at in 0..self.engine.flush_block_count() {
            let name = self.engine.flush_key(at).unwrap().to_owned();
            let block = self.engine.flush_bytes(at).unwrap().to_vec();
            self.objects.insert(name, block);
        }
        self.engine.commit().unwrap();
    }

    fn give(&mut self, id: StreamId, given: &Given) -> Result<(), QueryError> {
        match given {
            Given::Name(name) => self.engine.offer(id, name),
            Given::Listed => self.engine.offered(id),
            Given::Block(block) => self.engine.add_block(id, block),
            Given::Plan => self.engine.plan_reads(id).map(|_| ()),
            Given::Page(page) => self.engine.supply_page(id, page),
        }
    }

    /// Gives a reader all that it wants, and says what that was.
    fn read(&mut self, id: StreamId) -> Vec<Given> {
        let mut all = Vec::new();
        for at in 0..2 {
            let prefix = self.engine.list_prefix(id, at).unwrap().to_owned();
            let names = self.objects.keys().filter(|name| name.starts_with(&prefix));
            all.extend(names.cloned().map(Given::Name));
        }
        all.push(Given::Listed);
        for given in &all {
            self.give(id, given).unwrap();
        }
        loop {
            let given = match self.engine.wants_block(id) {
                Some(name) => Given::Block(self.objects[name].clone()),
                None => Given::Plan,
            };
            all.push(given.clone());
            self.give(id, &given).unwrap();
            if matches!(given, Given::Plan) && self.engine.wants_block(id).is_none() {
                break;
            }
        }
        while let (Some(name), Some(page)) = (
            self.engine.wants_page_of(id).map(str::to_owned),
            self.engine.wants_page(id),
        ) {
            let block = &self.objects[&name];
            let index = Index::open(block, block.len() as u64).unwrap();
            let given = Given::Page(index.stored(page.at, block).unwrap().to_vec());
            self.give(id, &given).unwrap();
            all.push(given);
        }
        all
    }
}

fn host_plan(ask: usize) -> AuthorizedPlan {
    let kind = [
        metric(
            "requests",
            RateOp::Increase { window_ms: SECOND },
            AggregateOp::Sum,
        ),
        events(None, false),
        events(Some("start"), true),
        metric("load", RateOp::Raw, AggregateOp::Max),
        metric(
            "shape",
            RateOp::Increase { window_ms: SECOND },
            AggregateOp::Count,
        ),
    ];
    plan_of(
        selector(ScopeKind::Recursive, "a"),
        kind.into_iter().nth(ask).unwrap(),
        Vec::new(),
        SECOND,
    )
}
const HOST_PLANS: usize = 5;

/// A frame of a run, with something of every kind.
fn mixed(batch_id: u64, ts_ms: u64) -> Vec<u8> {
    Frame::new(1, batch_id)
        .delta(ts_ms, "a/x", "requests", batch_id)
        .gauge(ts_ms, "a/x", "load", 0 - batch_id as i64)
        .shape(ts_ms, "a/y", "shape", batch_id)
        .event(batch_id, ts_ms, "a/y", "start")
        .event(batch_id + 100, ts_ms, "b", "start")
        .encode()
}

/// Without memory for any one allocation of a step, a reader ends and holds nothing. The next one has everything.
#[test]
fn a_reader_without_memory_ends_and_holds_nothing() {
    use alloc::{Refusal, refuse};
    let config = CompactConfig::new();
    for ask in 0..HOST_PLANS {
        let mut host = Host::new();
        host.take(NOON, &system(1), &mixed(1, NOON));
        host.flush(NOON);
        host.take(NOON + 1, &system(1), &mixed(2, NOON + 1));
        let range = TimeRange::live(NOON - 1);
        let mut now_ms = NOON + 1;
        let open = |host: &mut Host, is_live: bool, plan| match is_live {
            true => host.engine.follow(plan, range, config, now_ms),
            false => host.engine.open_query(plan, range, config, now_ms),
        };
        let id = open(&mut host, false, host_plan(ask)).unwrap();
        let steps = host.read(id);
        let expected = Answer::of(&host.engine.take_history(id).unwrap());
        assert_ne!(expected, Answer::default());
        let is_done = |host: &Host| {
            assert_eq!(
                (host.engine.reader_count(), host.engine.lease_count()),
                (0, 0)
            );
            assert!(!host.engine.is_halted());
        };
        is_done(&host);
        for (is_live, refusal) in [
            (true, Refusal::Once),
            (true, Refusal::Onward),
            (false, Refusal::Once),
        ] {
            // The first step opens it and the last one takes the answer.
            for step in 0..steps.len() + 2 {
                let mut done = false;
                for after in 0..100_000 {
                    let plan = host_plan(ask);
                    if step == 0 {
                        let (result, refused) =
                            refuse(after, refusal, || open(&mut host, is_live, plan));
                        if refused == 0 {
                            assert!(host.engine.cancel(result.unwrap()));
                            done = true;
                            break;
                        }
                        assert_eq!(
                            result.err(),
                            Some(QueryError::Allocation),
                            "opening after {after}"
                        );
                        is_done(&host);
                        continue;
                    }
                    let id = open(&mut host, is_live, plan).unwrap();
                    for given in &steps[..step - 1] {
                        host.give(id, given).unwrap();
                    }
                    let (result, refused) = refuse(after, refusal, || match steps.get(step - 1) {
                        Some(given) => host.give(id, given).map(|()| None),
                        None => host.engine.take_history(id).map(Some),
                    });
                    if refused == 0 {
                        if let Some(frame) = result.unwrap() {
                            assert_eq!(Answer::of(&frame), expected);
                        }
                        host.engine.cancel(id);
                        is_done(&host);
                        done = true;
                        break;
                    }
                    assert_eq!(
                        result.err(),
                        Some(QueryError::Allocation),
                        "step {step} after {after}"
                    );
                    is_done(&host);
                }
                assert!(done, "step {step} has no end");
            }
        }
        // A frame of the live tail that couldn't be made comes with the next try, and has all that it would have had.
        let id = open(&mut host, true, host_plan(ask)).unwrap();
        host.read(id);
        host.engine.take_history(id).unwrap();
        for (batch, refusal) in [(3, Refusal::Once), (4, Refusal::Onward)] {
            for after in 0..100_000 {
                let batch_id = batch * 100_000 + after;
                now_ms += 1001;
                host.take(now_ms, &system(1), &mixed(batch_id, now_ms));
                let (result, refused) =
                    refuse(after, refusal, || host.engine.poll(id, now_ms + 1000));
                now_ms += 1000;
                let frame = match result {
                    Ok(frame) => frame,
                    Err(error) => {
                        assert!(error == QueryError::Allocation && refused > 0);
                        host.engine.poll(id, now_ms).unwrap()
                    }
                };
                let answer = Answer::of(&frame.unwrap());
                let count = answer
                    .counts
                    .values()
                    .flat_map(BTreeMap::values)
                    .sum::<u64>();
                match ask {
                    0 | 4 => assert_eq!(count, batch_id),
                    1 => assert_eq!(answer.events.len(), 1),
                    2 => assert_eq!(count, 1),
                    _ => assert_eq!(
                        answer.levels.values().next().unwrap().values().next(),
                        Some(&-(batch_id as i64))
                    ),
                }
                // A tail that was built again can't tell whether the ring had let go of something, and says so once.
                let marks = answer
                    .quality
                    .iter()
                    .map(|(scope, bits)| (scope.as_str(), *bits));
                let marks: Vec<_> = marks.collect();
                assert!(
                    marks.is_empty() || refused > 0 && marks == [("a", 8)],
                    "{marks:?}"
                );
                if refused == 0 {
                    break;
                }
            }
        }
        assert!(host.engine.cancel(id));
        is_done(&host);
    }
}

/// A frame as text, which `metrics_store.mjs` writes in the same way.
fn written(frame: &RangeFrame) -> String {
    let meta = frame.meta();
    let mut out = vec![format!(
        "{} {} {} {} {}",
        meta.sequence, meta.resolution as u8, meta.handoff_ms, meta.after, meta.until
    )];
    for series in 0..frame.series_count() {
        let mut line = format!(
            "{} {} {} {}",
            frame.series_scope(series).unwrap(),
            frame.series_class(series).unwrap() as u8,
            frame.series_metric(series).unwrap(),
            frame.series_kind(series).unwrap() as u8,
        );
        for label in 0..frame.series_label_count(series).unwrap() {
            line += &format!(
                " {}={}{}",
                frame.series_label_key(series, label).unwrap(),
                frame.series_label_value(series, label).unwrap(),
                if frame.series_label_folded(series, label).unwrap() {
                    "*"
                } else {
                    ""
                },
            );
        }
        for at in 0..frame.point_count(series).unwrap() {
            let point = frame.point(series, at).unwrap();
            let histogram = frame
                .point_histogram(series, at)
                .unwrap()
                .map(|histogram| histogram.count());
            let value = frame
                .point_integer(series, at)
                .map(i128::from)
                .or(frame.point_signed(series, at).map(i128::from))
                .or(histogram.map(i128::from));
            line += &format!(" {}:{}:{}", point.ts_ms, point.reset_count, value.unwrap());
        }
        out.push(line);
    }
    for at in 0..frame.event_count() {
        out.push(format!(
            "{} {} {} {} {} {} {}={}",
            frame.event_scope(at).unwrap(),
            frame.event_kind(at).unwrap(),
            frame.event_ts_ms(at).unwrap(),
            frame.event_emitter_id(at).unwrap(),
            frame.event_run_id(at).unwrap(),
            frame.event_seq(at).unwrap(),
            frame.event_field_key(at, 0).unwrap(),
            frame.event_field_value(at, 0).unwrap(),
        ));
    }
    for at in 0..frame.quality_count() {
        out.push(format!(
            "{} {}",
            frame.quality_scope(at).unwrap(),
            frame.quality_at(at).unwrap().bits()
        ));
    }
    out.join("\n")
}

/// Records what a store answers over its blocks, its ring and the live tail, for wasm32 to answer as well.
#[test]
fn a_host_in_a_browser_reads_the_same() {
    let mut parity = fuzz::Parity::new();
    let config = CompactConfig::new();
    let mut rng = Rng::new(7);
    for case in 0..fuzz::iterations(12) {
        let mut host = Host::new();
        // Each step is what to do, when, and a frame if there is one.
        let mut script = Vec::new();
        let mut step = |what: u8, now_ms: u64, bytes: &[u8]| {
            script.push(what);
            script.extend(now_ms.to_le_bytes());
            script.extend((bytes.len() as u32).to_le_bytes());
            script.extend(bytes);
        };
        let source = system(1);
        step(0, NOON, &source);
        let mut now_ms = NOON;
        let mut answers = Vec::new();
        let mut ids = Vec::new();
        for batch in 1..=10u64 {
            now_ms += rng.below(400);
            let frame = if case == 0 && batch == 1 {
                // Force the following a/x and a/y losses to the root on both targets.
                let mut frame = Frame::new(1, batch);
                for n in 0..16 {
                    frame = frame.gauge(now_ms, &format!("tenant{n}"), "load", 1);
                }
                frame.encode()
            } else {
                mixed(batch, now_ms - rng.below(5) * 100 * SECOND)
            };
            host.take(now_ms, &source, &frame);
            step(1, now_ms, &frame);
            if batch % (2 + case % 3) == 0 {
                host.flush(now_ms);
                step(2, now_ms, &[]);
            }
            if batch == 5 {
                for ask in 0..HOST_PLANS {
                    let id = host
                        .engine
                        .follow(
                            host_plan(ask),
                            TimeRange::live(NOON - 200 * SECOND),
                            config,
                            now_ms,
                        )
                        .unwrap();
                    host.read(id);
                    let frame = host.engine.take_history(id).unwrap();
                    answers.push(written(&frame));
                    ids.push(id);
                }
                step(3, now_ms, &(NOON - 200 * SECOND).to_le_bytes());
            }
        }
        now_ms += 2 * SECOND;
        step(4, now_ms, &[]);
        for id in ids {
            let frame = host.engine.poll(id, now_ms).unwrap();
            answers.push(frame.as_ref().map_or("nothing".to_owned(), written));
        }
        parity.add("reads", &script, &answers.join("\n"));
    }
    parity.write();
}

/// One ring flushes a and b together, then advances a alone. A narrow scan sees
/// just the first flush until a's first three blocks become one longer block.
fn restarted_gauges(corrected: &str, flush: bool, history: bool) {
    let world = World::default();
    let now = NOW + 50;
    let mut driver = world.open(small(LOGGED), now).unwrap();
    for (batch, (first, last)) in [(5, 9), (21, 29), (31, 39), (41, 49)]
        .into_iter()
        .enumerate()
    {
        let mut frame = Frame::new(1, batch as u64 + 1)
            .gauge(NOW + first, "a", "load", 5)
            .gauge(NOW + last, "a", "load", 6);
        if batch == 0 {
            frame = frame
                .gauge(NOW + first, "b", "load", 5)
                .gauge(NOW + last, "b", "load", 6);
        }
        commit(&mut driver, now, &system(1), &frame.encode());
        driver.flush(now).unwrap();
    }
    let now = if history {
        now + HOUR
    } else {
        driver = world.open(small(LOGGED), now).unwrap();
        now
    };
    driver.advance_clock(now);
    let frame = Frame::new(1, 5).gauge(NOW + 5, corrected, "load", 9).gauge(
        NOW + 19,
        corrected,
        "load",
        10,
    );
    commit(&mut driver, now, &system(1), &frame.encode());
    if flush {
        driver.flush(now).unwrap();
    }
    let config = CompactConfig {
        fanout: 3,
        max_inputs: 3,
        ..CompactConfig::new()
    };
    let check = |driver: &mut StoreDriver| {
        for end in [20, 100] {
            for scope in [Some(selector(ScopeKind::Recursive, corrected)), None] {
                let all = scope.is_none();
                let scan = RawScan::new(
                    ReadGrant::new(Grant::root(), PrincipalRole::System).unwrap(),
                    scope,
                    Some("load".into()),
                    vec![],
                    1,
                    1,
                    RawOperator::Raw,
                )
                .unwrap();
                let answer = driver
                    .scan_raw_series(
                        scan,
                        TimeRange::closed(NOW + 5, NOW + end).unwrap(),
                        config,
                        now + 2 * MINUTE,
                    )
                    .unwrap();
                let at = (0..answer.series_count())
                    .find(|at| answer.series_scope(*at) == Some(corrected))
                    .unwrap();
                assert_eq!(answer.point(at, 0).unwrap().ts_ms, NOW + 5);
                assert_eq!(
                    answer.point_signed(at, 0),
                    Some(9),
                    "tenant {corrected}, root scan {all}"
                );
            }
        }
    };
    let raw = || {
        world
            .state()
            .objects
            .keys()
            .filter(|key| key.starts_with("a/raw/"))
            .count()
    };
    check(&mut driver);
    let before = 4 + usize::from(flush && corrected == "a");
    assert_eq!(raw(), before);
    driver.compact(Some("a"), config, now + 2 * MINUTE).unwrap();
    // The first merge spans three flushes. With five inputs a second
    // merge takes the first output and the other two, retaining the
    // intermediate file until its own inputs are gone.
    assert_eq!(raw(), 2);
    assert!(
        world
            .state()
            .objects
            .keys()
            .any(|key| key.starts_with(&format!("a/raw/{:019}-{:019}-", NOW + 5, NOW + 40)))
    );
    check(&mut driver);
    if flush {
        drop(driver);
        let mut reopened = world.open(small(LOGGED), now + 2 * MINUTE).unwrap();
        check(&mut reopened);
    }
}

#[test]
fn a_raw_merge_cannot_overtake_the_live_correction_after_a_restart() {
    restarted_gauges("a", false, false);
}

#[test]
fn a_raw_merge_cannot_reorder_another_tenant_in_a_root_scan() {
    restarted_gauges("b", true, false);
}

/// Replay an interrupted rewrite while both the sources and their replacements may be visible.
/// Keep the original answer through pruning, including when the successful unlink lost its reply.
#[test]
fn failed_publications_and_retirements_preserve_the_answer() {
    let config = CompactConfig {
        fanout: 2,
        max_inputs: 2,
        ..tiers()
    };
    let now = NOON + 4 * MINUTE;
    for mode in [LOGGED, DOUBLED] {
        let run = |fault: Option<Fault>| {
            let world = World::seeded(&mut Rng::new(1771));
            let mut driver = world.open(small(mode), NOON).unwrap();
            for at in 0..4 {
                let time = NOON + at * MINUTE;
                send(
                    &mut driver,
                    time,
                    (1, at),
                    &[delta(time, "a/x", "requests", at + 1)],
                );
                driver.flush(time).unwrap();
            }
            drop(driver);
            let mut driver = world.open(small(mode), now).unwrap();
            let before = world.state().writes.len();
            world.arm(fault);
            let result = driver.compact(Some("a"), config, now);
            assert_eq!(result.is_err(), fault.is_some());
            let writes = world.state().writes.len() - before;
            drop(driver);
            world.arm(None);
            let mut driver = world.open(small(mode), now).unwrap();
            for restart in [false, true] {
                if restart {
                    driver.compact(Some("a"), config, now).unwrap();
                    drop(driver);
                    driver = world.open(small(mode), now).unwrap();
                }
                let frame = driver
                    .query(
                        increase("a", "requests", SECOND, SECOND),
                        TimeRange::live(NOON),
                        config,
                        now,
                    )
                    .unwrap();
                assert_eq!(Answer::of(&frame).total(), 10, "{mode:?} {fault:?}");
            }
            writes as u64
        };
        let writes = run(None);
        assert!(writes > 4);
        for at in 1..=writes {
            for loss in LOSSES {
                for is_crash in [false, true] {
                    run(Some(Fault { at, loss, is_crash }));
                }
            }
        }
    }
}
#[test]
fn an_aborted_write_never_reaches_live_readers() {
    let mut host = Host::new();
    let mut ids = Vec::new();
    for ask in 0..HOST_PLANS {
        let id = host
            .engine
            .follow(
                host_plan(ask),
                TimeRange::live(NOON - SECOND),
                CompactConfig::new(),
                NOON,
            )
            .unwrap();
        host.read(id);
        host.engine.take_history(id).unwrap();
        ids.push(id);
    }
    let mut envelope = Envelope::new(&system(1)).unwrap();
    for batch in 1..=3 {
        envelope.push_frame(&mixed(batch, NOON + batch)).unwrap();
    }
    host.engine.prepare(NOON + 10, &envelope).unwrap();
    for id in &ids {
        assert!(host.engine.poll(*id, NOON + SECOND).is_err());
    }
    host.engine.abort_append();
    for id in &ids {
        assert!(host.engine.poll(*id, NOON + SECOND).unwrap().is_none());
    }
    host.engine.prepare(NOON + SECOND, &envelope).unwrap();
    host.engine.commit_append().unwrap();
    for id in ids {
        assert!(host.engine.poll(id, NOON + 2 * SECOND).unwrap().is_some());
    }
}

#[test]
fn one_envelope_can_outgrow_the_delta_queue_without_lagging_a_reader() {
    let mut host = Host::new();
    let id = host
        .engine
        .follow(
            host_plan(0),
            TimeRange::live(NOON - SECOND),
            CompactConfig::new(),
            NOON,
        )
        .unwrap();
    host.read(id);
    host.engine.take_history(id).unwrap();
    // Each series fits inside its own point limit. The envelope as a whole
    // produces more than the default queue of 4,096 deltas.
    let mut envelope = Envelope::new(&system(1)).unwrap();
    for batch in 1..=5 {
        let scope = format!("a/p{batch}");
        let mut frame = Frame::new(1, batch);
        for i in 1..=1024 {
            frame = frame.delta(NOON + i, &scope, "requests", 1);
        }
        envelope.push_frame(&frame.encode()).unwrap();
    }
    host.engine.prepare(NOON + 1024, &envelope).unwrap();
    host.engine.commit_append().unwrap();
    let frame = host.engine.poll(id, NOON + 2 * SECOND).unwrap().unwrap();
    assert_eq!(Answer::of(&frame).total(), 5 * 1024);
}

fn event_plan(tenant: &str) -> AuthorizedPlan {
    plan_of(
        selector(ScopeKind::Recursive, tenant),
        events(None, false),
        Vec::new(),
        MINUTE,
    )
}

fn send_event(driver: &mut StoreDriver, ts: u64, seq: u64) {
    send(driver, ts, (1, seq), &[event(ts, "a/x", 1, seq)]);
    driver.flush(ts).unwrap();
}

#[test]
fn backward_restart_raw_event() {
    let world = World::default();
    let config = CompactConfig::new();
    let old = NOON + 30 * SECOND;
    let high = NOON + 7 * DAY + 50 * SECOND;
    let corrected = high - 30 * SECOND;
    let range = TimeRange::closed(old, old + SECOND).unwrap();
    let mut driver = world.open(small(LOGGED), old).unwrap();
    send_event(&mut driver, old, 1);
    assert_eq!(
        driver
            .query(event_plan("a"), range, config, old + SECOND)
            .unwrap()
            .event_count(),
        1
    );
    send_event(&mut driver, high, 2);
    driver.compact(Some("a"), config, high).unwrap();
    assert_eq!(
        refusal(driver.query(event_plan("a"), range, config, high)),
        QueryError::ResolutionUnavailable
    );
    drop(driver);
    let mut driver = world.open(small(LOGGED), corrected).unwrap();
    assert_eq!(
        refusal(driver.query(event_plan("a"), range, config, corrected)),
        QueryError::ResolutionUnavailable
    );
    let current = TimeRange::closed(high, high + SECOND).unwrap();
    assert_eq!(
        driver
            .query(event_plan("a"), current, config, corrected)
            .unwrap()
            .event_count(),
        1
    );
    assert_eq!(
        driver
            .query(event_plan("b"), range, config, corrected)
            .unwrap()
            .quality_count(),
        0
    );
    let root = RawScan::new(
        ReadGrant::new(Grant::root(), PrincipalRole::System).unwrap(),
        None,
        None,
        vec![],
        SECOND,
        SECOND,
        RawOperator::Raw,
    )
    .unwrap();
    assert_eq!(
        refusal(driver.scan_raw_series(root, range, config, corrected)),
        QueryError::ResolutionUnavailable
    );
    // An unrestricted relay scan ignores `.self` expiry gaps even while `System` sees `ResolutionUnavailable`.
    drop(driver);
    let self_expired = world.state().expired.remove("a/").unwrap();
    assert_eq!(partition(Some(".self")).unwrap(), "%2Eself/");
    world
        .state()
        .expired
        .insert("%2Eself/".to_owned(), self_expired.clone());
    let mut driver = world.open(small(LOGGED), corrected).unwrap();
    let sys_scan = RawScan::new(
        ReadGrant::new(Grant::root(), PrincipalRole::System).unwrap(),
        None,
        None,
        vec![],
        SECOND,
        SECOND,
        RawOperator::Raw,
    )
    .unwrap();
    assert_eq!(
        refusal(driver.scan_raw_series(sys_scan, range, config, corrected)),
        QueryError::ResolutionUnavailable
    );
    let relay_scan = RawScan::new(
        ReadGrant::new(Grant::root(), PrincipalRole::Relay).unwrap(),
        None,
        None,
        vec![],
        SECOND,
        SECOND,
        RawOperator::Raw,
    )
    .unwrap();
    let relay_frame = driver
        .scan_raw_series(relay_scan, range, config, corrected)
        .unwrap();
    assert_eq!(relay_frame.quality_count(), 0);
    // The only warning left for a scoped read lives in the root directory, with no blocks.
    drop(driver);
    world.state().expired.remove("%2Eself/").unwrap();
    world
        .state()
        .expired
        .insert("%root/".to_owned(), self_expired);
    let mut driver = world.open(small(LOGGED), corrected).unwrap();
    let frame = driver
        .query(event_plan("b"), range, config, corrected)
        .unwrap();
    assert_eq!(frame.quality_count(), 1);
    assert_eq!(frame.quality_scope(0), Some("b"));
}

#[test]
fn backward_restart_at_each_tier_and_exact_cutoff() {
    let config = tiers();
    let world = World::default();
    world.state().check_fresh_expiry = true;
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    for (seq, start) in [(1, NOON), (2, NOON + 2 * HOUR)] {
        send_event(&mut driver, start + 30 * SECOND, seq);
        driver.compact(Some("a"), config, start + HOUR).unwrap();
    }
    for (tier, width, window) in [
        ("raw", SECOND, config.raw_ms),
        ("1m", MINUTE, config.minute_ms),
        ("1h", HOUR, config.hour_ms),
    ] {
        let old = blocks(&world)
            .into_iter()
            .find(|block| block.0 == tier && block.1 < NOON + HOUR)
            .unwrap();
        let high = old.2 + window;
        driver.compact(Some("a"), config, high).unwrap();
        assert!(!world.state().objects.contains_key(&old.3));
        let ask = || {
            plan_of(
                selector(ScopeKind::Recursive, "a"),
                events(None, width != SECOND),
                vec![],
                width,
            )
        };
        let cutoff = TimeRange::closed(old.2, old.2 + width).unwrap();
        assert_eq!(
            driver
                .query(ask(), cutoff, config, high)
                .unwrap()
                .quality_count(),
            0
        );
        drop(driver);
        let corrected = NOON + window;
        driver = world.open(small(LOGGED), corrected).unwrap();
        let range = TimeRange::closed(NOON, NOON + HOUR).unwrap();
        assert_eq!(
            refusal(driver.query(ask(), range, config, corrected)),
            QueryError::ResolutionUnavailable
        );
        if tier != "1h" {
            let frame = driver
                .query(
                    plan_of(
                        selector(ScopeKind::Recursive, "a"),
                        events(None, true),
                        vec![],
                        HOUR,
                    ),
                    range,
                    config,
                    corrected,
                )
                .unwrap();
            assert_eq!(frame.series_count(), 1);
        }
    }
}

#[test]
fn backward_restart_after_a_week_in_the_future() {
    let world = World::default();
    let config = tiers();
    let future = NOON + 365 * DAY;
    let mut driver = world.open(small(LOGGED), future).unwrap();
    for day in 0..=7 {
        let ts = future + day * DAY;
        send_event(&mut driver, ts, day + 1);
        driver.compact(Some("a"), config, ts + HOUR).unwrap();
    }
    assert!(
        world
            .state()
            .deleted
            .keys()
            .any(|key| key.starts_with("a/raw/"))
    );
    drop(driver);
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    send(&mut driver, NOON, (2, 1), &[event(NOON + 1, "a/x", 2, 10)]);
    let range = TimeRange::closed(NOON, NOON + SECOND).unwrap();
    assert_eq!(
        driver
            .query(event_plan("a"), range, config, NOON)
            .unwrap()
            .event_count(),
        1
    );
    let id = driver
        .subscribe(
            event_plan("a"),
            TimeRange::live(NOON - SECOND),
            config,
            NOON,
        )
        .unwrap();
    let history = driver.next_frame(id, NOON).unwrap().unwrap();
    assert!((0..history.event_count()).any(|at| history.event_ts_ms(at) == Some(NOON + 1)));
}

#[test]
fn backward_restart_at_every_expiry_write() {
    let config = tiers();
    for (at, loss) in [
        (1, Loss::Nothing),
        (1, Loss::Part),
        (1, Loss::Answer),
        (2, Loss::Nothing),
        (2, Loss::Answer),
    ] {
        let world = World::default();
        let mut driver = world.open(small(LOGGED), NOON).unwrap();
        for (seq, ts) in [(1, NOON), (2, NOON + HOUR)] {
            send_event(&mut driver, ts, seq);
            driver.compact(Some("a"), config, ts + HOUR).unwrap();
        }
        let before = world.state().objects.clone();
        world.state().writes.clear();
        world.arm(Some(Fault {
            at,
            loss,
            is_crash: true,
        }));
        assert!(
            driver
                .compact(Some("a"), config, NOON + 3 * HOUR + SECOND)
                .is_err()
        );
        assert_eq!(world.state().writes[0], "a/expired");
        if at == 1 || loss == Loss::Nothing {
            assert_eq!(world.state().objects, before);
        } else {
            assert_eq!(world.state().objects.len(), before.len() - 1);
        }
        drop(driver);
        world.arm(None);
        let mut driver = world.open(small(LOGGED), NOON + HOUR).unwrap();
        let range = TimeRange::closed(NOON, NOON + SECOND).unwrap();
        let result = driver.query(event_plan("a"), range, config, NOON + HOUR);
        if at == 1 && loss != Loss::Answer {
            assert_eq!(result.unwrap().event_count(), 1);
        } else {
            assert_eq!(refusal(result), QueryError::ResolutionUnavailable);
        }
        drop(driver);
        world.state().expired.get_mut("a/").unwrap().fill(0);
        assert!(matches!(
            world.open(small(LOGGED), NOON),
            Err(DriverError::Store(StoreError::Corrupt))
        ));
    }
}

#[test]
fn backward_restart_preserves_the_closest_gap_join_and_distant_islands() {
    let config = CompactConfig {
        fanout: 128,
        max_inputs: 128,
        ..tiers()
    };
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    let mut sent = Vec::new();
    // Only the first gap is shorter than a second. The 65th expired block
    // forces precisely that gap to be filled, leaving even the next gap open.
    for seq in 0..65 {
        let ts = NOON
            + if seq == 0 {
                0
            } else {
                (seq - 1) * SECOND + 100
            };
        send_event(&mut driver, ts, seq + 1);
        sent.push(ts);
    }
    let high = NOON + 4 * HOUR;
    send_event(&mut driver, high, 66);
    driver.compact(Some("a"), config, high).unwrap();
    drop(driver);
    let mut driver = world.open(small(LOGGED), NOON + HOUR).unwrap();
    for at in sent.into_iter().chain([NOON + 50]) {
        let range = TimeRange::closed(at, at + 1).unwrap();
        assert_eq!(
            refusal(driver.query(event_plan("a"), range, config, NOON + HOUR)),
            QueryError::ResolutionUnavailable
        );
    }
    let gap = TimeRange::closed(NOON + 101, NOON + SECOND).unwrap();
    assert_eq!(
        driver
            .query(event_plan("a"), gap, config, NOON + HOUR)
            .unwrap()
            .event_count(),
        0
    );
    driver.delete_tenant("a", 1 << 20).unwrap();
    assert!(!world.state().expired.contains_key("a/"));
    assert_eq!(
        driver
            .query(
                event_plan("a"),
                TimeRange::closed(NOON, NOON + SECOND).unwrap(),
                config,
                NOON + HOUR
            )
            .unwrap()
            .event_count(),
        0
    );
}

#[test]
fn minutes_keep_the_hour_available_while_the_hour_writer_is_blocked() {
    let config = CompactConfig {
        raw_ms: 20 * MINUTE,
        minute_ms: 2 * HOUR,
        ..tiers()
    };
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    send_event(&mut driver, NOON, 1);
    send_event(&mut driver, NOON + 30 * MINUTE, 2);
    driver
        .compact(Some("a"), config, NOON + 31 * MINUTE)
        .unwrap();
    assert!(!blocks(&world).iter().any(|b| b.0 == "raw" && b.1 == NOON));
    world.arm(Some(Fault {
        at: 1,
        loss: Loss::Nothing,
        is_crash: false,
    }));
    assert!(driver.compact(Some("a"), config, NOON + HOUR).is_err());
    assert!(!blocks(&world).iter().any(|b| b.0 == "1h"));
    let range = TimeRange::closed(NOON, NOON + HOUR).unwrap();
    let ask = || {
        plan_of(
            selector(ScopeKind::Recursive, "a"),
            events(None, true),
            vec![],
            HOUR,
        )
    };
    let frame = driver.query(ask(), range, config, NOON + HOUR).unwrap();
    assert_eq!(Answer::of(&frame).total(), 2);
    send_event(&mut driver, NOON + 2 * HOUR, 3);
    let high = NOON + 4 * HOUR;
    for _ in 0..2 {
        driver.compact(Some("a"), config, high).unwrap();
    }
    assert!(
        !blocks(&world)
            .iter()
            .any(|b| b.0 == "1m" && b.1 < NOON + HOUR)
    );
    drop(driver);
    let mut driver = world.open(small(LOGGED), high).unwrap();
    let frame = driver.query(ask(), range, config, high).unwrap();
    assert_eq!(
        (frame.meta().resolution, Answer::of(&frame).total()),
        (Resolution::OneHour, 2)
    );
}

#[test]
fn first_expiry_repairs_either_damaged_slot() {
    let config = tiers();
    for offset in [0, 4096] {
        let world = World::default();
        let mut driver = world.open(small(LOGGED), NOON).unwrap();
        send_event(&mut driver, NOON, 1);
        send_event(&mut driver, NOON + HOUR, 2);
        drop(driver);
        world.state().expired.get_mut("a/").unwrap()[offset] ^= 1;
        let high = NOON + 4 * HOUR;
        let mut driver = world.open(small(LOGGED), high).unwrap();
        driver.compact(Some("a"), config, high).unwrap();
        drop(driver);
        assert!(!blocks(&world).iter().any(|b| b.0 == "raw" && b.1 == NOON));
        let mut driver = world.open(small(LOGGED), NOON + HOUR).unwrap();
        let range = TimeRange::closed(NOON, NOON + SECOND).unwrap();
        assert_eq!(
            refusal(driver.query(event_plan("a"), range, config, NOON + HOUR)),
            QueryError::ResolutionUnavailable
        );
        // Destroy the newly written slot. The original empty one must still be valid.
        world.state().expired.get_mut("a/").unwrap()[offset] ^= 1;
        drop(driver);
        world.open(small(LOGGED), NOON).unwrap();
    }
}

#[test]
fn a_rollup_across_a_clock_jump_must_not_expire_the_gap() {
    let world = World::default();
    let config = tiers();
    let future = NOON + 365 * DAY;
    let mut driver = world.open(small(LOGGED), NOON - DAY).unwrap();
    send_event(&mut driver, NOON - DAY, 1);
    drop(driver);
    let mut driver = world.open(small(LOGGED), future).unwrap();
    send_event(&mut driver, future, 2);
    driver.compact(Some("a"), config, future + HOUR).unwrap();
    send_event(&mut driver, future + DAY, 3);
    for _ in 0..2 {
        driver
            .compact(Some("a"), config, future + DAY + HOUR)
            .unwrap();
    }
    assert!(world.state().deleted.keys().any(|k| k.starts_with("a/1m/")));
    drop(driver);
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    send(&mut driver, NOON, (2, 1), &[event(NOON, "a/x", 2, 4)]);
    let ask = plan_of(
        selector(ScopeKind::Recursive, "a"),
        events(None, true),
        vec![],
        MINUTE,
    );
    let range = TimeRange::closed(NOON, NOON + MINUTE).unwrap();
    let frame = driver.query(ask, range, config, NOON + 4 * HOUR).unwrap();
    assert_eq!(Answer::of(&frame).total(), 1);
}

#[test]
fn a_new_loss_does_not_hide_an_older_gap_in_the_same_rollup() {
    let world = World::default();
    let config = tiers();
    let first = NOON + 10 * SECOND;
    let second = NOON + 40 * SECOND;
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    send_event(&mut driver, first, 1);
    send_event(&mut driver, second, 2);
    driver.compact(Some("a"), config, NOON + MINUTE).unwrap();
    send_event(&mut driver, NOON + HOUR, 3);
    driver
        .compact(Some("a"), config, first + config.raw_ms + SECOND)
        .unwrap();
    drop(driver);
    assert!(blocks(&world).iter().any(|b| b.0 == "raw" && b.1 == second));
    // An older server expired the first flush without writing a record.
    world.state().expired.clear();
    let range = TimeRange::closed(first, first + SECOND).unwrap();
    for upgrade in [true, false] {
        let mut driver = world.open(small(LOGGED), NOON + HOUR).unwrap();
        assert_eq!(
            refusal(driver.query(event_plan("a"), range, config, NOON + HOUR)),
            QueryError::ResolutionUnavailable,
        );
        if upgrade {
            driver
                .compact(Some("a"), config, second + config.raw_ms + SECOND)
                .unwrap();
            assert!(!blocks(&world).iter().any(|b| b.0 == "raw" && b.1 == second));
        }
    }
}

// Each group is rolled up separately into a minute-tier block. At the hour
// boundary they all go into the same hour block. Keep the raw flushes separate.
fn before_upgrade(groups: &[&[u64]]) -> World {
    let world = World::default();
    let config = tiers();
    let mut driver = world.open(small(LOGGED), NOON).unwrap();
    let mut seq = 0;
    for group in groups {
        for ts in *group {
            seq += 1;
            send_event(&mut driver, *ts, seq);
        }
        driver
            .compact(Some("a"), config, group.last().unwrap() + MINUTE)
            .unwrap();
    }
    driver.compact(Some("a"), config, NOON + HOUR).unwrap();
    let listing = blocks(&world);
    assert_eq!(listing.iter().filter(|b| b.0 == "1m").count(), groups.len());
    assert_eq!(listing.iter().filter(|b| b.0 == "1h").count(), 1);
    assert_eq!(
        listing.iter().filter(|b| b.0 == "raw").count(),
        seq as usize
    );
    world
}

fn raw_after_restart(world: &World, now: u64, refused: &[u64], present: &[u64]) {
    let mut driver = world.open(small(LOGGED), now).unwrap();
    let mut read = |at| {
        driver.query(
            event_plan("a"),
            TimeRange::closed(at, at + 1).unwrap(),
            tiers(),
            now,
        )
    };
    for &at in refused {
        assert_eq!(refusal(read(at)), QueryError::ResolutionUnavailable, "{at}");
    }
    for &at in present {
        assert_eq!(read(at).unwrap().event_ts_ms(0), Some(at));
    }
}

#[test]
fn upgraded_minutes_locate_raw_gaps_more_precisely_than_the_hour() {
    let first = NOON + 10 * SECOND;
    let second = NOON + 10 * MINUTE + 10 * SECOND;
    let third = second + 30 * SECOND;
    let world = before_upgrade(&[&[first], &[second, third]]);
    let config = tiers();
    let restart = NOON + config.raw_ms + 5 * MINUTE;
    let mut old = world.open(small(LOGGED), restart).unwrap();
    old.compact(Some("a"), config, restart).unwrap();
    drop(old);
    world.state().expired.clear();
    let high = second + config.raw_ms + SECOND;
    let mut upgraded = world.open(small(LOGGED), high).unwrap();
    upgraded.compact(Some("a"), config, high).unwrap();
    drop(upgraded);
    raw_after_restart(&world, restart, &[first, second], &[third]);
    raw_after_restart(&world, NOON + config.raw_ms, &[first, second], &[third]);
}

#[test]
fn upgraded_wide_minutes_preserve_an_earlier_gap_before_the_new_cutoff() {
    let first = NOON + 10 * SECOND;
    let lost = NOON + 7 * MINUTE + 10 * SECOND;
    let second = NOON + 10 * MINUTE + 10 * SECOND;
    let third = NOON + 29 * MINUTE + 10 * SECOND;
    let world = before_upgrade(&[&[first, lost, second, third]]);
    assert!(
        blocks(&world)
            .iter()
            .any(|b| b.0 == "1m" && b.1 == NOON && b.2 == NOON + 30 * MINUTE)
    );
    let config = tiers();
    let old_now = lost + config.raw_ms + SECOND;
    world
        .open(small(LOGGED), old_now)
        .unwrap()
        .compact(Some("a"), config, old_now)
        .unwrap();
    world.state().expired.clear();
    let high = second + config.raw_ms + SECOND;
    world
        .open(small(LOGGED), high)
        .unwrap()
        .compact(Some("a"), config, high)
        .unwrap();
    raw_after_restart(
        &world,
        NOON + config.raw_ms + 5 * MINUTE,
        &[lost, second],
        &[third],
    );
}

#[test]
fn upgraded_separate_minutes_do_not_refuse_a_leased_raw_block() {
    let first = NOON + 10 * SECOND;
    let held = NOON + 8 * MINUTE;
    let second = NOON + 10 * MINUTE + 10 * SECOND;
    let world = before_upgrade(&[&[first], &[held]]);
    let config = tiers();
    let restart = NOON + config.raw_ms + 5 * MINUTE;
    world
        .open(small(LOGGED), restart)
        .unwrap()
        .compact(Some("a"), config, restart)
        .unwrap();
    world.state().expired.clear();
    let mut driver = world.open(small(LOGGED), restart).unwrap();
    let _lease = driver
        .subscribe(event_plan("a"), TimeRange::live(held), config, restart)
        .unwrap();
    assert!(driver.engine().lease_count() > 0);
    send(&mut driver, restart, (2, 1), &[event(second, "a/x", 2, 3)]);
    driver.flush(restart).unwrap();
    send(&mut driver, restart, (2, 2), &[event(restart, "a/x", 2, 4)]);
    driver.flush(restart).unwrap();
    driver
        .compact(Some("a"), config, second + config.raw_ms + SECOND)
        .unwrap();
    drop(driver);
    raw_after_restart(&world, restart, &[second], &[held]);
}

#[test]
fn upgraded_hour_without_minutes_stops_at_the_raw_cutoff() {
    let first = NOON + 10 * SECOND;
    let second = NOON + 10 * MINUTE + 10 * SECOND;
    let cutoff = second + SECOND;
    let world = before_upgrade(&[&[first], &[second, cutoff]]);
    // Model an old store whose minute window has already passed, reopened
    // with a corrected clock. Only the hour can witness the first loss.
    for (tier, start, _, key) in blocks(&world) {
        if (tier == "1m" && start == NOON) || (tier == "raw" && start == first) {
            world.state().objects.remove(&key).unwrap();
        }
    }
    world.state().expired.clear();
    let config = tiers();
    let high = cutoff + config.raw_ms;
    world
        .open(small(LOGGED), high)
        .unwrap()
        .compact(Some("a"), config, high)
        .unwrap();
    raw_after_restart(
        &world,
        NOON + config.raw_ms,
        &[first, second, cutoff - 1],
        &[cutoff],
    );
    raw_after_restart(&world, high, &[], &[cutoff]);
}

#[test]
fn upgraded_later_loss_can_intersect_a_previously_untouched_rollup() {
    let earlier = NOON + MINUTE + 10 * SECOND;
    let lost = NOON + 10 * MINUTE + 10 * SECOND;
    let second = lost + 30 * SECOND;
    let latest = NOON + 20 * MINUTE;
    let world = before_upgrade(&[&[earlier], &[lost, second], &[latest]]);
    // The earlier block was held across the old deletion. The clock then
    // moves back so the old gap is still inside the window at the first loss.
    let key = blocks(&world)
        .into_iter()
        .find(|b| b.0 == "raw" && b.1 == lost)
        .unwrap()
        .3;
    world.state().objects.remove(&key).unwrap();
    world.state().expired.clear();
    let config = tiers();
    let restart = NOON + config.raw_ms + 5 * MINUTE;
    for high in [restart, second + config.raw_ms + SECOND] {
        world
            .open(small(LOGGED), high)
            .unwrap()
            .compact(Some("a"), config, high)
            .unwrap();
        raw_after_restart(&world, restart, &[lost], &[latest]);
    }
}

#[test]
fn upgraded_minutes_stop_at_the_cutoff_inside_an_incomplete_hour() {
    let first = NOON + 10 * SECOND;
    let second = NOON + 10 * MINUTE;
    let cutoff = second + MINUTE;
    let world = before_upgrade(&[&[first], &[second], &[cutoff]]);
    let config = tiers();
    let mut driver = world.open(small(LOGGED), NOON + 2 * HOUR).unwrap();
    send(
        &mut driver,
        NOON + 2 * HOUR,
        (2, 1),
        &[event(NOON + 2 * HOUR, "a/x", 2, 4)],
    );
    driver.flush(NOON + 2 * HOUR).unwrap();
    let old_now = NOON + config.minute_ms + 5 * MINUTE;
    for _ in 0..2 {
        driver.compact(Some("a"), config, old_now).unwrap();
    }
    drop(driver);
    world.state().expired.clear();
    let high = cutoff + config.minute_ms;
    let mut driver = world.open(small(LOGGED), high).unwrap();
    driver.compact(Some("a"), config, high).unwrap();
    let read = |driver: &mut StoreDriver, at, now| {
        driver.query(
            plan_of(
                selector(ScopeKind::Recursive, "a"),
                events(None, true),
                vec![],
                MINUTE,
            ),
            TimeRange::closed(at, at + MINUTE).unwrap(),
            config,
            now,
        )
    };
    assert_eq!(
        Answer::of(&read(&mut driver, cutoff, high).unwrap()).total(),
        1
    );
    drop(driver);
    let restart = NOON + config.minute_ms;
    let mut driver = world.open(small(LOGGED), restart).unwrap();
    for at in [NOON, second] {
        assert_eq!(
            refusal(read(&mut driver, at, restart)),
            QueryError::ResolutionUnavailable
        );
    }
    assert_eq!(
        Answer::of(&read(&mut driver, cutoff, restart).unwrap()).total(),
        1
    );
}

#[test]
fn correction_flushed_after_restart() {
    restarted_gauges("a", true, false);
}
#[test]
fn correction_from_history() {
    restarted_gauges("a", true, true);
}

struct Writes {
    world: World,
    driver: StoreDriver,
    mode: DurabilityMode,
    now: u64,
    batch: u64,
    levels: BTreeMap<u64, i64>,
}
impl Writes {
    fn new(mode: DurabilityMode, seed: u64) -> Self {
        let world = World::seeded(&mut Rng::new(seed));
        let now = NOON + 100;
        let driver = world.open(small(mode), now).unwrap();
        Self {
            world,
            driver,
            mode,
            now,
            batch: 0,
            levels: BTreeMap::new(),
        }
    }
    fn write(&mut self, offset: u64, level: i64) {
        self.batch += 1;
        let ts = NOON + offset;
        send(
            &mut self.driver,
            self.now,
            (1, self.batch),
            &[Sent::Level(id("a", "load", &[]), ts, level)],
        );
        self.levels.insert(ts, level);
    }
    fn flush(&mut self) {
        self.driver.flush(self.now).unwrap();
    }
    fn reopen(&mut self) {
        self.driver = self.world.open(small(self.mode), self.now).unwrap();
    }
    fn clock(&mut self, offset: u64) {
        self.now = NOON + offset;
        self.driver.advance_clock(self.now);
    }
    fn compact(&mut self) {
        self.driver
            .compact(
                Some("a"),
                CompactConfig {
                    fanout: 2,
                    max_inputs: 2,
                    ..tiers()
                },
                self.now,
            )
            .unwrap();
    }
    // Retention keeps the newest end of each tier as a horizon.
    fn horizon(&mut self) {
        self.batch += 1;
        send(
            &mut self.driver,
            self.now,
            (1, self.batch),
            &[delta(self.now, "a", "horizon", 1)],
        );
        self.flush();
    }
    fn check(&mut self) {
        let mut ranges = vec![
            (1, NOON, NOON + 2 * HOUR),
            (MINUTE, NOON, NOON + 2 * HOUR),
            (HOUR, NOON, NOON + 2 * HOUR),
        ];
        ranges.extend(self.levels.keys().map(|&ts| (1, ts, ts + 1)));
        for (width, start, end) in ranges {
            if self.now
                > start
                    + match width {
                        1 => tiers().raw_ms,
                        MINUTE => tiers().minute_ms,
                        _ => tiers().hour_ms,
                    }
            {
                continue;
            }
            let q = Question {
                scope: ScopeKind::Recursive,
                prefix: "a",
                ask: What::Level,
                every_ms: width,
                start_ms: start,
                end_ms: Some(end),
                code: None,
            };
            let frame = if width == 1 {
                self.driver.scan_raw_series(
                    scan(RawOperator::Raw, "load", 1),
                    q.range(),
                    tiers(),
                    self.now,
                )
            } else {
                self.driver.query(q.plan(), q.range(), tiers(), self.now)
            }
            .unwrap();
            let expected: BTreeMap<_, _> = self
                .levels
                .range(start..end)
                .map(|(&ts, &level)| (ts / width, level))
                .collect();
            let actual = Answer::of(&frame).by(width);
            assert_eq!(
                actual.levels.get(&id("a", "load", &[])),
                Some(&expected),
                "batch {}, now {}, {q:?}, tier {:?}",
                self.batch,
                self.now,
                frame.meta().resolution
            );
        }
    }
}
fn corrected_minute(expired: bool) {
    for restart in [false, true] {
        let mut w = Writes::new(LOGGED, 150);
        w.write(5, 6);
        w.flush();
        w.clock(if expired { 4 * HOUR } else { 2 * MINUTE });
        if expired {
            w.horizon();
        }
        w.compact();
        if expired {
            assert_eq!(
                w.world
                    .stored()
                    .of("load")
                    .filter(|c| c.resolution == metrics_block::Resolution::Raw)
                    .count(),
                0
            );
        }
        w.check();
        if restart {
            w.reopen();
        }
        w.write(5, 3);
        w.flush();
        w.check();
        w.compact();
        w.check();
        w.clock(5 * HOUR);
        w.horizon();
        w.compact();
        w.compact();
        assert_eq!(
            w.world
                .stored()
                .of("load")
                .filter(|c| c.resolution == metrics_block::Resolution::Raw)
                .count(),
            0
        );
        w.check();
        w.reopen();
        w.check();
    }
}
#[test]
fn correction_rolled_up() {
    corrected_minute(false);
}
#[test]
fn correction_after_expiry() {
    corrected_minute(true);
}

#[test]
fn correction_model() {
    for mode in [LOGGED, DOUBLED] {
        interleaved_hours(mode);
        for seed in 1..=4 {
            let mut rng = Rng::new(seed);
            let mut w = Writes::new(mode, seed);
            w.clock(15 * MINUTE + 4);
            w.write(5, 8);
            w.check();
            w.write(5, 6);
            w.check();
            w.clock(15 * MINUTE + 6);
            w.check();
            assert_eq!(w.driver.engine().flushed(), 0);
            w.write(5, 3);
            assert_eq!(w.driver.engine().flushed(), 0);
            w.check();
            // The ring can refuse an earlier live timestamp. Keep all of
            // the randomized instants behind its window from here on.
            w.clock(18 * MINUTE);
            w.check();
            for step in 0..16 {
                let ts = *rng.pick(&[5, 5, 45, MINUTE + 5, 2 * MINUTE + 5]);
                w.write(ts, rng.below(100) as i64);
                w.check();
                if rng.one_in(2) {
                    w.flush();
                    w.check();
                }
                if rng.one_in(3) {
                    w.reopen();
                    w.check();
                }
                if rng.one_in(2) {
                    w.compact();
                    w.check();
                }
                if step == 4 || step == 10 {
                    w.clock(w.now - NOON + HOUR);
                    w.check();
                }
            }
            for t in [4, 13] {
                w.clock(t * HOUR);
                w.horizon();
                w.compact();
                w.check();
                w.reopen();
                w.check();
            }
        }
    }
}

/// Written with 9f86f54c, converting its checkpoint to the v1 layout.
/// Main at 14bd9621 rolled the correction up separately, without the
/// original raw block in that listing, so both legacy minutes survive.
/// Two unmerged minutes end in 6 and 3, a second minute has a raw
/// correction from 7 to 2 and the pending log supplies the third.
fn old_world() -> World {
    let world = World::default();
    for line in include_str!("../fixtures/write-order.hex").lines() {
        let (key, hex) = line.split_once(' ').unwrap();
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        if key.ends_with(".blk") {
            world.state().objects.insert(key.into(), bytes);
        } else {
            world.state().files.insert(key.into(), bytes);
        }
    }
    world
}

#[test]
fn old_blocks_and_log() {
    let world = old_world();
    let mut competing = vec![];
    for (key, bytes) in &world.state().objects {
        if !key.starts_with("a/1m/") {
            continue;
        }
        let index = metrics_block::Index::open(bytes, bytes.len() as u64).unwrap();
        for page in index.event_page_count()..index.page_count() {
            let raw = metrics_block::decompress(
                index.stored(page, bytes).unwrap(),
                index.page(page).unwrap().raw_len,
            )
            .unwrap();
            for chunk in index.chunks(page, &raw).unwrap() {
                for at in 0..chunk.timestamps().len() {
                    let bucket = chunk.int_rollup(at).unwrap();
                    if bucket.last_ts_ms == NOON + 5 {
                        competing.push((bucket.last, bucket.written));
                    }
                }
            }
        }
    }
    competing.sort();
    assert_eq!(competing, [(3, 0), (6, 0)]);
    let now = NOON + 2 * HOUR;
    let mut driver = world.open(small(LOGGED), now).unwrap();
    // These are the answers from 9f86f54c on this directory. The old
    // ordering already disagreed across the tiers.
    for (width, values) in [
        (SECOND, vec![6, 2, 8]),
        (MINUTE, vec![6, 7, 8]),
        (HOUR, vec![8]),
    ] {
        let q = Question {
            scope: ScopeKind::Recursive,
            prefix: "a",
            ask: What::Level,
            every_ms: width,
            start_ms: NOON,
            end_ms: Some(NOON + HOUR),
            code: None,
        };
        let frame = driver.query(q.plan(), q.range(), tiers(), now).unwrap();
        let actual = Answer::of(&frame).by(width);
        assert_eq!(
            actual.levels[&id("a", "load", &[])]
                .values()
                .copied()
                .collect::<Vec<_>>(),
            values
        );
    }
    let mut w = Writes {
        world,
        driver,
        mode: LOGGED,
        now,
        batch: 5,
        levels: BTreeMap::new(),
    };
    for offset in [5, MINUTE + 5, 2 * MINUTE + 5] {
        w.write(offset, 1);
    }
    w.flush();
    w.check();
    w.compact();
    w.check();
    w.reopen();
    w.check();
}

#[test]
fn surviving_blocks_can_expire_before_the_first_write() {
    for old in [false, true] {
        let mut w = Writes::new(LOGGED, 150);
        w.write(5, 6);
        w.flush();
        w.clock(2 * HOUR);
        w.horizon();
        if old {
            w.world
                .state()
                .objects
                .retain(|key, _| key.contains(&format!("{:019}", w.now)));
            w.world
                .state()
                .objects
                .extend(old_world().state().objects.clone());
        }
        w.world.state().files.clear();
        w.clock(5 * HOUR);
        w.reopen();
        assert!(w.world.state().objects.keys().any(|k| k.contains("/raw/")));
        w.compact();
        let state = w.world.state();
        assert_eq!(
            state.objects.keys().filter(|k| k.contains("/raw/")).count(),
            1
        );
        assert!(state.objects.keys().any(|k| k.contains("/1m/")));
        assert!(state.files.is_empty());
    }
}

#[test]
fn corrections_after_losing_or_restoring_a_directory() {
    for restore in [false, true] {
        let mut w = Writes::new(LOGGED, 150);
        w.write(5, 5);
        w.flush();
        let backup = w.world.state().files.clone();
        w.write(5, 8);
        w.flush();
        w.clock(2 * MINUTE);
        w.world.state().files = if restore { backup } else { BTreeMap::new() };
        w.reopen();
        w.check();
        w.write(5, 3);
        w.check();
        w.flush();
        w.check();
        w.compact();
        w.check();
        w.reopen();
        w.check();
    }
}

#[test]
fn compaction_never_takes_half_a_flush() {
    for reverse in [false, true] {
        let mut w = Writes::new(LOGGED, 150);
        w.clock(20 * MINUTE);
        let instant = 19 * MINUTE + 5;
        w.write(instant, 5);
        w.flush();
        w.compact();
        w.write(instant, 9);
        w.write(5, 7);
        w.world.arm(Some(Fault {
            at: 2,
            loss: Loss::Nothing,
            is_crash: false,
        }));
        assert!(w.driver.flush(w.now).is_err());
        assert_eq!(w.driver.engine().flush_block_count(), 2);
        w.world.arm(None);
        let before = w.driver.engine().compact_before().unwrap();
        let mut keys = vec![];
        for at in 0..2 {
            let engine = w.driver.engine();
            keys.push((
                engine.flush_key(at).unwrap().to_owned(),
                engine.flush_bytes(at).unwrap().to_vec(),
            ));
        }
        if reverse {
            keys.reverse();
        }
        w.compact();
        for (key, bytes) in keys {
            assert!(w.world.put_if_absent(&key, &bytes).unwrap());
            let present = w.world.state().objects.clone();
            w.compact();
            assert_eq!(w.world.state().objects, present);
            assert_eq!(w.driver.engine().compact_before().unwrap(), before);
            w.check();
        }
        w.flush();
        w.check();
        w.compact();
        w.check();
        w.reopen();
        w.check();
    }
}

fn crash_correction(mode: DurabilityMode, fault: Option<Fault>) -> u64 {
    let mut w = Writes::new(mode, 150);
    w.write(5, 6);
    w.flush();
    w.clock(2 * MINUTE);
    w.compact();
    w.check();
    let start = w.world.state().writes.len();
    let frame = Frame::new(1, 2)
        .gauge(NOON + 5, "a", "load", 3)
        .delta(NOON + 5, "a", "hits", 7)
        .encode();
    w.world.arm(fault);
    let outcome = w.driver.append(w.now, &system(1), &frame);
    if outcome == AppendOutcome::Committed {
        let _ = w.driver.flush(w.now);
    }
    let count = w.world.state().writes.len() - start;
    assert_eq!(w.world.is_down(), fault.is_some());
    w.world.arm(None);
    w.reopen();
    let retry = w.driver.append(w.now, &system(1), &frame);
    if mode == LOGGED && outcome == AppendOutcome::Committed {
        assert_eq!(retry, AppendOutcome::Duplicate);
    }
    assert!(matches!(
        retry,
        AppendOutcome::Duplicate | AppendOutcome::Committed
    ));
    w.levels.insert(NOON + 5, 3);
    w.check();
    w.flush();
    w.check();
    w.compact();
    w.check();
    w.reopen();
    w.check();
    assert_eq!(w.world.stored().total("hits"), 7);
    count as u64
}

#[test]
fn correction_model_crashes_at_every_write() {
    for mode in [LOGGED, DOUBLED] {
        for at in 1..=crash_correction(mode, None) {
            for loss in LOSSES {
                crash_correction(
                    mode,
                    Some(Fault {
                        at,
                        loss,
                        is_crash: true,
                    }),
                );
            }
        }
    }
}

#[test]
fn acknowledged_request_retries_after_recovery_keep_the_original_order() {
    let mut w = Writes::new(LOGGED, 150);
    let request = |w: &mut Writes, batch| {
        let f = Frame::new(1, batch)
            .gauge(NOON + 5, "a", "load", 6)
            .delta(NOON + 5, "a", "hits", 7)
            .encode();
        w.driver
            .append_all(w.now, &system(1), &[&f], Some((77, NOON + HOUR)))
    };
    assert_eq!(request(&mut w, 1), AppendOutcome::Committed);
    w.batch = 1;
    w.levels.insert(NOON + 5, 6);
    w.check();
    w.reopen();
    w.check();
    w.write(5, 3);
    w.check();
    for batch in 3..=5 {
        assert_eq!(request(&mut w, batch), AppendOutcome::Duplicate);
        w.check();
        w.reopen();
        w.check();
        assert_eq!(w.world.stored().total("hits"), 7);
    }
    w.clock(2 * MINUTE);
    w.compact();
    w.check();
}

fn interleaved_hours(mode: DurabilityMode) {
    let mut w = Writes::new(mode, 150);
    w.clock(2 * HOUR);
    // A and C start in hour zero. The write in between starts in
    // hour one, at an instant A also has. A+C must not overtake it.
    w.write(5, 8);
    w.write(HOUR + 5, 5);
    w.flush();
    w.check();
    w.write(HOUR + 5, 9);
    w.flush();
    w.check();
    w.write(10, 7);
    w.flush();
    w.check();
    w.compact();
    w.check();
    w.reopen();
    w.check();
}

/// An unrestricted relay scan omits `.self` series and `.self` loss marks in both the ring and flushed blocks.
#[test]
fn relay_root_scan_omits_self_series_and_loss_marks() {
    let mut config = small(LOGGED);
    config.max_series_per_scope = 2;
    let world = World::default();
    let mut driver = world.open(config, NOON).unwrap();
    let tiers = CompactConfig::new();
    let range = TimeRange::closed(NOON, NOON + MINUTE).unwrap();
    let mut frame = Frame::new(1, 1);
    frame = frame
        .delta(NOON, "a/web", "hits", 5)
        .delta(NOON, ".self", "hits", 11)
        .delta(NOON, ".self", "server.a", 1)
        .delta(NOON, ".self", "server.b", 2)
        .delta(NOON, ".self", "server.c", 3)
        .delta(NOON, ".self/node", "hits", 13);
    commit(&mut driver, NOON, &system(1), &frame.encode());
    for source in ["ring", "blocks"] {
        let sys_scan = RawScan::new(
            ReadGrant::new(Grant::root(), PrincipalRole::System).unwrap(),
            None,
            Some("hits".to_owned()),
            vec![],
            SECOND,
            SECOND,
            RawOperator::Increase,
        )
        .unwrap();
        let sys = driver
            .scan_raw_series(sys_scan, range, tiers, NOON)
            .unwrap();
        let sys_answer = Answer::of(&sys);
        assert!(sys_answer.total() >= 16, "{source}: {sys_answer:?}");
        assert!(
            sys_answer.quality.contains_key(".self"),
            "{source}: expected .self loss mark for System, got {:?}",
            sys_answer.quality
        );

        let relay_scan = RawScan::new(
            ReadGrant::new(Grant::root(), PrincipalRole::Relay).unwrap(),
            None,
            Some("hits".to_owned()),
            vec![],
            SECOND,
            SECOND,
            RawOperator::Increase,
        )
        .unwrap();
        let relay = driver
            .scan_raw_series(relay_scan, range, tiers, NOON)
            .unwrap();
        let relay_answer = Answer::of(&relay);
        assert_eq!(relay_answer.total(), 5, "{source}: relay saw .self data");
        assert!(
            relay_answer.quality.is_empty(),
            "{source}: relay saw .self quality marks: {:?}",
            relay_answer.quality
        );
        if source == "ring" {
            assert!(driver.flush(NOON).unwrap());
        }
    }
}

#[test]
#[ignore = "optimized builds only"]
fn read_stored_gauges() {
    use std::{hint::black_box, time::Instant};
    let world = World::default();
    let now = NOON + HOUR;
    let mut driver = world.open(small(LOGGED), now).unwrap();
    for i in 0..32 {
        let mut f = Frame::new(1, i + 1);
        for j in 0..64 {
            let at = i * 64 + j;
            f = f.gauge(NOON + at * 1000, "a", "load", at as i64);
        }
        commit(&mut driver, now, &system(1), &f.encode());
        driver.flush(now).unwrap();
    }
    for (kind, end, n) in [("narrow", NOON + SECOND, 2000), ("wide", NOON + HOUR, 300)] {
        let q = Question {
            scope: ScopeKind::Recursive,
            prefix: "a",
            ask: What::Level,
            every_ms: SECOND,
            start_ms: NOON,
            end_ms: Some(end),
            code: None,
        };
        let mut read = || black_box(driver.query(q.plan(), q.range(), tiers(), now).unwrap());
        assert_eq!(
            Answer::of(&read()).levels[&id("a", "load", &[])].len(),
            if kind == "wide" { 2048 } else { 1 }
        );
        let start = Instant::now();
        for _ in 0..n {
            read();
        }
        println!("{kind}_ns {}", start.elapsed().as_nanos() / n);
    }
}

#[test]
fn reordering_gauges_keeps_settled_increases() {
    let mut w = Writes::new(LOGGED, 150);
    w.clock(2 * HOUR);
    let mut expected = None;
    for batch in 1..=4 {
        let mut frame = Frame::new(1, batch)
            .gauge(NOON + 5, "a", "load", 10 - batch as i64)
            .delta(NOON + 5, "a", "hits", batch)
            .shape(NOON + 5, "a", "latency", 2 * batch);
        if batch == 1 {
            frame = frame.total(NOON + 5, "a", "total", 10, Some(NOON)).total(
                NOON + 5,
                "a",
                "total",
                11,
                Some(NOON),
            );
        }
        commit(&mut w.driver, w.now, &system(1), &frame.encode());
        w.flush();
        let current = w.world.stored().total("total");
        assert_eq!(current, *expected.get_or_insert(current));
        if batch % 2 == 0 {
            w.compact();
            w.reopen();
            w.compact();
            let stored = w.world.stored();
            for resolution in [
                metrics_block::Resolution::Raw,
                metrics_block::Resolution::OneMinute,
                metrics_block::Resolution::OneHour,
            ] {
                let totals = stored.totals(resolution);
                assert_eq!(totals[&("a".into(), "total".into())], current);
                assert_eq!(
                    totals[&("a".into(), "hits".into())],
                    batch * (batch + 1) / 2
                );
                assert_eq!(totals[&("a".into(), "latency".into())], batch * (batch + 1));
            }
        }
    }
}

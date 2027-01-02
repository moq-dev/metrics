#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use metrics_otlp::{Principal as OtlpPrincipal, PrincipalRole as OtlpRole, RunId as OtlpRunId};
use metrics_ring::*;
use std::collections::HashMap;

const NOW: u64 = 1_000_000;
/// How `label_pairs` says that a value was folded. No label can have it, since it is a control character.
const FOLDED: &str = "\u{1}";
const DELTA: Temporality = Temporality::Delta { window_ms: 1000 };
const UNKNOWN: Temporality = Temporality::Cumulative { start_ms: None };

fn otlp_request() -> Vec<u8> {
    br#"{"resourceMetrics":[{"scopeMetrics":[{"scope":{"name":"meter","version":"1"},"metrics":[{"name":"requests","sum":{"dataPoints":[{"startTimeUnixNano":"1000000000000","timeUnixNano":"1000000000000","asInt":"10"},{"startTimeUnixNano":"1000000000000","timeUnixNano":"1000001000000","asDouble":12.5}],"aggregationTemporality":2,"isMonotonic":true}},{"name":"load","gauge":{"dataPoints":[{"timeUnixNano":"1000000000000","asInt":"0"},{"timeUnixNano":"1000001000000","asDouble":0.5}]}}]}]}]}"#.to_vec()
}

#[test]
fn otlp_mixed_integer_float_counter_ingests_as_one_ring_series() {
    let principal = OtlpPrincipal::scoped("tenant", OtlpRole::Tenant, "tenant/app").unwrap();
    let export =
        metrics_otlp::decode_json(&otlp_request(), &principal, OtlpRunId::new(1).unwrap(), 1)
            .unwrap();
    let mut f = Fixture::new(wide());
    for index in 0..export.batch_count() {
        let bytes = export.encode_batch(index).unwrap();
        let batch = Batch::decode(&bytes).unwrap();
        f.ingest(NOW, &batch);
    }
    let key = f.only("tenant/app", false, "requests");
    assert_eq!(f.ring.series_count(), 2);
    let gauge = f.only("tenant/app", false, "load");
    let Some(GaugeValue::Float(last)) = f.ring.point_gauge(gauge, 1) else {
        panic!("float gauge");
    };
    assert_eq!(last.get(), 0.5);
    let Some(CounterValue::Float(total)) = f.ring.series_total(key) else {
        panic!("float total");
    };
    assert_eq!(total.get(), 12.5);
}

fn since(start_ms: u64) -> Temporality {
    Temporality::Cumulative {
        start_ms: Some(start_ms),
    }
}

fn integer(value: u64) -> SampleValue {
    SampleValue::Counter(CounterValue::Integer(value))
}

fn finite(value: f64) -> Finite {
    Finite::new(value).expect("finite")
}

fn labels(pairs: &[(&str, &str)]) -> Labels {
    let mut labels = Labels::empty();
    for (key, value) in pairs {
        labels.insert(key, value).expect("valid label");
    }
    labels
}

fn histogram(scale: i8, zeros: u64, sum: f64, runs: &[(i32, u64)]) -> ExpHistogram {
    with_threshold(scale, 0.0, zeros, sum, runs)
}

fn with_threshold(
    scale: i8,
    threshold: f64,
    zeros: u64,
    sum: f64,
    runs: &[(i32, u64)],
) -> ExpHistogram {
    let positive: Vec<_> = runs
        .iter()
        .map(|&(offset, count)| BucketRun { offset, count })
        .collect();
    let total = positive.iter().fold(zeros, |n, run| n + run.count);
    let scale = Scale::new(scale).expect("valid scale");
    let max_buckets = BucketLimit::new(160).expect("valid capacity");
    let threshold = NonNegativeFinite::new(threshold).expect("valid threshold");
    ExpHistogram::from_runs(
        scale,
        max_buckets,
        threshold,
        zeros,
        &positive,
        &[],
        total,
        finite(sum),
        None,
    )
    .expect("histogram")
}

fn seed() -> HashSeed {
    new_seed(0x1020_3040, 0x5060_7080).unwrap()
}

fn clock(unix_ms: u64) -> CollectorTime {
    CollectorTime::new(unix_ms)
}

/// Someone who may write everywhere, with this verified metadata.
fn root(id: u64, metadata: Labels) -> Source {
    Source::new(id, Grant::root(), PrincipalRole::System, metadata)
}

fn committed(outcome: IngestOutcome) -> CommitSummary {
    match outcome {
        IngestOutcome::Committed(summary) => summary,
        other => panic!("not committed: {other:?}"),
    }
}

fn is_committed(outcome: IngestOutcome) -> bool {
    matches!(outcome, IngestOutcome::Committed(_))
}

/// A ring and an emitter that numbers its batches.
struct Fixture {
    ring: HotRing,
    source: Source,
    sent: u64,
    now: u64,
}

impl Fixture {
    fn new(config: LimitsConfig) -> Fixture {
        let limits = Limits::new(config).expect("limits that agree");
        Fixture {
            ring: HotRing::new(limits, seed(), clock(NOW)).expect("room for the tables"),
            source: root(1, Labels::empty()),
            sent: 0,
            now: NOW,
        }
    }

    fn ingest(&mut self, now: u64, batch: &Batch) -> IngestOutcome {
        self.ring.ingest(clock(now), &self.source, batch)
    }

    /// Sends one event in a batch of its own.
    fn event(&mut self, event: Event) -> CommitSummary {
        let mut batch = self.batch();
        batch.push_event(event).unwrap();
        committed(self.ingest(self.now, &batch))
    }

    /// What Delta counters add up to at and below a prefix, or in all scopes.
    fn below(&self, prefix: &str, name: &str) -> Option<u64> {
        if prefix.is_empty() {
            return delta_total_of_all(&self.ring, name);
        }
        let selector = ScopeSelector::new(ScopeKind::Recursive, prefix).expect("selector");
        delta_total_of(&self.ring, &selector, name)
    }

    fn event_keys(&self) -> Vec<EventKey> {
        let next = |key: &EventKey| self.ring.newer_event(*key);
        std::iter::successors(self.ring.oldest_event(), next).collect()
    }

    fn batch(&mut self) -> Batch {
        self.sent += 1;
        Batch::new(RunId::new(1).unwrap(), self.sent)
    }

    fn send(
        &mut self,
        at: u64,
        scope: &str,
        name: &str,
        pairs: &[(&str, &str)],
        temporality: Temporality,
        value: SampleValue,
    ) -> CommitSummary {
        let mut batch = self.batch();
        let kind = match (&temporality, &value) {
            (Temporality::Delta { window_ms }, SampleValue::Counter(CounterValue::Integer(_))) => {
                SeriesKind::DeltaCounterInt {
                    window_ms: *window_ms,
                }
            }
            (Temporality::Delta { window_ms }, SampleValue::Counter(CounterValue::Float(_))) => {
                SeriesKind::DeltaCounterFloat {
                    window_ms: *window_ms,
                }
            }
            (Temporality::Delta { window_ms }, SampleValue::Histogram(_)) => {
                SeriesKind::DeltaHistogram {
                    window_ms: *window_ms,
                }
            }
            (Temporality::Cumulative { .. }, SampleValue::Counter(CounterValue::Integer(_))) => {
                SeriesKind::CumulativeCounterInt
            }
            (Temporality::Cumulative { .. }, SampleValue::Counter(CounterValue::Float(_))) => {
                SeriesKind::CumulativeCounterFloat
            }
            (Temporality::Cumulative { .. }, SampleValue::Histogram(_)) => {
                SeriesKind::CumulativeHistogram
            }
            (_, SampleValue::Gauge(GaugeValue::Integer(_))) => SeriesKind::GaugeInt,
            (_, SampleValue::Gauge(GaugeValue::Float(_))) => SeriesKind::GaugeFloat,
            (_, SampleValue::EndOfSeries) => SeriesKind::UntypedEndOfSeries,
        };
        let start_ms = match (&kind, temporality) {
            (SeriesKind::GaugeInt | SeriesKind::GaugeFloat | SeriesKind::UntypedEndOfSeries, _) => {
                None
            }
            (_, Temporality::Cumulative { start_ms }) => start_ms,
            (_, Temporality::Delta { .. }) => None,
        };
        batch
            .push_sample(
                MetricSample::new_typed(at, scope, name, labels(pairs), kind, start_ms, value)
                    .expect("sample"),
            )
            .expect("room");
        committed(self.ingest(self.now, &batch))
    }

    fn delta(&mut self, scope: &str, name: &str, value: u64) -> CommitSummary {
        self.send(self.now, scope, name, &[], DELTA, integer(value))
    }

    fn keys(&self) -> Vec<SeriesKey> {
        std::iter::successors(self.ring.next_series(None), |key| {
            self.ring.next_series(Some(*key))
        })
        .collect()
    }

    fn find(&self, scope: &str, overflow: bool, name: &str) -> Vec<SeriesKey> {
        self.keys()
            .into_iter()
            .filter(|key| {
                self.ring.series_scope(*key) == Some(scope)
                    && self
                        .ring
                        .series_class(*key)
                        .unwrap()
                        .ne(&SeriesClass::Exact)
                        == overflow
                    && self.ring.series_name(*key) == Some(name)
            })
            .collect()
    }

    fn only(&self, scope: &str, overflow: bool, name: &str) -> SeriesKey {
        let found = self.find(scope, overflow, name);
        assert_eq!(found.len(), 1, "{scope} {name}");
        found[0]
    }

    /// Each point's kind and increase.
    fn counted(&self, key: SeriesKey) -> Vec<(PointKind, u64)> {
        (0..self.ring.series_point_count(key).unwrap())
            .map(|index| {
                let value = match self.ring.point_counter(key, index) {
                    Some(CounterValue::Integer(value)) => value,
                    _ => 0,
                };
                (self.ring.point_kind(key, index).unwrap(), value)
            })
            .collect()
    }

    fn total(&self, key: SeriesKey) -> u64 {
        match self.ring.series_total(key) {
            Some(CounterValue::Integer(total)) => total,
            _ => panic!("no integer total"),
        }
    }

    fn label_pairs(&self, key: SeriesKey) -> Vec<(String, String)> {
        (0..self.ring.series_label_count(key).unwrap())
            .map(|at| {
                (
                    self.ring.series_label_key(key, at).unwrap().to_owned(),
                    match self.ring.series_label_folded(key, at).unwrap() {
                        true => FOLDED.to_owned(),
                        false => self.ring.series_label_value(key, at).unwrap().to_owned(),
                    },
                )
            })
            .collect()
    }
}

fn wide() -> LimitsConfig {
    LimitsConfig::new(64_000_000, 64, 16, 16)
}

fn narrow(max_series: u32, per_scope: u32, children: u32) -> LimitsConfig {
    LimitsConfig::new(16_000_000, max_series, per_scope.min(max_series), children)
}

#[test]
fn answers_the_recorded_cases_like_the_interpreter() {
    let mut count = 0;
    for line in include_str!("../rattle/metrics_ring/mir/cases.txt").lines() {
        let parts: Vec<&str> = line.split(' ').collect();
        let input: Vec<u8> = (0..parts[1].len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&parts[1][at..at + 2], 16).unwrap())
            .collect();
        assert_ne!(parts[2], "0", "{line}");
        let answer = match parts[0] {
            "point_cases" => point_cases(&input),
            _ => ring_cases(&input),
        };
        assert_eq!(answer.to_string(), parts[2], "{line}");
        count += 1;
    }
    assert!(count > 10);
}

#[test]
fn a_batch_counts_once() {
    let mut f = Fixture::new(wide());
    let make = |id| {
        let mut batch = Batch::new(RunId::new(9).unwrap(), id);
        for name in ["bytes", "requests"] {
            let sample =
                MetricSample::new(NOW, "cdn/a", name, Labels::empty(), DELTA, integer(3)).unwrap();
            batch.push_sample(sample).unwrap();
        }
        batch
    };
    // Any order within the window counts, and any retry doesn't.
    for id in [5, 3, 4, 100] {
        assert!(is_committed(f.ingest(NOW, &make(id))));
    }
    for id in [5, 3, 4, 100] {
        assert_eq!(f.ingest(NOW, &make(id)), IngestOutcome::Duplicate);
    }
    assert!(is_committed(f.ingest(NOW, &make(228))));
    assert_eq!(f.ingest(NOW, &make(100)), IngestOutcome::Stale);
    assert_eq!(f.below("", "bytes"), Some(15));
    // Another authenticated emitter has batches of its own.
    let other = root(2, Labels::empty());
    assert!(is_committed(f.ring.ingest(clock(NOW), &other, &make(5))));
}

#[test]
fn a_retry_from_before_a_restart_is_known() {
    let mut f = Fixture::new(wide());
    for (run, id, is_new) in [
        (1, 7, true),
        (2, 1, true),
        (1, 7, false),
        (1, 8, true),
        (2, 1, false),
    ] {
        let outcome = f.ingest(NOW, &Batch::new(RunId::new(run).unwrap(), id));
        assert_eq!(is_committed(outcome), is_new);
        assert!(is_new || outcome == IngestOutcome::Duplicate);
    }
}

#[test]
fn active_emitters_are_never_forgotten() {
    let limits = LimitsConfig {
        max_emitters: 2,
        window_ms: 1000,
        idle_ttl_ms: 1000,
        max_future_ms: 0,
        ..wide()
    };
    let mut f = Fixture::new(limits);
    let ingest = |f: &mut Fixture, now, id| {
        let batch = Batch::new(RunId::new(1).unwrap(), 1);
        f.ring
            .ingest(clock(now), &root(id, Labels::empty()), &batch)
    };
    assert!(is_committed(ingest(&mut f, NOW, 1)));
    assert!(is_committed(ingest(&mut f, NOW, 2)));
    let full = IngestOutcome::Backpressure(BackpressureReason::EmitterTableFull);
    assert_eq!(ingest(&mut f, NOW, 3), full);
    assert_eq!(ingest(&mut f, NOW, 1), IngestOutcome::Duplicate);
    assert_eq!(f.ring.stats().backpressure_batches, 1);
    assert_eq!(ingest(&mut f, NOW + 1000, 3), full);
    assert!(is_committed(ingest(&mut f, NOW + 1001, 3)));
}

#[test]
fn a_retry_is_known_for_as_long_as_its_samples_are_accepted() {
    let limits = LimitsConfig {
        window_ms: 60_000,
        idle_ttl_ms: 1000,
        max_future_ms: 5000,
        ..wide()
    };
    let mut f = Fixture::new(limits);
    let mut batch = f.batch();
    let sample = MetricSample::new(NOW + 5000, "a", "n", Labels::empty(), DELTA, integer(1));
    batch.push_sample(sample.unwrap()).unwrap();
    assert_eq!(committed(f.ingest(NOW, &batch)).stored, 1);
    // The series is long gone by then, but the sample is still within the window.
    let retry = f.ingest(NOW + 65_000, &batch);
    assert_eq!(retry, IngestOutcome::Duplicate);
}

#[test]
fn cumulative_streams_count_only_what_is_new() {
    use PointKind::*;
    let cases: &[(&[(Option<u64>, u64)], &[(PointKind, u64)])] = &[
        // A new stream with a known start brings its lifetime.
        (
            &[(Some(10), 100), (Some(10), 130), (Some(10), 130)],
            &[(Start, 100), (Increase, 30), (Increase, 0)],
        ),
        // Without one, the first value may be old. After a decrease, all of the value is new.
        (
            &[(None, 100), (None, 130), (None, 20)],
            &[(Baseline, 0), (Increase, 30), (Reset, 20)],
        ),
        // A later start is a restart, even if the value is higher.
        (
            &[(Some(10), 100), (Some(20), 150)],
            &[(Start, 100), (Reset, 150)],
        ),
        // A decrease under the same start contradicts it, so nothing counts.
        (
            &[(Some(10), 100), (Some(10), 40), (Some(10), 45)],
            &[(Start, 100), (Reset, 0), (Increase, 5)],
        ),
        // An older start is a leftover of the process before.
        (
            &[(Some(20), 100), (Some(10), 500), (Some(20), 101)],
            &[(Start, 100), (Increase, 1)],
        ),
        // A start that is learned later is of the same stream if it was before what is here.
        (
            &[(None, 100), (Some(10), 130), (None, 140)],
            &[(Baseline, 0), (Increase, 30), (Increase, 10)],
        ),
        (
            &[(None, 100), (Some(NOW + 1), 130)],
            &[(Baseline, 0), (Reset, 130)],
        ),
    ];
    for (sent, expected) in cases {
        let mut f = Fixture::new(wide());
        for (step, (start_ms, value)) in sent.iter().enumerate() {
            let temporality = Temporality::Cumulative {
                start_ms: *start_ms,
            };
            f.now = NOW + step as u64 * 10;
            f.send(f.now, "a", "n", &[], temporality, integer(*value));
        }
        let key = f.only("a", false, "n");
        assert_eq!(f.counted(key), *expected);
        assert_eq!(
            f.total(key),
            expected.iter().map(|point| point.1).sum::<u64>()
        );
    }
}

#[test]
fn cumulative_resets_are_merged_across_wire_groups() {
    use PointKind::*;
    for verified in [false, true] {
        let mut f = Fixture::new(wide());
        if verified {
            f.source = root(1, labels(&[("node", "verified")]));
        }
        let mut batch = f.batch();
        for (time, temporality, value) in [
            (10, UNKNOWN, 100),
            (20, since(NOW + 15), 5),
            (30, UNKNOWN, 110),
        ] {
            let peer = if verified && time == 20 {
                labels(&[("node", "peer")])
            } else {
                Labels::empty()
            };
            let sample = MetricSample::new(NOW + time, "a", "n", peer, temporality, integer(value));
            batch.push_sample(sample.unwrap()).unwrap();
        }
        let report = committed(f.ingest(NOW + 30, &batch));
        let key = f.only("a", false, "n");
        assert_eq!((report.stored, report.dropped()), (3, 0));
        assert_eq!(f.counted(key), [(Baseline, 0), (Reset, 5), (Increase, 105)]);
        assert_eq!(f.total(key), 110);
    }
}

#[test]
fn merging_groups_respects_first_use_ties_and_chronological_order() {
    use PointKind::*;
    let mut f = Fixture::new(narrow(1, 1, 1));
    let mut batch = f.batch();
    for (name, time, temporality, value) in [
        ("first", 30, UNKNOWN, 100),
        ("other", 10, UNKNOWN, 200), // Earlier, but the first series gets the slot.
        ("first", 30, since(NOW + 15), 110), // Tie goes to the first group.
        ("first", 20, UNKNOWN, 90),  // Late within that group.
    ] {
        let sample = MetricSample::new(
            NOW + time,
            "a",
            name,
            Labels::empty(),
            temporality,
            integer(value),
        );
        batch.push_sample(sample.unwrap()).unwrap();
    }
    let report = committed(f.ingest(NOW + 30, &batch));
    assert_eq!((report.stored, report.dropped()), (3, 1));
    assert_eq!(f.ring.stats().late_dropped, 0);
    assert_eq!(f.ring.stats().cardinality_dropped, 1);
    assert_eq!(
        f.counted(f.only("a", false, "first")),
        [(Baseline, 0), (Increase, 10), (Increase, 10)]
    );
}

#[test]
fn a_full_batch_of_restarts_counts_each_lifetime_once() {
    let mut f = Fixture::new(LimitsConfig {
        max_prefixes: 8,
        max_tenants: 4,
        max_points_per_series: 1024,
        ..wide()
    });
    let mut batch = f.batch();
    for at in (NOW..NOW + 1024).rev() {
        let sample = MetricSample::new(at, "a", "n", Labels::empty(), since(at), integer(1));
        batch.push_sample(sample.unwrap()).unwrap();
    }
    let report = committed(f.ingest(NOW + 1024, &batch));
    assert_eq!((report.stored, report.dropped()), (1024, 0));
    assert_eq!(f.ring.stats().resets, 1023);
    assert_eq!(f.total(f.only("a", false, "n")), 1024);
}

#[test]
fn points_say_their_start_and_the_last_value_is_kept() {
    let mut f = Fixture::new(wide());
    let sent = [
        (Some(5), 1000),
        (None, 1010),
        (Some(NOW), 3),
        (Some(NOW), 9),
    ];
    for (start_ms, value) in sent {
        f.now += 1;
        let temporality = Temporality::Cumulative { start_ms };
        f.send(f.now, "a", "n", &[], temporality, integer(value));
    }
    let key = f.only("a", false, "n");
    let starts: Vec<_> = (0..4).map(|at| f.ring.point_start_ms(key, at)).collect();
    assert_eq!(starts, [Some(5), Some(5), Some(NOW), Some(NOW)]);
    let increases: Vec<u64> = f.counted(key).iter().map(|point| point.1).collect();
    assert_eq!(increases, [1000, 10, 3, 6]);
    let Some(CounterValue::Integer(9)) = f.ring.series_last_counter(key) else {
        panic!("not the last value");
    };
}

#[test]
fn a_series_that_was_evicted_comes_back_as_a_baseline() {
    let limits = LimitsConfig {
        window_ms: 1000,
        idle_ttl_ms: 1000,
        max_future_ms: 0,
        ..wide()
    };
    let mut f = Fixture::new(limits);
    f.send(NOW, "a", "n", &[], since(5), integer(100));
    f.now += 2000;
    f.ring.sweep(clock(f.now)).unwrap();
    assert_eq!(
        (f.ring.series_count(), f.ring.stats().evicted_series),
        (0, 1)
    );
    // Another series with a known start is still new.
    f.send(f.now, "a", "other", &[], since(5), integer(7));
    f.send(f.now, "a", "n", &[], since(5), integer(160));
    f.send(f.now, "a", "n", &[], since(5), integer(165));
    let key = f.only("a", false, "n");
    assert_eq!(
        f.counted(key),
        [(PointKind::Baseline, 0), (PointKind::Increase, 5)]
    );
    let other = f.only("a", false, "other");
    assert_eq!(f.counted(other), [(PointKind::Start, 7)]);
}

#[test]
fn evictions_beyond_what_is_remembered_never_count_twice() {
    // Two tombstones, but three evicted series.
    let limits = LimitsConfig {
        window_ms: 1000,
        idle_ttl_ms: 1000,
        max_future_ms: 0,
        ..narrow(2, 2, 2)
    };
    let mut f = Fixture::new(limits);
    let mut last = 0;
    for name in ["one", "two", "three"] {
        last = f.now;
        f.send(f.now, "a", name, &[], since(5), integer(100));
        f.now += 2000;
    }
    f.ring.sweep(clock(f.now)).unwrap();
    // The first one was forgotten, so a start from before it went is a baseline.
    f.send(f.now, "a", "one", &[], since(5), integer(200));
    let key = f.only("a", false, "one");
    assert_eq!(f.counted(key), [(PointKind::Baseline, 0)]);
    // A process that started since can't have been counted.
    f.send(f.now, "a", "new", &[], since(last), integer(3));
    let key = f.only("a", false, "new");
    assert_eq!(f.counted(key), [(PointKind::Start, 3)]);
}

#[test]
fn a_refused_first_sample_doesnt_forget_the_eviction() {
    let limits = LimitsConfig {
        window_ms: 1000,
        idle_ttl_ms: 1000,
        max_future_ms: 0,
        ..wide()
    };
    let mut f = Fixture::new(limits);
    f.send(
        NOW,
        "a",
        "n",
        &[],
        since(5),
        SampleValue::Histogram(histogram(0, 9, 1.0, &[])),
    );
    f.now += 2000;
    // Late samples of a series that isn't here are refused before it is made.
    f.send(NOW, "a", "n", &[], since(5), integer(1));
    f.send(
        f.now,
        "a",
        "n",
        &[],
        since(5),
        SampleValue::Histogram(histogram(0, 20, 1.0, &[])),
    );
    let key = f.only("a", false, "n");
    assert_eq!(f.counted(key), [(PointKind::Baseline, 0)]);
}

#[test]
fn an_end_marker_is_immediate_and_a_known_stream_goes_on() {
    let mut f = Fixture::new(wide());
    f.send(NOW, "a", "n", &[], since(5), integer(10));
    f.send(NOW + 1, "a", "n", &[], since(5), SampleValue::EndOfSeries);
    let key = f.only("a", false, "n");
    assert_eq!(f.ring.series_ended_ms(key), Some(NOW + 1));
    f.send(NOW + 2, "a", "n", &[], since(5), SampleValue::EndOfSeries);
    assert_eq!(f.ring.stats().ended, 1);
    assert_eq!(f.ring.stats().unmatched_ends, 0);
    // Not later than the end.
    assert_eq!(
        f.send(NOW + 1, "a", "n", &[], since(5), integer(11))
            .dropped(),
        1
    );
    f.send(NOW + 3, "a", "n", &[], since(5), integer(14));
    assert_eq!(f.ring.series_ended_ms(key), None);
    assert_eq!(
        f.counted(key),
        [
            (PointKind::Start, 10),
            (PointKind::EndOfSeries, 0),
            (PointKind::Increase, 4)
        ]
    );
    // Without a start, it could be another stream.
    f.send(NOW, "a", "m", &[], UNKNOWN, integer(10));
    f.send(NOW + 1, "a", "m", &[], UNKNOWN, SampleValue::EndOfSeries);
    f.send(NOW + 2, "a", "m", &[], UNKNOWN, integer(90));
    assert_eq!(f.total(f.only("a", false, "m")), 0);
}

#[test]
fn a_typed_end_marker_ends_a_live_series() {
    let mut f = Fixture::new(wide());
    let mut batch = f.batch();
    batch
        .push_sample(
            MetricSample::new_typed(
                NOW,
                "a",
                "typed",
                Labels::empty(),
                SeriesKind::GaugeInt,
                None,
                SampleValue::Gauge(GaugeValue::Integer(1)),
            )
            .unwrap(),
        )
        .unwrap();
    f.ingest(NOW, &batch);
    let key = f.only("a", false, "typed");

    let mut marker = f.batch();
    marker
        .push_sample(
            MetricSample::new_typed(
                NOW + 1,
                "a",
                "typed",
                Labels::empty(),
                SeriesKind::GaugeInt,
                None,
                SampleValue::EndOfSeries,
            )
            .unwrap(),
        )
        .unwrap();
    f.ingest(NOW + 1, &marker);
    assert_eq!(f.ring.series_ended_ms(key), Some(NOW + 1));
    assert_eq!(f.ring.stats().ended, 1);
}

#[test]
fn an_untyped_marker_stays_between_cumulative_points() {
    let mut f = Fixture::new(wide());
    let mut batch = f.batch();
    for (at, value) in [(NOW, 100), (NOW + 2, 150)] {
        batch
            .push_sample(
                MetricSample::new_typed(
                    at,
                    "a",
                    "counter",
                    Labels::empty(),
                    SeriesKind::CumulativeCounterInt,
                    None,
                    integer(value),
                )
                .unwrap(),
            )
            .unwrap();
    }
    batch
        .push_sample(
            MetricSample::new(
                NOW + 1,
                "a",
                "counter",
                Labels::empty(),
                UNKNOWN,
                SampleValue::EndOfSeries,
            )
            .unwrap(),
        )
        .unwrap();
    f.ingest(NOW + 2, &batch);
    let key = f.only("a", false, "counter");
    assert_eq!(f.total(key), 0);
    assert_eq!(f.ring.series_ended_ms(key), None);
    assert_eq!(f.ring.stats().ended, 1);
}

#[test]
fn an_untyped_marker_ends_every_live_typed_series() {
    let mut f = Fixture::new(wide());
    let mut batch = f.batch();
    batch
        .push_sample(
            MetricSample::new_typed(
                NOW,
                "a",
                "shared",
                Labels::empty(),
                SeriesKind::CumulativeCounterInt,
                None,
                integer(1),
            )
            .unwrap(),
        )
        .unwrap();
    batch
        .push_sample(
            MetricSample::new_typed(
                NOW,
                "a",
                "shared",
                Labels::empty(),
                SeriesKind::GaugeInt,
                None,
                SampleValue::Gauge(GaugeValue::Integer(1)),
            )
            .unwrap(),
        )
        .unwrap();
    batch
        .push_sample(
            MetricSample::new(
                NOW + 1,
                "a",
                "shared",
                Labels::empty(),
                UNKNOWN,
                SampleValue::EndOfSeries,
            )
            .unwrap(),
        )
        .unwrap();
    f.ingest(NOW + 1, &batch);
    assert_eq!(f.ring.stats().ended, 2);
}

#[test]
fn the_end_of_a_folded_child_leaves_its_siblings_alone() {
    let mut f = Fixture::new(narrow(8, 8, 1));
    f.delta("a/one", "n", 1);
    f.delta("a/two", "n", 2);
    f.delta("a/three", "n", 3);
    f.send(NOW, "a/two", "n", &[], DELTA, SampleValue::EndOfSeries);
    let key = f.only("a", true, "n");
    assert_eq!(f.ring.series_ended_ms(key), None);
    assert_eq!(f.ring.stats().unmatched_ends, 1);
    assert_eq!(f.total(key), 5);
}

#[test]
fn overflow_is_exact_at_each_depth_and_never_a_scope() {
    let mut f = Fixture::new(narrow(64, 2, 2));
    for (scope, value) in [
        ("cdn/pid/a", 1),
        ("cdn/pid/b", 2),
        ("cdn/pid/c", 4),
        ("cdn/pid/d/deep", 8),
        ("cdn/other", 16),
        ("edge/x", 32),
        ("third", 64),
    ] {
        f.delta(scope, "bytes", value);
    }
    // The scope's own cap folds other names into its own overflow.
    f.delta("cdn/pid/a", "one", 1);
    let report = f.delta("cdn/pid/a", "two", 5);
    assert_eq!((report.stored, report.folded, report.dropped()), (0, 1, 0));
    assert_eq!(f.total(f.only("cdn/pid", true, "bytes")), 12);
    assert_eq!(f.total(f.only("", true, "bytes")), 64);
    assert_eq!(f.total(f.only("cdn/pid/a", true, "two")), 5);
    for (prefix, total) in [
        ("cdn/pid", 15),
        ("cdn", 31),
        ("edge", 32),
        ("", 127),
        ("cd", 0),
    ] {
        assert_eq!(f.below(prefix, "bytes"), Some(total), "{prefix}");
    }
    let refused = MetricSample::new(
        NOW,
        "cdn/.overflow",
        "n",
        Labels::empty(),
        DELTA,
        integer(1),
    );
    assert!(matches!(refused, Err(WireError::Invalid)));
}

#[test]
fn an_escaped_slash_doesnt_split_a_scope() {
    let mut f = Fixture::new(narrow(8, 8, 1));
    f.delta("a\\/b/c", "n", 1);
    f.delta("a\\/b/d", "n", 2);
    assert_eq!(f.total(f.only("a\\/b", true, "n")), 2);
}

#[test]
fn overflow_keeps_verified_and_low_cardinality_labels() {
    let limits = LimitsConfig {
        max_overflow_names: 1,
        max_label_values: 2,
        overflow_step_ms: 1000,
        ..narrow(8, 8, 1)
    };
    let mut f = Fixture::new(limits);
    f.source = root(1, labels(&[("node", "n1")]));
    f.delta("a/first", "n", 1);
    for user in 0..20u64 {
        let user = user.to_string();
        let region = if user.len() == 1 { "us" } else { "eu" };
        // The peer can't replace what the collector verified.
        let pairs = [
            ("node", "forged"),
            ("region", region),
            ("user", user.as_str()),
        ];
        assert_eq!(
            f.send(NOW, "a/second", "n", &pairs, DELTA, integer(1))
                .folded,
            1
        );
    }
    let mut seen = HashMap::new();
    for key in f.find("a", true, "n") {
        let pairs = f.label_pairs(key);
        assert_eq!(pairs[0], ("node".to_owned(), "n1".to_owned()));
        seen.insert((pairs[1].1.clone(), pairs[2].1.clone()), f.total(key));
    }
    let expected = [
        ("us", "0", 1),
        ("us", "1", 1),
        ("us", FOLDED, 8),
        ("eu", FOLDED, 10),
    ];
    assert_eq!(seen.len(), expected.len(), "{seen:?}");
    for (region, user, total) in expected {
        assert_eq!(seen[&(region.to_owned(), user.to_owned())], total);
    }
}

#[test]
fn overflow_gives_up_peer_labels_before_verified_ones() {
    let limits = LimitsConfig {
        max_overflow_names: 1,
        max_detail_series: 4,
        max_prefix_detail: 4,
        ..narrow(8, 8, 1)
    };
    let mut f = Fixture::new(limits);
    f.delta("a/first", "n", 1);
    for (node, value) in [
        ("n1", 1),
        ("n1", 2),
        ("n2", 4),
        ("n3", 8),
        ("n4", 16),
        ("n5", 32),
    ] {
        f.source = root(value, labels(&[("node", node)]));
        let region = value.to_string();
        f.send(
            NOW,
            "a/second",
            "n",
            &[("region", &region)],
            DELTA,
            integer(value),
        );
    }
    let mut seen: Vec<_> = f
        .find("a", true, "n")
        .into_iter()
        .map(|key| (f.total(key), f.label_pairs(key).len()))
        .collect();
    seen.sort();
    // All of n1's first region, n1 without its region, n2 and n3 without the peer's labels, and then only the total.
    assert_eq!(seen, [(1, 2), (2, 2), (4, 1), (8, 1), (48, 0)]);
    assert_eq!(f.below("a", "n"), Some(64));
    // A second name has no room, and says so.
    assert_eq!(f.delta("a/second", "m", 1).dropped(), 1);
    assert_eq!(f.ring.stats().cardinality_dropped, 1);
}

#[test]
fn reserved_overflow_survives_a_full_table() {
    let mut f = Fixture::new(narrow(2, 8, 8));
    f.delta("a/x", "n", 1);
    f.delta("b/x", "n", 1);
    for scope in ["a/y", "b/y", "c/y"] {
        assert_eq!(f.delta(scope, "n", 10).folded, 1, "{scope}");
        let cumulative = f.send(NOW, scope, "c", &[], since(1), integer(9));
        assert_eq!(cumulative.dropped(), 1);
        let gauge = SampleValue::Gauge(GaugeValue::Integer(1));
        assert_eq!(f.send(NOW, scope, "g", &[], UNKNOWN, gauge).dropped(), 1);
    }
    assert_eq!(f.ring.stats().cardinality_dropped, 6);
    assert_eq!(f.below("", "n"), Some(32));
}

#[test]
fn an_ended_series_makes_room_only_when_there_is_none() {
    let mut f = Fixture::new(narrow(1, 8, 8));
    f.send(NOW, "a", "old", &[], since(1), integer(1));
    assert_eq!(
        f.send(NOW, "b", "new", &[], since(1), integer(2)).dropped(),
        1
    );
    f.send(NOW, "a", "old", &[], since(1), SampleValue::EndOfSeries);
    assert_eq!(f.ring.series_count(), 1);
    assert_eq!(f.send(NOW, "b", "new", &[], since(1), integer(2)).stored, 1);
    assert_eq!(f.total(f.only("b", false, "new")), 2);
}

#[test]
fn a_name_keeps_distinct_typed_kinds() {
    let mut f = Fixture::new(wide());
    f.delta("a", "n", 1);
    let gauge = SampleValue::Gauge(GaugeValue::Integer(1));
    assert_eq!(f.send(NOW, "a", "n", &[], UNKNOWN, gauge).stored, 1);
    assert_eq!(f.send(NOW, "a", "n", &[], since(1), integer(1)).stored, 1);
    assert_eq!(f.ring.stats().kind_dropped, 0);
    let kinds: Vec<_> = f
        .keys()
        .into_iter()
        .filter_map(|key| f.ring.series_kind(key))
        .collect();
    assert!(kinds.contains(&StreamKind::DeltaInteger));
    assert!(kinds.contains(&StreamKind::GaugeInteger));
    assert!(kinds.contains(&StreamKind::CumulativeInteger));
}

#[test]
fn values_that_fit_no_total_are_refused_whole() {
    let mut f = Fixture::new(wide());
    f.delta("a", "n", u64::MAX);
    assert_eq!(f.delta("a", "n", 1).dropped(), 1);
    assert!(NonNegativeFinite::new(-1.0).is_none());
    let float =
        |value| SampleValue::Counter(CounterValue::Float(NonNegativeFinite::new(value).unwrap()));
    assert_eq!(f.send(NOW, "a", "f", &[], DELTA, float(f64::MAX)).stored, 1);
    assert_eq!(
        f.send(NOW, "a", "f", &[], DELTA, float(f64::MAX)).dropped(),
        1
    );
    assert_eq!(f.ring.stats().range_dropped, 2);
    assert_eq!(f.total(f.only("a", false, "n")), u64::MAX);
}

#[test]
fn late_samples_count_within_the_window() {
    let limits = LimitsConfig {
        window_ms: 5000,
        idle_ttl_ms: 5000,
        max_future_ms: 100,
        ..wide()
    };
    let mut f = Fixture::new(limits);
    f.delta("a", "n", 1);
    assert_eq!(
        f.send(NOW - 5000, "a", "n", &[], DELTA, integer(2)).stored,
        1
    );
    assert_eq!(
        f.send(NOW - 5001, "a", "n", &[], DELTA, integer(4))
            .dropped(),
        1
    );
    assert_eq!(
        f.send(NOW + 100, "a", "n", &[], DELTA, integer(8)).stored,
        1
    );
    assert_eq!(
        f.send(NOW + 101, "a", "n", &[], DELTA, integer(16))
            .dropped(),
        1
    );
    assert_eq!(f.below("", "n"), Some(11));
    let key = f.only("a", false, "n");
    // A range has its start but not its end. The point at NOW is the first, and that of NOW - 5000 the second.
    let range = |start, end| TimeRange::closed(start, end).unwrap();
    let next = |from, range| f.ring.next_in_range(key, from, range);
    assert_eq!(next(0, range(NOW - 9000, NOW)), Some(1));
    assert_eq!(next(0, range(NOW - 9000, NOW - 5000)), None);
    assert_eq!(next(0, range(NOW - 5000, NOW - 4999)), Some(1));
    assert_eq!(next(1, range(NOW, NOW + 1)), None);
    assert_eq!(next(1, range(NOW, NOW + 101)), Some(2));
    // An ordered series has no place for an older value.
    let gauge = |value| SampleValue::Gauge(GaugeValue::Integer(value));
    f.send(NOW, "a", "g", &[], UNKNOWN, gauge(1));
    assert_eq!(
        f.send(NOW - 1, "a", "g", &[], UNKNOWN, gauge(2)).dropped(),
        1
    );
    let stats = f.ring.stats();
    assert_eq!((stats.late_dropped, stats.future_dropped), (2, 1));
}

#[test]
fn a_seal_alone_never_lets_the_ring_overwrite_a_point() {
    let mut f = Fixture::new(LimitsConfig {
        keep_unflushed: true,
        max_points_per_series: 5,
        ..wide()
    });
    for value in 1..=4 {
        f.delta("a", "n", value);
    }
    let seal = f.ring.seal();
    f.delta("a", "n", 5);
    let key = f.only("a", false, "n");
    let pressure = IngestOutcome::Backpressure(BackpressureReason::Unflushed);
    let sixth = one(6, NOW, "a", "n", 6);
    assert_eq!(f.ingest(NOW, &sixth), pressure);
    assert_eq!(f.ring.flushed_cursor(), 0);
    assert_eq!(f.ring.series_point_count(key), Some(5));
    assert_eq!(f.ring.point_counter(key, 0), Some(CounterValue::Integer(1)));
    f.ring.mark_flushed(seal).unwrap();
    for value in 6..=9 {
        let batch = one(value, NOW, "a", "n", value);
        assert_eq!(committed(f.ingest(NOW, &batch)).stored, 1);
        assert_eq!(f.ingest(NOW, &batch), IngestOutcome::Duplicate);
    }
    let mut mixed = one(10, NOW, "b", "other", 12);
    mixed
        .push_sample(MetricSample::new(NOW, "a", "n", Labels::empty(), DELTA, integer(10)).unwrap())
        .unwrap();
    let before = (dump(&f.ring), f.ring.memory_bytes());
    assert_eq!(f.ingest(NOW, &mixed), pressure);
    assert_eq!((dump(&f.ring), f.ring.memory_bytes()), before);
    assert_eq!(
        f.counted(key).iter().map(|p| p.1).collect::<Vec<_>>(),
        [5, 6, 7, 8, 9]
    );
    let seal = f.ring.seal();
    assert_eq!(seal.cursor(), 9);
    f.ring.mark_flushed(seal).unwrap();
    assert_eq!(committed(f.ingest(NOW, &mixed)).stored, 2);
    assert_eq!(f.total(key), 55);
    assert_eq!(f.ring.stats().unflushed_points, 0);
}

#[test]
fn event_pressure_rolls_back_the_samples_and_all_events() {
    for global in [false, true] {
        let mut f = Fixture::new(LimitsConfig {
            max_events: if global { 3 } else { 8 },
            max_events_per_scope: 2,
            keep_unflushed: true,
            ..wide()
        });
        f.event(event(1, "a"));
        f.event(event(2, "b"));
        let mut batch = one(3, NOW, "a", "hits", 5);
        batch.push_event(event(3, "a")).unwrap();
        batch
            .push_event(event(4, if global { "c" } else { "a" }))
            .unwrap();
        let before = (dump(&f.ring), f.ring.memory_bytes(), f.ring.stats());
        let seal = f.ring.seal();
        assert_eq!(
            f.ingest(NOW, &batch),
            IngestOutcome::Backpressure(BackpressureReason::Unflushed)
        );
        assert_eq!((dump(&f.ring), f.ring.memory_bytes()), (before.0, before.1));
        assert_eq!(
            f.ring.stats(),
            Stats {
                backpressure_batches: 1,
                ..before.2
            }
        );
        f.ring.mark_flushed(seal).unwrap();
        let s = committed(f.ingest(NOW, &batch));
        assert_eq!((s.stored, s.events_stored), (1, 2));
        assert_eq!(f.ingest(NOW, &batch), IngestOutcome::Duplicate);
        assert_eq!(f.ring.stats().unflushed_events, 0);
        assert_eq!(
            f.event_keys()
                .iter()
                .map(|k| f.ring.event_seq(*k).unwrap())
                .collect::<Vec<_>>(),
            [2, 3, 4]
        );
    }
}

#[test]
fn event_removals_and_same_batch_duplicates_survive_every_allocation_failure() {
    let fresh = || {
        let mut f = Fixture::new(LimitsConfig {
            keep_unflushed: true,
            max_events: 3,
            max_events_per_scope: 2,
            ..wide()
        });
        f.event(event(1, "a"));
        f.event(event(2, "b"));
        f.event(event(3, "a"));
        let seal = f.ring.seal();
        f.ring.mark_flushed(seal).unwrap();
        f
    };
    let mut reference = fresh();
    let mut batch = reference.batch();
    // Take the local head, ignore a duplicate, then take the oldest
    // remaining global head. The already removed local slot is reused.
    for (seq, scope) in [(4, "a"), (4, "a"), (4, "c")] {
        batch.push_event(event(seq, scope)).unwrap();
    }
    let start = alloc::allocations();
    let summary = committed(reference.ingest(NOW, &batch));
    let count = alloc::allocations() - start;
    assert_eq!(
        (summary.events_stored, summary.dropped_events_duplicate),
        (2, 1)
    );
    assert_eq!(
        reference
            .event_keys()
            .iter()
            .map(|k| reference.ring.event_seq(*k).unwrap())
            .collect::<Vec<_>>(),
        [3, 4, 4]
    );
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        for after in 0..count {
            let mut f = fresh();
            let before = (dump(&f.ring), f.ring.memory_bytes());
            let (outcome, _) = alloc::refuse(after, refusal, || f.ingest(NOW, &batch));
            assert_eq!(
                outcome,
                IngestOutcome::Backpressure(BackpressureReason::AllocationFailed)
            );
            assert_eq!((dump(&f.ring), f.ring.memory_bytes()), before);
            assert_eq!(committed(f.ingest(NOW, &batch)), summary);
            assert_eq!(dump(&f.ring), dump(&reference.ring));
        }
    }
}

#[test]
fn a_gauge_or_an_end_marker_also_refuses_the_whole_batch() {
    for value in [
        SampleValue::Gauge(GaugeValue::Integer(2)),
        SampleValue::EndOfSeries,
    ] {
        let mut f = Fixture::new(LimitsConfig {
            max_points_per_series: 1,
            keep_unflushed: true,
            ..wide()
        });
        f.send(
            NOW,
            "a",
            "load",
            &[],
            UNKNOWN,
            SampleValue::Gauge(GaugeValue::Integer(1)),
        );
        let seal = f.ring.seal();
        let mut batch = one(2, NOW, "b", "hits", 1);
        batch
            .push_sample(
                MetricSample::new_typed(
                    NOW + 1,
                    "a",
                    "load",
                    Labels::empty(),
                    SeriesKind::GaugeInt,
                    None,
                    value,
                )
                .unwrap(),
            )
            .unwrap();
        let before = (dump(&f.ring), f.ring.memory_bytes());
        assert_eq!(
            f.ingest(NOW, &batch),
            IngestOutcome::Backpressure(BackpressureReason::Unflushed)
        );
        assert_eq!((dump(&f.ring), f.ring.memory_bytes()), before);
        f.ring.mark_flushed(seal).unwrap();
        assert_eq!(committed(f.ingest(NOW, &batch)).stored, 2);
        assert_eq!(f.ingest(NOW, &batch), IngestOutcome::Duplicate);
    }
}

#[test]
fn keeping_unflushed_does_not_make_an_impossible_sample_retryable() {
    let mut f = Fixture::new(LimitsConfig {
        keep_unflushed: true,
        ..tight(3000, 1)
    });
    let mut batch = f.batch();
    batch
        .push_sample(MetricSample::new(NOW, "a", "big", Labels::empty(), DELTA, big(1)).unwrap())
        .unwrap();
    assert_eq!(committed(f.ingest(NOW, &batch)).dropped_bytes, 1);
    assert_eq!(f.ingest(NOW, &batch), IngestOutcome::Duplicate);
}

#[test]
fn a_pinned_series_and_event_survive_reclaim_and_expiry() {
    let mut f = Fixture::new(LimitsConfig {
        keep_unflushed: true,
        window_ms: 10,
        idle_ttl_ms: 10,
        ..narrow(1, 1, 4)
    });
    f.delta("a", "first", 1);
    f.send(NOW + 1, "a", "first", &[], DELTA, SampleValue::EndOfSeries);
    f.event(event(1, "a"));
    assert_eq!(f.delta("b", "second", 2).folded, 1);
    let overflow = f.only("b", true, "second");
    assert_eq!(f.send(NOW, "b", "latency", &[], DELTA, big(1)).folded, 1);
    let histogram = f.only("b", true, "latency");
    let key = f.only("a", false, "first");
    let seal = f.ring.seal();
    f.ring.sweep(clock(NOW + 11)).unwrap();
    assert_eq!(f.ring.series_point_count(key), Some(2));
    assert_eq!(
        f.ring.point_counter(overflow, 0),
        Some(CounterValue::Integer(2))
    );
    assert_eq!(f.ring.point_histogram(histogram, 0).unwrap().count, 150);
    assert_eq!(f.ring.event_count(), 1);
    f.ring.mark_flushed(seal).unwrap();
    f.ring.sweep(clock(NOW + 11)).unwrap();
    assert_eq!((f.ring.series_count(), f.ring.event_count()), (0, 0));
    assert_eq!(
        (
            f.ring.stats().unflushed_points,
            f.ring.stats().unflushed_events
        ),
        (0, 0)
    );
}

#[test]
fn the_ring_wraps_and_counts_what_was_not_flushed() {
    let mut f = Fixture::new(LimitsConfig {
        max_points_per_series: 5,
        ..wide()
    });
    let mut old = None;
    for value in 1..=12u64 {
        f.delta("a", "n", value);
        if value == 4 {
            old = Some(f.ring.seal());
        }
        if value == 9 {
            let token = f.ring.seal();
            assert_eq!(token.cursor(), 9);
            assert_eq!(f.ring.mark_flushed(token), Ok(()));
            // An older seal can't take that back.
            assert_eq!(f.ring.mark_flushed(old.unwrap()), Err(RingError::StaleSeal));
        }
    }
    assert_eq!(f.ring.flushed_cursor(), 9);
    let key = f.only("a", false, "n");
    let values: Vec<u64> = f.counted(key).iter().map(|point| point.1).collect();
    assert_eq!(values, [8, 9, 10, 11, 12]);
    let stats = f.ring.stats();
    // Points 1 to 4 went before the flush, and 5 to 7 after it.
    assert_eq!((stats.evicted_points, stats.unflushed_points), (7, 4));
    assert_eq!(f.ring.first_after(key, 0), Some(0));
    assert_eq!(f.ring.first_after(key, 9), Some(2));
    assert_eq!(f.ring.first_after(key, 12), None);
    // What another ring sealed says nothing of this one.
    let mut other = Fixture::new(wide());
    other.ring = HotRing::new(
        Limits::new(wide()).unwrap(),
        new_seed(3, 4).unwrap(),
        clock(NOW),
    )
    .unwrap();
    for _ in 0..12 {
        other.delta("a", "n", 1);
    }
    let token = f.ring.seal();
    assert_eq!(token.cursor(), 12);
    let foreign = other.ring.seal();
    assert_eq!(foreign.cursor(), 12);
    assert_eq!(f.ring.mark_flushed(foreign), Err(RingError::StaleSeal));
    assert_eq!(f.ring.mark_flushed(token), Ok(()));
    assert_eq!(f.ring.flushed_cursor(), 12);
    for value in 13..=17 {
        f.delta("a", "n", value);
    }
    assert_eq!(f.ring.stats().unflushed_points, 4);
    f.delta("a", "n", 18);
    assert_eq!(f.ring.stats().unflushed_points, 5);
}

#[test]
fn an_overflow_point_joins_a_step_until_it_is_sealed() {
    let mut f = Fixture::new(narrow(8, 8, 1));
    f.delta("a/one", "n", 1);
    for value in [1, 2, 4] {
        f.delta("a/two", "n", value);
    }
    f.ring.seal();
    f.delta("a/two", "n", 8);
    f.send(NOW + 1000, "a/two", "n", &[], DELTA, integer(16));
    f.send(NOW, "a/three", "n", &[], DELTA, integer(32));
    let key = f.only("a", true, "n");
    let values: Vec<u64> = f.counted(key).iter().map(|point| point.1).collect();
    assert_eq!(values, [7, 40, 16]);
}

fn runs(ring: &HotRing, key: SeriesKey, index: u32) -> Vec<(i32, u64)> {
    let summary = ring.point_histogram(key, index).expect("a histogram");
    (0..summary.positive_runs)
        .map(|run| {
            let BucketRun { offset, count } = ring.point_positive_run(key, index, run).unwrap();
            (offset, count)
        })
        .collect()
}

#[test]
fn histograms_keep_every_bucket() {
    let mut f = Fixture::new(wide());
    let send = |f: &mut Fixture, at, start, value| {
        f.send(
            at,
            "a",
            "h",
            &[],
            since(start),
            SampleValue::Histogram(value),
        )
    };
    send(&mut f, NOW, 5, histogram(2, 1, 10.0, &[(-3, 2), (4, 5)]));
    send(
        &mut f,
        NOW + 1,
        5,
        histogram(2, 1, 16.0, &[(-3, 2), (4, 6), (9, 1)]),
    );
    // A coarser snapshot of the same stream: -3 and 4 are now -2 and 2.
    send(
        &mut f,
        NOW + 2,
        5,
        histogram(1, 2, 20.0, &[(-2, 2), (2, 6), (4, 3)]),
    );
    send(&mut f, NOW + 3, 9, histogram(1, 0, 2.0, &[(0, 1)]));
    let key = f.only("a", false, "h");
    let kinds: Vec<_> = f.counted(key).iter().map(|point| point.0).collect();
    use PointKind::*;
    assert_eq!(kinds, [Start, Increase, Increase, Reset]);
    assert_eq!(runs(&f.ring, key, 0), [(-3, 2), (4, 5)]);
    assert_eq!(runs(&f.ring, key, 1), [(4, 1), (9, 1)]);
    assert_eq!(runs(&f.ring, key, 2), [(4, 2)]);
    assert_eq!(runs(&f.ring, key, 3), [(0, 1)]);
    let summary = f.ring.point_histogram(key, 2).unwrap();
    assert_eq!((summary.zero_count, summary.count), (1, 3));
    assert_eq!(summary.sum.get(), 4.0);
    assert_eq!(f.total(key), 8 + 2 + 3 + 1);
}

#[test]
fn folded_histograms_add_up_bucket_by_bucket() {
    let mut f = Fixture::new(narrow(8, 8, 1));
    f.delta("a/first", "n", 1);
    let mut random = fuzz::Rng::new(3);
    let mut model: HashMap<i32, u64> = HashMap::new();
    let mut zeros = 0;
    for _ in 0..200 {
        // 200 distinct indexes don't fit in 160 runs, so the scale has to go down.
        let mut offsets: Vec<i32> = (0..5).map(|_| random.below(2000) as i32 - 1000).collect();
        offsets.sort();
        offsets.dedup();
        let made: Vec<(i32, u64)> = offsets
            .into_iter()
            .map(|offset| (offset, 1 + random.below(9)))
            .collect();
        for (offset, count) in &made {
            *model.entry(*offset).or_default() += count;
        }
        zeros += 1;
        let value = SampleValue::Histogram(histogram(8, 1, 0.5, &made));
        assert_eq!(f.send(NOW, "a/more", "h", &[], DELTA, value).folded, 1);
    }
    let key = f.only("a", true, "h");
    assert_eq!(f.ring.series_point_count(key), Some(1));
    let summary = f.ring.point_histogram(key, 0).unwrap();
    assert!(summary.scale < 8);
    let mut coarse: HashMap<i32, u64> = HashMap::new();
    for (offset, count) in model {
        *coarse
            .entry(offset.div_euclid(1 << (8 - summary.scale)))
            .or_default() += count;
    }
    let mut expected: Vec<_> = coarse.into_iter().collect();
    expected.sort();
    assert_eq!(runs(&f.ring, key, 0), expected);
    assert_eq!(summary.zero_count, zeros);
    assert_eq!(summary.sum.get(), 100.0);
}

#[test]
fn a_rounded_zero_threshold_does_not_reset_a_cumulative_histogram() {
    // A v2 emitter using exp(-27 * ln(2) / 2) can round below the
    // upper edge of bucket -28, even though it has folded that bucket.
    let edge = f64::from_bits(0x3f16_a09e_667f_3bcb);
    for (scale, threshold) in [(1, edge), (0, f64::from_bits(1))] {
        let mut f = Fixture::new(wide());
        // The exact scale-1 edge is just above the rounded threshold.
        // Observing it gives the previous snapshot a populated pair of bounds.
        let sample = if scale == 1 {
            threshold.next_up()
        } else {
            threshold
        };
        let mut old = ExpHistogram::new(Scale::new(scale).unwrap(), BucketLimit::new(1).unwrap());
        old.observe(finite(sample), 3).unwrap();
        let new = with_threshold(scale, threshold, 4, 3.0 * sample, &[]);
        for value in [old, new] {
            assert_eq!(
                f.send(NOW, "a", "h", &[], since(1), SampleValue::Histogram(value))
                    .stored,
                1
            );
        }
        let key = f.only("a", false, "h");
        assert_eq!(f.ring.point_kind(key, 1), Some(PointKind::Increase));
        let increase = f.ring.point_histogram(key, 1).unwrap();
        assert_eq!((increase.count, increase.zero_count), (1, 1));
    }
}

#[test]
fn a_new_histogram_start_is_counted_before_subtracting_equal_counts() {
    let mut f = Fixture::new(wide());
    let send = |f: &mut Fixture, at, start, sum| {
        f.send(
            at,
            "a",
            "h",
            &[],
            since(start),
            SampleValue::Histogram(histogram(0, 0, sum, &[(0, 1)])),
        )
    };
    send(&mut f, NOW, 1, 1.5);
    send(&mut f, NOW + 1, 2, 1.7);

    let key = f.only("a", false, "h");
    let kinds: Vec<_> = f.counted(key).iter().map(|point| point.0).collect();
    assert_eq!(kinds, [PointKind::Start, PointKind::Reset]);
    assert_eq!(f.total(key), 2);
}

#[test]
fn a_wider_zero_bucket_takes_the_buckets_below_it() {
    let mut f = Fixture::new(LimitsConfig {
        max_overflow_names: 4,
        max_label_values: 4,
        overflow_step_ms: 1000,
        ..narrow(8, 8, 1)
    });
    f.delta("a/first", "n", 1);
    let fine = histogram(0, 1, 1.0, &[(-4, 2), (-1, 3), (3, 4)]);
    // A threshold of 1 lies at the top of bucket -1, which holds up to 1.
    let zeros = with_threshold(0, 1.0, 5, 1.0, &[]);
    for value in [fine, zeros] {
        f.send(NOW, "a/x", "h", &[], DELTA, SampleValue::Histogram(value));
    }
    let key = f.only("a", true, "h");
    let summary = f.ring.point_histogram(key, 0).unwrap();
    assert_eq!(summary.count, 15);
    assert_eq!(
        (summary.zero_count, runs(&f.ring, key, 0)),
        (11, vec![(3, 4)])
    );
    // The same holds between two snapshots of a cumulative stream.
    let snapshots = [
        histogram(0, 1, 1.0, &[(-1, 3), (3, 4)]),
        with_threshold(0, 1.0, 6, 2.0, &[(3, 5)]),
    ];
    let mut f = Fixture::new(wide());
    for value in snapshots {
        let value = SampleValue::Histogram(value);
        assert_eq!(f.send(NOW, "a", "h", &[], since(1), value).stored, 1);
    }
    let key = f.only("a", false, "h");
    assert_eq!(f.ring.point_kind(key, 1), Some(PointKind::Increase));
    assert_eq!(f.ring.point_histogram(key, 1).unwrap().zero_count, 2);
    assert_eq!(runs(&f.ring, key, 1), [(3, 1)]);
}

#[test]
fn a_series_tells_until_when_it_lacks_samples() {
    let mut f = Fixture::new(LimitsConfig {
        max_points_per_series: 2,
        idle_ttl_ms: 2_000_000,
        ..wide()
    });
    let send = |f: &mut Fixture, at| f.send(at, "a", "n", &[], DELTA, integer(1)).stored;
    assert_eq!(send(&mut f, NOW + 5) + send(&mut f, NOW + 2), 2);
    let key = f.only("a", false, "n");
    assert_eq!(f.ring.series_evicted_ms(key), None);
    // The latest time stays, whatever goes after it.
    for _ in 0..2 {
        send(&mut f, NOW + 9);
        assert_eq!(f.ring.series_evicted_ms(key), Some(NOW + 5));
    }
    // A point that is too old for the window isn't missing.
    f.ring.advance_clock(clock(NOW + 900_010));
    send(&mut f, NOW + 900_010);
    assert_eq!(f.ring.series_evicted_ms(key), Some(NOW + 5));
}

fn event(seq: u64, scope: &str) -> Event {
    let mut event = Event::new(seq, NOW, scope, "joined", labels(&[("region", "us")])).unwrap();
    event.push_field("viewer", "7").unwrap();
    event
}

#[test]
fn events_are_whole_deduplicated_and_bounded_by_scope() {
    let mut f = Fixture::new(LimitsConfig {
        max_events: 4,
        max_events_per_scope: 2,
        ..wide()
    });
    f.source = root(1, labels(&[("node", "n1")]));
    for (seq, scope) in [(1, "a"), (1, "a"), (2, "a"), (3, "b"), (4, "a")] {
        f.event(event(seq, scope));
    }
    let stats = f.ring.stats();
    assert_eq!((stats.duplicate_events, stats.evicted_events), (1, 1));
    let keys = f.event_keys();
    let seqs: Vec<_> = keys
        .iter()
        .map(|key| f.ring.event_seq(*key).unwrap())
        .collect();
    // The scope's own oldest one went, and not that of the other scope.
    assert_eq!(seqs, [2, 3, 4]);
    assert_eq!(f.ring.event_scope(keys[1]), Some("b"));
    assert_eq!(f.ring.event_kind(keys[1]), Some("joined"));
    assert_eq!(f.ring.event_label_value(keys[1], 0), Some("n1"));
    assert_eq!(f.ring.event_label_key(keys[1], 1), Some("region"));
    assert_eq!(f.ring.event_field_value(keys[1], 0), Some("7"));
    assert_eq!(f.ring.event_run_id(keys[1]), Some(1));
    // A full table takes the oldest of all for a scope that has none.
    for (seq, scope) in [(5, "c"), (6, "d")] {
        assert_eq!(f.event(event(seq, scope)).events_stored, 1);
    }
    assert_eq!(f.ring.event_count(), 4);
    assert_eq!(f.ring.event_seq(keys[0]), None);
    // The number of an event only counts for its own scope.
    assert_eq!(f.event(event(6, "c")).events_stored, 1);
    assert_eq!(f.event(event(6, "c")).events_stored, 0);
    f.ring.advance_clock(clock(NOW + 900_001));
    f.ring.sweep(clock(NOW + 900_001)).unwrap();
    assert_eq!((f.ring.event_count(), f.ring.prefix_count()), (0, 1));
}

#[test]
fn an_event_that_evicts_its_own_child_keeps_its_prefix() {
    let mut f = Fixture::new(LimitsConfig {
        max_events: 1,
        max_events_per_scope: 1,
        ..wide()
    });
    for (seq, scope) in [(1, "a/b"), (2, "a"), (3, "a/b/c"), (4, "a/b")] {
        assert_eq!(f.event(event(seq, scope)).events_stored, 1);
        assert_eq!(
            f.ring.prefix_count() as usize,
            2 + scope.matches('/').count()
        );
    }
}

/// Random hostile traffic against small limits. The totals, the counts and the allocator are the oracles.
#[test]
fn no_traffic_breaks_a_bound_or_loses_a_delta() {
    for seed in 1..=24u64 {
        let mut random = fuzz::Rng::new(seed);
        let limits = LimitsConfig {
            max_prefixes: 24,
            max_points_per_series: 1 + random.below(40) as u32,
            max_overflow_names: 5,
            max_label_values: 3,
            max_detail_series: 20,
            max_prefix_detail: 8,
            max_symbols: 128,
            max_events: 16,
            max_events_per_scope: 5,
            max_emitters: 4,
            window_ms: 30_000,
            idle_ttl_ms: 60_000,
            max_future_ms: 1000,
            max_deltas: 64,
            ..LimitsConfig::new(1_200_000, 24, 4, 3)
        };
        let before = alloc::live();
        let mut f = Fixture::new(limits);
        let empty = f.ring.memory_bytes();
        let mut accepted: HashMap<(String, String), u64> = HashMap::new();
        // What the model itself takes of the heap that is counted here.
        let mut own = 0;
        let mut dropped = 0;
        for _ in 0..1500 {
            let depth = 1 + random.below(4);
            let scope: Vec<String> = (0..depth)
                .map(|_| format!("s{}", random.below(5)))
                .collect();
            let scope = scope.join("/");
            let name = format!("n{}", random.below(3));
            let user = random.below(12).to_string();
            let pairs = [("user", user.as_str()), ("zone", "z")];
            let pairs = &pairs[..random.below(3) as usize];
            let at = f.now - random.below(3000);
            let value = random.below(1000);
            f.now += random.below(20);
            match random.below(8) {
                0..=3 => {
                    let report = f.send(at, &scope, &name, pairs, DELTA, integer(value));
                    dropped += report.dropped() as u64;
                    if report.stored + report.folded == 1 {
                        let unmodeled = alloc::live();
                        *accepted.entry((scope.clone(), name.clone())).or_default() += value;
                        own += alloc::live() - unmodeled;
                    }
                }
                4 => {
                    dropped += f
                        .send(at, &scope, "c", pairs, since(1), integer(value))
                        .dropped() as u64
                }
                5 => {
                    let mut offsets: Vec<i32> = (0..random.below(60))
                        .map(|_| random.below(1 << 31) as i32 - (1 << 30))
                        .collect();
                    offsets.sort();
                    offsets.dedup();
                    let made: Vec<_> = offsets.into_iter().map(|offset| (offset, 1)).collect();
                    let value = SampleValue::Histogram(histogram(20, 0, made.len() as f64, &made));
                    let temporality = if random.below(2) == 0 {
                        DELTA
                    } else {
                        since(1)
                    };
                    let name = if temporality == DELTA { "h" } else { "hc" };
                    dropped += f
                        .send(at, &scope, name, pairs, temporality, value)
                        .dropped() as u64;
                }
                6 => {
                    let end = SampleValue::EndOfSeries;
                    dropped += f.send(at, &scope, "c", pairs, since(1), end).dropped() as u64;
                }
                _ => {
                    let seq = random.below(4000);
                    f.event(Event::new(seq, at, &scope, "e", labels(pairs)).unwrap());
                }
            }
            assert!(f.ring.memory_bytes() <= limits.max_bytes);
            // The budget has at least what the heap does.
            assert!(alloc::live() - before - own <= f.ring.memory_bytes() as i64);
            assert!(f.ring.series_count() <= 24 + 24 * 3 + 20);
            assert!(f.ring.prefix_count() <= 24);
        }
        let stats = f.ring.stats();
        assert!(stats.folded > 0);
        let counted = stats.cardinality_dropped
            + stats.late_dropped
            + stats.future_dropped
            + stats.kind_dropped
            + stats.range_dropped
            + stats.bytes_dropped
            + stats.unmatched_ends;
        assert_eq!(counted, dropped);
        // Ended cumulative series may have gone, but no Delta one did, so each depth has all that was accepted.
        for name in ["n0", "n1", "n2"] {
            for prefix in ["", "s0", "s1", "s1/s2", "s4/s0/s1"] {
                let sum: u64 = accepted
                    .iter()
                    .filter(|((scope, of), _)| {
                        of == name
                            && (prefix.is_empty()
                                || scope == prefix
                                || scope.starts_with(&format!("{prefix}/")))
                    })
                    .map(|(_, value)| value)
                    .sum();
                // What a shorter prefix folded isn't below a longer one, which can only miss some of it.
                let total = f.below(prefix, name).unwrap();
                if prefix.is_empty() {
                    assert_eq!(total, sum, "seed {seed} {name}");
                } else {
                    assert!(total <= sum, "seed {seed} {prefix} {name}");
                }
            }
        }
        // Nothing stays charged once everything went.
        f.ring.sweep(clock(f.now + 100_000)).unwrap();
        assert_eq!((f.ring.series_count(), f.ring.prefix_count()), (0, 1));
        assert_eq!(f.ring.memory_bytes(), empty);
    }
}

/// Limits that leave this many bytes beside the tables.
fn tight(spare: u64, max_series: u32) -> LimitsConfig {
    let with = |max_bytes| LimitsConfig {
        max_prefixes: 4,
        max_tenants: 3,
        max_overflow_names: 1,
        max_label_values: 1,
        max_detail_series: 0,
        max_prefix_detail: 0,
        max_symbols: 64,
        max_events: 64,
        max_events_per_scope: 64,
        max_emitters: 1,
        ..LimitsConfig::new(max_bytes, max_series, max_series.min(8), 8)
    };
    let tables = Fixture::new(with(64_000_000)).ring.memory_bytes();
    with(tables + spare)
}

#[test]
fn a_cumulative_histogram_goes_on_without_free_bytes() {
    let mut f = Fixture::new(tight(30_000, 2));
    for round in 1..=200u64 {
        let runs: Vec<_> = (0..100).map(|at| (at * 2, round)).collect();
        let value = SampleValue::Histogram(histogram(3, 0, round as f64, &runs));
        let report = f.send(NOW + round, "a", "h", &[], since(1), value);
        assert_eq!(report.stored, 1, "round {round}");
    }
    let stats = f.ring.stats();
    assert!(stats.evicted_points > 0);
    assert_eq!((stats.bytes_dropped, stats.resets), (0, 0));
    let key = f.only("a", false, "h");
    let newest = f.ring.series_point_count(key).unwrap() - 1;
    assert_eq!(f.ring.point_histogram(key, newest).unwrap().count, 100);
}

#[test]
fn a_busy_series_leaves_room_for_new_ones() {
    let mut f = Fixture::new(tight(40_000, 4));
    for at in 0..3000 {
        f.now = NOW + at;
        assert_eq!(f.delta("a", "busy", 1).stored, 1);
    }
    assert!(f.ring.stats().evicted_points > 0);
    assert_eq!(f.delta("b", "new", 1).stored, 1);
    assert_eq!(f.event(event(1, "b")).events_stored, 1);
}

#[test]
fn pins_do_not_let_point_growth_spend_the_reserve_for_new_series() {
    // While growing from four points to eight both buffers are charged.
    // Leave exactly their combined cost, including the scope.
    let mut sizing = Fixture::new(tight(40_000, 2));
    let fixed = sizing.ring.memory_bytes();
    for _ in 0..4 {
        sizing.delta("a", "busy", 1);
    }
    let first = sizing.ring.memory_bytes();
    sizing.delta("a", "busy", 1);
    let growth = sizing.ring.memory_bytes() - first;
    assert!(growth > 0);
    let mut f = Fixture::new(LimitsConfig {
        keep_unflushed: true,
        ..tight(first - fixed + 2 * growth, 2)
    });
    for _ in 0..4 {
        f.delta("a", "busy", 1);
    }
    let fifth = one(5, NOW, "a", "busy", 1);
    assert_eq!(
        f.ingest(NOW, &fifth),
        IngestOutcome::Backpressure(BackpressureReason::Unflushed)
    );
    let other = one(6, NOW, "b", "new", 1);
    assert_eq!(committed(f.ingest(NOW, &other)).stored, 1);
    let seal = f.ring.seal();
    f.ring.mark_flushed(seal).unwrap();
    assert_eq!(committed(f.ingest(NOW, &fifth)).stored, 1);
}

#[test]
fn an_event_that_cant_fit_evicts_nothing() {
    let mut f = Fixture::new(tight(12_000, 1));
    for seq in 1..=3 {
        assert_eq!(f.event(event(seq, "a")).events_stored, 1);
    }
    let mut huge = event(4, "a");
    for at in 0..60 {
        huge.push_field(&format!("field{at}"), &"x".repeat(250))
            .unwrap();
    }
    assert_eq!(f.event(huge).dropped_events_limit, 1);
    assert_eq!(
        (f.ring.event_count(), f.ring.stats().evicted_events),
        (3, 0)
    );
}

#[test]
fn an_ended_series_stays_if_its_slot_is_no_help() {
    let mut f = Fixture::new(narrow(2, 8, 1));
    f.send(NOW, "a/x", "old", &[], since(1), integer(1));
    f.send(NOW, "a/x", "old", &[], since(1), SampleValue::EndOfSeries);
    f.delta("a/x", "n", 1);
    // The table is full, but it is the children of the prefix that refuse this scope.
    assert_eq!(f.delta("a/y", "n", 1).folded, 1);
    assert_eq!(f.total(f.only("a/x", false, "old")), 1);
}

#[test]
fn overflow_gives_up_the_widest_label_first() {
    let mut f = Fixture::new(narrow(8, 8, 1));
    f.source = root(1, labels(&[("node", "n1")]));
    f.delta("a/first", "n", 1);
    let mut expected: HashMap<(String, String), u64> = HashMap::new();
    for user in 0..600u64 {
        let region = format!("r{}", user % 3);
        let pop = format!("p{}", user % 4);
        let user = user.to_string();
        let pairs = [
            ("pop", pop.as_str()),
            ("region", region.as_str()),
            ("user", user.as_str()),
        ];
        let report = f.send(NOW, "a/second", "n", &pairs, DELTA, integer(1));
        assert_eq!(report.folded, 1);
        *expected.entry((pop, region)).or_default() += 1;
    }
    let mut seen: HashMap<(String, String), u64> = HashMap::new();
    for key in f.find("a", true, "n") {
        let pairs = f.label_pairs(key);
        assert_eq!(pairs[0].1, "n1");
        *seen
            .entry((pairs[1].1.clone(), pairs[2].1.clone()))
            .or_default() += f.total(key);
    }
    assert_eq!(seen, expected);
}

#[test]
fn many_label_sets_leave_room_for_other_names() {
    let mut f = Fixture::new(narrow(8, 8, 1));
    f.delta("a/first", "n", 1);
    for value in 0..400u64 {
        let (one, two) = ((value % 20).to_string(), (value / 20).to_string());
        let pairs = [("one", one.as_str()), ("two", two.as_str())];
        f.send(NOW, "a/second", "n0", &pairs, DELTA, integer(1));
    }
    for name in 1..16 {
        let name = format!("n{name}");
        for region in ["eu", "us"] {
            let pairs = [("region", region)];
            let report = f.send(NOW, "a/second", &name, &pairs, DELTA, integer(1));
            assert_eq!(report.folded, 1, "{name}");
        }
        assert_eq!(f.below("a", &name), Some(2));
    }
    assert_eq!(f.below("a", "n0"), Some(400));
    // The names are used up, which is counted.
    assert_eq!(f.delta("a/second", "n16", 1).dropped(), 1);
    assert_eq!(f.ring.stats().cardinality_dropped, 1);
}

#[test]
fn folded_children_may_differ_in_kind() {
    let mut f = Fixture::new(narrow(8, 8, 1));
    f.delta("a/first", "x", 1);
    f.delta("a/second", "n", 3);
    let float = SampleValue::Counter(CounterValue::Float(NonNegativeFinite::new(0.5).unwrap()));
    assert_eq!(f.send(NOW, "a/third", "n", &[], DELTA, float).folded, 1);
    assert_eq!(f.delta("a/second", "n", 4).folded, 1);
    let mut totals: Vec<_> = f
        .find("a", true, "n")
        .into_iter()
        .map(|key| match f.ring.series_total(key).unwrap() {
            CounterValue::Integer(total) => total as f64,
            CounterValue::Float(total) => total.get(),
        })
        .collect();
    totals.sort_by(f64::total_cmp);
    assert_eq!(totals, [0.5, 7.0]);
}

/// Nine metrics from ten nodes, each with several values of two peer labels, at one prefix that is over its limit.
fn send_nodes(f: &mut Fixture, scope: &str, expected: &mut HashMap<(String, String, String), u64>) {
    for round in 0..20u64 {
        for node in 0..10u64 {
            let region = format!("r{}", node % 3);
            let name = format!("n{node}");
            f.source = root(node, labels(&[("node", &name), ("region", &region)]));
            for metric in 0..9u64 {
                let status = format!("{}", 200 + round % 5);
                let user = format!("u{}", round * 90 + node * 9 + metric);
                let pairs = [
                    ("region", "forged"),
                    ("status", status.as_str()),
                    ("user", user.as_str()),
                ];
                let (value, metric) = (1 + round * node + metric, format!("m{metric}"));
                let report = f.send(NOW, scope, &metric, &pairs, DELTA, integer(value));
                assert_eq!(report.folded, 1);
                *expected
                    .entry((metric, name.clone(), region.clone()))
                    .or_default() += value;
            }
        }
    }
}

/// The totals of the overflow at a prefix by metric, node and region, which are empty if they were given up.
fn by_node(f: &Fixture, prefix: &str) -> HashMap<(String, String, String), u64> {
    let mut seen = HashMap::new();
    for metric in 0..9 {
        let metric = format!("m{metric}");
        for key in f.find(prefix, true, &metric) {
            let pairs: HashMap<_, _> = f.label_pairs(key).into_iter().collect();
            let label = |key: &str| pairs.get(key).cloned().unwrap_or_default();
            *seen
                .entry((metric.clone(), label("node"), label("region")))
                .or_default() += f.total(key);
        }
    }
    seen
}

#[test]
fn many_metrics_and_nodes_keep_their_verified_labels() {
    let mut f = Fixture::new(narrow(8, 8, 1));
    f.delta("a/first", "n", 1);
    let mut expected = HashMap::new();
    send_nodes(&mut f, "a/second", &mut expected);
    assert_eq!(expected.len(), 90);
    assert_eq!(by_node(&f, "a"), expected);
    for metric in 0..9 {
        let metric = format!("m{metric}");
        let sum = expected
            .iter()
            .filter(|((name, _, _), _)| *name == metric)
            .map(|(_, value)| value)
            .sum();
        assert_eq!(f.below("a", &metric), Some(sum), "{metric}");
    }
}

#[test]
fn a_used_up_pool_costs_only_labels_until_it_is_free() {
    let limits = LimitsConfig {
        max_detail_series: 100,
        max_prefix_detail: 60,
        idle_ttl_ms: 10_000,
        ..narrow(8, 8, 1)
    };
    let mut f = Fixture::new(limits);
    f.delta("a/b/first", "n", 1);
    let detail = |f: &Fixture, prefix: &str| {
        let seen = by_node(f, prefix);
        seen.keys().filter(|(_, node, _)| !node.is_empty()).count()
    };
    // The scope of one prefix can't have more than its cap, and that of the other gets what is left of the pool.
    let mut first = HashMap::new();
    send_nodes(&mut f, "a/b/second", &mut first);
    let mut second = HashMap::new();
    send_nodes(&mut f, "a/c", &mut second);
    let kept = [detail(&f, "a/b"), detail(&f, "a")];
    assert!(kept[0] > 0 && kept[0] <= 60, "{kept:?}");
    assert!(kept[1] > 0 && kept[1] <= 40, "{kept:?}");
    // What has no slot at its prefix goes to the reserved catch-all of the tenant, so its total has all of both.
    for metric in 0..9 {
        let metric = format!("m{metric}");
        let of = |totals: &HashMap<(String, String, String), u64>| -> u64 {
            let named = totals.iter().filter(|((name, _, _), _)| *name == metric);
            named.map(|(_, value)| value).sum()
        };
        assert!(of(&by_node(&f, "a/b")) <= of(&first));
        assert_eq!(f.below("a", &metric), Some(of(&first) + of(&second)));
    }
    // Once the first prefix is idle, its slots are for the others.
    f.now += 6_000;
    f.delta("a/b/first", "n", 1);
    let mut again = HashMap::new();
    send_nodes(&mut f, "a/c", &mut again);
    f.now += 6_000;
    f.delta("a/b/first", "n", 1);
    assert_eq!(detail(&f, "a/b"), 0);
    send_nodes(&mut f, "a/c", &mut again);
    assert!(detail(&f, "a") > kept[1]);
}

#[test]
fn without_free_bytes_only_the_labels_go() {
    let detailed = |max_bytes| LimitsConfig {
        max_detail_series: 8,
        max_prefix_detail: 8,
        ..LimitsConfig::new(max_bytes, 8, 8, 8)
    };
    let tables = Fixture::new(detailed(64_000_000)).ring.memory_bytes();
    let mut f = Fixture::new(detailed(tables));
    f.source = root(1, labels(&[("node", "n1")]));
    // There is no room for a prefix or for label detail, but the catch-all of all scopes is reserved.
    for value in [1, 2] {
        assert_eq!(f.delta("a/b", "n", value).folded, 1);
    }
    let key = f.only("", true, "n");
    let catch_all = SeriesClass::Overflow(OverflowClass::CatchAll);
    assert_eq!(f.ring.series_class(key), Some(catch_all));
    assert_eq!(f.label_pairs(key), []);
    assert_eq!((f.total(key), f.ring.memory_bytes()), (3, tables));
}

#[test]
fn limits_say_what_they_default_to() {
    let limits = narrow(16_384, 8, 8);
    assert_eq!(limits.max_prefixes, 16_384 / 4 + 8);
    assert_eq!(
        (limits.max_detail_series, limits.max_prefix_detail),
        (4096, 256)
    );
    assert_eq!(narrow(8, 8, 8).max_detail_series, 1024);
    // One prefix can't have more than there is.
    let refusal = |config| Limits::new(config).err();
    let none = LimitsConfig {
        max_series: 0,
        ..limits
    };
    assert_eq!(refusal(none), Some(LimitsError::Zero));
    assert_eq!(
        refusal(LimitsConfig {
            max_symbols: 15,
            ..limits
        }),
        Some(LimitsError::Zero)
    );
    assert_eq!(
        refusal(LimitsConfig {
            max_symbols: 16,
            ..limits
        }),
        None
    );
    let detail = LimitsConfig {
        max_detail_series: 10,
        max_prefix_detail: 11,
        ..limits
    };
    assert_eq!(
        refusal(detail),
        Some(LimitsError::PrefixDetailExceedsDetailSeries)
    );
    let scope = LimitsConfig {
        max_series_per_scope: 16_385,
        ..limits
    };
    assert_eq!(
        refusal(scope),
        Some(LimitsError::SeriesPerScopeExceedsSeries)
    );
    let events = LimitsConfig {
        max_events: 3,
        max_events_per_scope: 4,
        ..limits
    };
    assert_eq!(
        refusal(events),
        Some(LimitsError::EventsPerScopeExceedsEvents)
    );
    let tenants = LimitsConfig {
        max_tenants: 8,
        max_prefixes: 8,
        ..limits
    };
    assert_eq!(refusal(tenants), Some(LimitsError::TenantsExceedPrefixes));
    let slots = LimitsConfig {
        max_series: u32::MAX,
        ..limits
    };
    assert_eq!(refusal(slots), Some(LimitsError::TooManySlots));
    assert_eq!(refusal(limits), None);
}

/// All series, points and events of a ring.
fn dump(ring: &HotRing) -> String {
    let counter = |value| match value {
        Some(CounterValue::Integer(value)) => value.to_string(),
        Some(CounterValue::Float(value)) => format!("f{}", value.get().to_bits()),
        None => "none".into(),
    };
    let mut text = String::new();
    let series = std::iter::successors(ring.next_series(None), |key| ring.next_series(Some(*key)));
    for key in series {
        text += &format!(
            "{} {} {} {}",
            ring.series_scope(key).unwrap(),
            ring.series_name(key).unwrap(),
            ring.series_class(key).unwrap() != SeriesClass::Exact,
            counter(ring.series_total(key)),
        );
        for at in 0..ring.series_label_count(key).unwrap() {
            let key_text = ring.series_label_key(key, at).unwrap();
            text += &match ring.series_label_folded(key, at).unwrap() {
                true => format!(" {key_text}*"),
                false => format!(" {key_text}={}", ring.series_label_value(key, at).unwrap()),
            };
        }
        for at in 0..ring.series_point_count(key).unwrap() {
            text += &format!(
                " {:?}@{}:{}",
                ring.point_kind(key, at).unwrap(),
                ring.point_timestamp_ms(key, at).unwrap(),
                counter(ring.point_counter(key, at)),
            );
        }
        text += ";";
    }
    let events = std::iter::successors(ring.oldest_event(), |key| ring.newer_event(*key));
    for key in events {
        text += &format!(
            "{} {} {} {};",
            ring.event_seq(key).unwrap(),
            ring.event_scope(key).unwrap(),
            ring.event_kind(key).unwrap(),
            ring.event_field_count(key).unwrap(),
        );
    }
    text
}

fn outcome_text(outcome: &IngestOutcome) -> String {
    match outcome {
        IngestOutcome::Committed(it) => format!(
            "Committed {} {} {} {} {};",
            it.stored,
            it.folded,
            it.dropped(),
            it.events_stored,
            it.dropped_events(),
        ),
        other => format!("{other:?};"),
    }
}

/// The frame that `metrics_wire` writes for one of each kind of sample and an event.
fn golden() -> Vec<u8> {
    let text = include_str!("metrics_wire.hex").trim();
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

const GOLDEN_NOW: u64 = 110;
const GOLDEN_SAMPLES: u32 = 7;

fn small_ring() -> Option<HotRing> {
    let config = LimitsConfig {
        max_prefixes: 16,
        max_points_per_series: 8,
        max_overflow_names: 8,
        max_label_values: 2,
        max_detail_series: 4,
        max_prefix_detail: 2,
        max_symbols: 128,
        max_events: 4,
        max_events_per_scope: 2,
        max_emitters: 2,
        max_deltas: 64,
        ..LimitsConfig::new(16_000_000, 8, 4, 2)
    };
    let seed = new_seed(1, 2).unwrap();
    HotRing::new(Limits::new(config).unwrap(), seed, clock(GOLDEN_NOW)).ok()
}

#[test]
fn a_batch_that_the_heap_refuses_changes_nothing_and_can_come_again() {
    alloc::sweep(
        "HotRing::new",
        || (),
        || (),
        |_, _| small_ring().ok_or(()),
        |_| true,
        |_, ring| ring.map(|it| it.memory_bytes()),
    );

    let batch = |id| {
        let mut batch = Batch::decode(&golden()).unwrap();
        // These fold into the overflow, whose labels are given up step by step.
        for scope in ["tenant/one", "tenant/two", "tenant/three"] {
            let peer = labels(&[("region", scope), ("user", "u")]);
            let sample = MetricSample::new(100, scope, "folded", peer, DELTA, integer(id));
            batch.push_sample(sample.unwrap()).unwrap();
        }
        batch
    };
    let samples = GOLDEN_SAMPLES + 3;
    let source = root(1, labels(&[("node", "n1")]));
    let empty = small_ring().unwrap().memory_bytes();
    let clean = {
        let (mut ring, batch) = (small_ring().unwrap(), batch(1));
        let before = alloc::allocations();
        let summary = committed(ring.ingest(clock(GOLDEN_NOW), &source, &batch));
        let count = alloc::allocations() - before;
        // The golden frame ends a series that the ring has never seen.
        assert_eq!((summary.dropped(), summary.unmatched_ends), (1, 1));
        assert_eq!(summary.stored + summary.folded + 1, samples);
        assert_eq!((summary.events_stored, summary.dropped_events()), (1, 0));
        (count, dump(&ring), summary, ring.memory_bytes())
    };
    assert!(clean.0 > 10);
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        for after in 0..clean.0 {
            let _step = alloc::Step::new("HotRing::ingest", "refused allocation", after);
            alloc::leaks_nothing(|| {
                let batch = batch(1);
                let start = alloc::live();
                let mut ring = small_ring().unwrap();
                let before = alloc::live();
                let stats = ring.stats();
                let (outcome, refused) = alloc::refuse(after, refusal, || {
                    ring.ingest(clock(GOLDEN_NOW), &source, &batch)
                });
                assert!(refused > 0);
                let failed = IngestOutcome::Backpressure(BackpressureReason::AllocationFailed);
                assert_eq!(outcome, failed);
                assert_eq!((dump(&ring), ring.memory_bytes()), (String::new(), empty));
                assert_eq!((ring.prefix_count(), ring.event_count()), (1, 0));
                assert!(ring.next_delta().is_none() && !ring.is_lagged());
                assert_eq!(
                    ring.stats(),
                    Stats {
                        backpressure_batches: 1,
                        ..stats
                    }
                );
                // Lazy slabs may keep backing capacity already reserved in `empty`,
                // but a refused batch must stay within `empty` and never leak.
                let after_fail = alloc::live();
                assert!(after_fail >= before && after_fail - start <= empty as i64);
                let (again, _) = alloc::refuse(0, alloc::Refusal::Onward, || {
                    ring.ingest(clock(GOLDEN_NOW), &source, &batch)
                });
                assert_eq!(again, failed);
                assert_eq!(alloc::live(), after_fail);
                // The batch was never remembered, so it can come again, and does the same as if nothing had happened.
                let retry = ring.ingest(clock(GOLDEN_NOW), &source, &batch);
                assert_eq!(retry, IngestOutcome::Committed(clean.2));
                assert_eq!(
                    (dump(&ring), ring.memory_bytes()),
                    (clean.1.clone(), clean.3)
                );
                assert!(alloc::live() - start <= ring.memory_bytes() as i64);
                // The ring goes on, and nothing stays charged once everything went.
                let mut next = Batch::new(RunId::new(1).unwrap(), 1000);
                let sample =
                    MetricSample::new(120, "next", "n", Labels::empty(), DELTA, integer(1));
                next.push_sample(sample.unwrap()).unwrap();
                let summary = committed(ring.ingest(clock(120), &source, &next));
                assert_eq!(summary.stored + summary.folded, 1);
                ring.advance_clock(clock(10_000_000));
                ring.sweep(clock(10_000_000)).unwrap();
                assert_eq!((ring.series_count(), ring.event_count()), (0, 0));
                assert_eq!((ring.prefix_count(), ring.memory_bytes()), (1, empty));
            });
        }
    }

    // A sweep has nothing to allocate, so it can't fail either.
    let mut ring = small_ring().unwrap();
    committed(ring.ingest(clock(GOLDEN_NOW), &source, &batch(1)));
    ring.advance_clock(clock(10_000_000));
    let (swept, refused) =
        alloc::refuse(0, alloc::Refusal::Onward, || ring.sweep(clock(10_000_000)));
    assert_eq!((swept, refused, ring.memory_bytes()), (Ok(()), 0, empty));
}

fn prefix_grant(scope: &str) -> Grant {
    Grant::parse(scope).expect("grant")
}

fn one(id: u64, at: u64, scope: &str, name: &str, value: u64) -> Batch {
    let mut batch = Batch::new(RunId::new(1).unwrap(), id);
    let sample = MetricSample::new(at, scope, name, Labels::empty(), DELTA, integer(value));
    batch.push_sample(sample.unwrap()).unwrap();
    batch
}

#[test]
fn one_sample_out_of_the_grant_refuses_the_whole_batch() {
    let mut f = Fixture::new(wide());
    let tenant = Source::new(
        7,
        prefix_grant("acme"),
        PrincipalRole::Tenant,
        Labels::empty(),
    );
    // The first of them is fine, and would be stored if each was looked at only when its turn comes.
    let foreign_sample = |scope| {
        let mut batch = one(1, NOW, "acme/a", "n", 5);
        let sample = MetricSample::new(NOW, scope, "n", Labels::empty(), DELTA, integer(9));
        batch.push_sample(sample.unwrap()).unwrap();
        batch
    };
    let foreign_event = {
        let mut batch = one(1, NOW, "acme/a", "n", 5);
        batch.push_event(event(1, "acme/a")).unwrap();
        batch.push_event(event(2, "other")).unwrap();
        batch
    };
    let bytes = f.ring.memory_bytes();
    for batch in [
        foreign_sample("other"),
        // A prefix of the text, but not of the scope.
        foreign_sample("acmes"),
        foreign_event,
    ] {
        // A jump of the clock is no way to learn whether a batch would be allowed.
        for now in [NOW, u64::MAX] {
            let refused = IngestOutcome::Unauthorized;
            assert_eq!(f.ring.ingest(clock(now), &tenant, &batch), refused);
        }
        assert_eq!(
            (dump(&f.ring), f.ring.memory_bytes()),
            (String::new(), bytes)
        );
    }
    assert_eq!(f.ring.stats().unauthorized_batches, 6);
    assert_eq!((f.ring.prefix_count(), f.ring.is_lagged()), (1, false));
    assert!(f.ring.next_delta().is_none());
    // The number of the batch wasn't used up.
    let allowed = one(1, NOW, "acme/a", "n", 5);
    let summary = committed(f.ring.ingest(clock(NOW), &tenant, &allowed));
    assert_eq!(summary.stored, 1);
    let again = f.ring.ingest(clock(NOW), &tenant, &foreign_sample("other"));
    assert_eq!(again, IngestOutcome::Unauthorized);
    assert_eq!(f.below("", "n"), Some(5));
}

#[test]
fn each_role_writes_only_its_own_names() {
    use PrincipalRole::*;
    let allowed = |role, scope: &str, name: &str, is_event: bool| {
        let mut f = Fixture::new(wide());
        let source = Source::new(1, Grant::root(), role, Labels::empty());
        let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
        if is_event {
            let event = Event::new(1, NOW, scope, name, Labels::empty()).unwrap();
            batch.push_event(event).unwrap();
        } else {
            batch = one(1, NOW, scope, name, 1);
        }
        match f.ring.ingest(clock(NOW), &source, &batch) {
            IngestOutcome::Committed(it) => it.stored + it.events_stored == 1,
            IngestOutcome::Unauthorized => false,
            other => panic!("{other:?}"),
        }
    };
    for is_event in [false, true] {
        for (role, scope, name, expected) in [
            (Tenant, "acme/live", "bytes", true),
            (Tenant, "acme/live", "moq.bytes", false),
            (Tenant, "acme/live", "moq", false),
            (Tenant, "acme/live", "moqs", true),
            (Tenant, ".self/node", "bytes", false),
            (Relay, "acme/live", "moq.bytes", true),
            (Relay, "acme/.hidden", "moq.bytes", true),
            (Relay, ".self/node", "moq.bytes", false),
            (System, ".self/node", "moq.bytes", true),
        ] {
            let got = allowed(role, scope, name, is_event);
            assert_eq!(got, expected, "{role:?} {scope} {name} {is_event}");
        }
    }
}

#[test]
fn a_jump_of_the_clock_changes_nothing_until_it_is_confirmed() {
    let mut f = Fixture::new(LimitsConfig {
        max_clock_jump_ms: 1000,
        ..wide()
    });
    f.delta("a", "n", 1);
    f.event(event(1, "a"));
    let before = (dump(&f.ring), f.ring.memory_bytes());
    let far = NOW + 10_000_000;
    let batch = one(9, far, "a", "n", 2);
    let jump = IngestOutcome::ClockJump {
        current_ms: NOW,
        received_ms: far,
    };
    assert_eq!(f.ingest(far, &batch), jump);
    let refused = f.ring.sweep(clock(far));
    assert!(
        matches!(refused, Err(RingError::ClockJump { current_ms: NOW, received_ms }) if received_ms == far)
    );
    assert_eq!((dump(&f.ring), f.ring.memory_bytes()), before);
    assert_eq!(f.ring.stats().clock_jumps, 2);
    // A step that is allowed works, and doesn't bring the far one any closer than it is.
    f.ring.sweep(clock(NOW + 1000)).unwrap();
    assert_eq!((f.ring.series_count(), f.ring.event_count()), (1, 1));
    assert!(f.ring.sweep(clock(NOW + 2001)).is_err());
    // A time in the past is not a jump, and never turns the clock back.
    f.ring.sweep(clock(0)).unwrap();
    f.ring.advance_clock(clock(far));
    f.ring.advance_clock(clock(5));
    assert!(is_committed(f.ingest(far, &batch)));
    assert_eq!((f.ring.series_count(), f.ring.event_count()), (1, 0));
    assert_eq!(f.below("", "n"), Some(2));
}

#[test]
fn a_ring_says_why_it_cant_be_made() {
    assert_eq!(
        metrics_ring::new_seed(0, 0).err(),
        Some(RingInitError::DegenerateSeed)
    );
    for (key0, key1) in [(0, 1), (1, 0)] {
        assert!(new_seed(key0, key1).is_ok());
    }
    let make = |max_bytes| {
        let limits = Limits::new(LimitsConfig {
            max_bytes,
            ..wide()
        })
        .unwrap();
        HotRing::new(limits, seed(), clock(NOW))
    };
    let Err(RingInitError::InsufficientMemoryBudget {
        required_bytes,
        max_bytes: 1000,
    }) = make(1000)
    else {
        panic!("a ring in 1000 bytes");
    };
    assert!(make(required_bytes - 1).is_err());
    let exact = make(required_bytes).unwrap();
    assert_eq!(exact.memory_bytes(), required_bytes);
    assert_ne!(exact.ring_epoch(), 0);
    // Cursors of the process before are of another epoch, as long as the seed or the start is.
    let limits = || Limits::new(wide()).unwrap();
    let epoch = |seed, now| {
        HotRing::new(limits(), seed, clock(now))
            .unwrap()
            .ring_epoch()
    };
    let fresh = || new_seed(5, 6).unwrap();
    assert_ne!(epoch(seed(), NOW), epoch(fresh(), NOW));
    assert_ne!(epoch(seed(), NOW), epoch(seed(), NOW + 1));
    assert_eq!(epoch(seed(), NOW), epoch(seed(), NOW));
}

#[test]
fn a_key_of_another_ring_finds_nothing() {
    let mut f = Fixture::new(wide());
    f.delta("a", "n", 1);
    f.event(event(1, "a"));
    let mut other = Fixture::new(wide());
    other.ring = {
        let limits = Limits::new(wide()).unwrap();
        HotRing::new(limits, new_seed(8, 9).unwrap(), clock(NOW)).unwrap()
    };
    other.delta("a", "n", 1);
    other.event(event(1, "a"));
    let (series, prefix, event) = (
        f.keys()[0],
        f.ring.find_prefix("a").unwrap(),
        f.event_keys()[0],
    );
    assert_eq!(f.ring.series_scope(series), Some("a"));
    assert_eq!(other.ring.series_scope(series), None);
    assert!(other.ring.next_series(Some(series)).is_none());
    assert_eq!(other.ring.prefix_scope(prefix), None);
    assert_eq!(other.ring.event_seq(event), None);
}

/// Two tenants with a ring that one of them would fill alone.
fn shared() -> Fixture {
    Fixture::new(LimitsConfig {
        max_prefixes: 16,
        max_tenants: 2,
        max_overflow_names: 4,
        max_detail_series: 16,
        max_prefix_detail: 12,
        max_symbols: 64,
        max_events: 32,
        max_events_per_scope: 8,
        ..LimitsConfig::new(16_000_000, 8, 8, 4)
    })
}

fn tenant(scope: &str, id: u64) -> Source {
    Source::new(
        id,
        prefix_grant(scope),
        PrincipalRole::Tenant,
        Labels::empty(),
    )
}

#[test]
fn a_noisy_tenant_takes_no_total_of_a_quiet_one() {
    let mut f = shared();
    let mut random = fuzz::Rng::new(11);
    f.source = tenant("quiet", 2);
    f.delta("quiet/a", "bytes", 1);
    // It takes every exact series, prefix, symbol and overflow slot that isn't reserved, and tries for more.
    f.source = tenant("noisy", 1);
    let mut accepted: HashMap<String, u64> = HashMap::new();
    let mut refused = 0;
    for round in 0..2000u64 {
        let scope = format!("noisy/{}/{}", random.below(9), random.below(9));
        let name = format!("n{}", random.below(40));
        let (user, long) = (
            round.to_string(),
            "x".repeat(1 + random.below(255) as usize),
        );
        let pairs = [("long", long.as_str()), ("user", user.as_str())];
        let summary = f.send(NOW, &scope, &name, &pairs, DELTA, integer(1));
        match summary.dropped() {
            0 => *accepted.entry(name).or_default() += 1,
            _ => refused += 1,
        }
    }
    assert!(refused > 0 && !accepted.is_empty());
    for (name, sum) in &accepted {
        assert_eq!(f.below("noisy", name), Some(*sum), "{name}");
    }
    // The names that the quiet one has reserved are all still there for it.
    f.source = tenant("quiet", 2);
    let mut folded = 0;
    for round in 1..=50u64 {
        for name in ["bytes", "late", "later", "latest"] {
            let scope = format!("quiet/{round}/deep");
            let summary = f.delta(&scope, name, round);
            assert_eq!(summary.dropped(), 0);
            folded += summary.folded;
        }
    }
    assert!(folded > 0);
    let sum = (1..=50).sum::<u64>();
    assert_eq!(f.below("quiet", "bytes"), Some(sum + 1));
    for name in ["late", "later", "latest"] {
        assert_eq!(f.below("quiet", name), Some(sum));
    }
    // What was folded or dropped is known of the one who did it.
    let mark = |scope| {
        f.ring
            .last_cardinality_drop_ms(f.ring.find_prefix(scope).unwrap())
    };
    assert_eq!((mark("noisy"), mark("quiet")), (Some(NOW), None));
}

#[test]
fn an_event_without_a_prefix_of_its_own_evicts_nobody() {
    let mut f = shared();
    for (seq, scope) in [(1, "quiet"), (2, "quiet/a")] {
        assert_eq!(f.event(event(seq, scope)).events_stored, 1);
    }
    // Only four children fit below a prefix, so the events of the others have no place.
    let mut refused = 0;
    for seq in 10..60 {
        let summary = f.event(event(seq, &format!("noisy/{seq}")));
        refused += summary.dropped_events_limit;
    }
    assert_eq!(refused, 46);
    for scope in ["", "noisy"] {
        let prefix = f.ring.find_prefix(scope).unwrap();
        assert!(f.ring.first_event(prefix).is_none(), "{scope}");
    }
    // One scope that has many loses only its own.
    for seq in 100..200 {
        assert_eq!(f.event(event(seq, "noisy/10")).events_stored, 1);
    }
    let of = |scope: &str| -> Vec<u64> {
        let first = f.ring.first_event(f.ring.find_prefix(scope).unwrap());
        std::iter::successors(first, |key| f.ring.next_event(*key))
            .map(|key| f.ring.event_seq(key).unwrap())
            .collect()
    };
    assert_eq!(of("noisy/10"), (192..200).collect::<Vec<_>>());
    assert_eq!(
        (of("noisy/11"), of("quiet"), of("quiet/a")),
        (vec![11], vec![1], vec![2])
    );
    assert_eq!(f.ring.stats().events_dropped, 46);

    let noisy = f.ring.find_prefix("noisy").unwrap();
    let quiet = f.ring.find_prefix("quiet").unwrap();
    assert_eq!(f.ring.last_event_drop_ms(noisy), Some(NOW));
    assert_eq!(f.ring.last_event_drop_seq(noisy), 46);
    assert_eq!(f.ring.last_event_drop_ms(quiet), None);
    assert_eq!(f.ring.last_event_drop_seq(quiet), 0);

    // Once the noisy subtree expires, its watermark follows the parent rather than disappearing.
    f.ring.advance_clock(clock(NOW + 900_001));
    f.ring.sweep(clock(NOW + 900_001)).unwrap();
    let root = f.ring.root_prefix().unwrap();
    assert_eq!(f.ring.last_event_drop_ms(root), Some(NOW));
    assert_eq!(f.ring.last_event_drop_seq(root), 46);
}

#[test]
fn late_events_increment_the_counter_without_stamping_a_prefix() {
    let mut config = narrow(8, 8, 1);
    config.window_ms = 1_000;
    config.max_future_ms = 10;
    let mut f = Fixture::new(config);
    f.event(event(1, "kept"));
    let kept = f.ring.find_prefix("kept").unwrap();
    for (seq, at) in [(2, NOW - 1_001), (3, NOW + 11)] {
        let mut batch = f.batch();
        batch
            .push_event(Event::new(seq, at, "kept", "late", Labels::empty()).unwrap())
            .unwrap();
        let summary = committed(f.ingest(NOW, &batch));
        assert_eq!(summary.dropped_events_limit, 1);
    }
    assert_eq!(f.ring.stats().events_dropped, 2);
    assert_eq!(f.ring.last_event_drop_ms(kept), None);
    assert_eq!(f.ring.last_event_drop_seq(kept), 0);
}

#[test]
fn a_refused_event_batch_rolls_back_its_drop_watermark() {
    let mut config = narrow(8, 8, 1);
    config.max_events = 8;
    config.max_events_per_scope = 8;
    let source = root(1, Labels::empty());
    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    batch.push_event(event(1, "a/x")).unwrap();
    batch.push_event(event(2, "b/y")).unwrap();
    batch.push_event(event(3, "a/x")).unwrap();
    let count = {
        let mut ring = HotRing::new(Limits::new(config).unwrap(), seed(), clock(NOW)).unwrap();
        let before = alloc::allocations();
        let _ = ring.ingest(clock(NOW), &source, &batch);
        alloc::allocations() - before
    };
    assert!(count > 0);
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        for after in 0..count {
            let _step = alloc::Step::new("HotRing::ingest", "event drop rollback", after);
            let mut ring = HotRing::new(Limits::new(config).unwrap(), seed(), clock(NOW)).unwrap();
            let (outcome, refused) =
                alloc::refuse(after, refusal, || ring.ingest(clock(NOW), &source, &batch));
            if refused == 0 {
                continue;
            }
            assert_eq!(
                outcome,
                IngestOutcome::Backpressure(BackpressureReason::AllocationFailed)
            );
            let root = ring.root_prefix().unwrap();
            assert_eq!(
                (
                    ring.last_event_drop_ms(root),
                    ring.last_event_drop_seq(root)
                ),
                (None, 0)
            );
            assert_eq!(
                (
                    ring.stats().events_dropped,
                    ring.prefix_count(),
                    ring.event_count()
                ),
                (0, 1, 0)
            );
        }
    }
}

#[test]
fn a_peers_own_other_label_is_no_folded_one() {
    let mut f = Fixture::new(LimitsConfig {
        max_label_values: 2,
        ..narrow(8, 8, 1)
    });
    f.delta("a/first", "n", 1);
    for (user, value) in [("__other__", 1), ("u1", 2), ("u2", 4), ("u3", 8)] {
        let pairs = [("user", user)];
        f.send(NOW, "a/second", "n", &pairs, DELTA, integer(value));
    }
    let mut seen: Vec<_> = f
        .find("a", true, "n")
        .into_iter()
        .filter(|key| f.ring.series_label_count(*key) == Some(1))
        .map(|key| (f.total(key), f.label_pairs(key)[0].1.clone()))
        .collect();
    seen.sort();
    let text = |text: &str| text.to_owned();
    assert_eq!(
        seen,
        [(1, text("__other__")), (2, text("u1")), (12, text(FOLDED))]
    );
}

#[test]
fn an_escaped_backslash_ends_before_its_slash() {
    let mut f = Fixture::new(wide());
    // The segments are `a\` and `b`, then `a/b` and `c`, and then `a\/b`.
    for (scope, value) in [("a\\\\/b", 1), ("a\\/b/c", 2), ("a\\\\\\/b", 4), ("a", 8)] {
        f.delta(scope, "n", value);
    }
    for (prefix, total) in [
        ("a\\\\", 1),
        ("a\\/b", 2),
        ("a\\\\\\/b", 4),
        ("a", 8),
        ("", 15),
    ] {
        assert_eq!(f.below(prefix, "n"), Some(total), "{prefix}");
    }
}

#[test]
fn selectors_say_how_deep_a_total_goes() {
    let mut f = Fixture::new(narrow(64, 2, 2));
    for (scope, value) in [("a", 1), ("a/b", 2), ("a/b/c", 4), ("a/d", 8), ("a/e", 16)] {
        f.delta(scope, "n", value);
    }
    for (kind, total) in [
        (ScopeKind::Exact, 1),
        (ScopeKind::Overflow, 16),
        // The third child has no prefix, so it is in the overflow of its parent.
        (ScopeKind::Direct, 26),
        (ScopeKind::Recursive, 31),
    ] {
        let selector = ScopeSelector::new(kind, "a").unwrap();
        let got = delta_total_of(&f.ring, &selector, "n");
        assert_eq!(got, Some(total), "{kind:?}");
    }
}

/// Every prefix at and below this one, by the links of the tree.
fn subtree(ring: &HotRing, top: PrefixKey) -> Vec<PrefixKey> {
    let mut found = vec![top];
    let mut at = 0;
    while at < found.len() {
        let first = ring.first_child(found[at]);
        for child in std::iter::successors(first, |key| ring.next_sibling(*key)) {
            assert!(ring.prefix_parent(child) == Some(found[at]));
            found.push(child);
        }
        at += 1;
    }
    found
}

#[test]
fn the_tree_links_all_that_is_here_while_it_changes() {
    let mut random = fuzz::Rng::new(5);
    let mut f = Fixture::new(LimitsConfig {
        max_prefixes: 24,
        idle_ttl_ms: 3000,
        window_ms: 3000,
        max_events: 16,
        max_events_per_scope: 4,
        ..LimitsConfig::new(4_000_000, 24, 4, 3)
    });
    for seq in 0..1500 {
        f.now += random.below(60);
        let depth = 1 + random.below(3);
        let scope: Vec<_> = (0..depth)
            .map(|_| format!("s{}", random.below(5)))
            .collect();
        let scope = scope.join("/");
        if random.below(4) == 0 {
            f.event(Event::new(seq, f.now, &scope, "e", Labels::empty()).unwrap());
        } else {
            f.delta(&scope, &format!("n{}", random.below(3)), 1);
        }
        if seq % 10 != 0 {
            continue;
        }
        let ring = &f.ring;
        let prefixes = subtree(ring, ring.root_prefix().unwrap());
        assert_eq!(prefixes.len() as u32, ring.prefix_count());
        let (mut series, mut events) = (0, 0);
        for prefix in prefixes {
            let scope = ring.prefix_scope(prefix).unwrap();
            assert!(ring.find_prefix(scope) == Some(prefix));
            for (first, is_exact) in [
                (ring.first_series(prefix), true),
                (ring.first_overflow(prefix), false),
            ] {
                for key in std::iter::successors(first, |key| ring.next_in_prefix(*key)) {
                    assert!(ring.series_prefix(key) == Some(prefix));
                    assert_eq!(ring.series_scope(key), Some(scope));
                    let class = ring.series_class(key).unwrap();
                    assert_eq!(class == SeriesClass::Exact, is_exact);
                    series += 1;
                }
            }
            let mut last = 0;
            let first = ring.first_event(prefix);
            for key in std::iter::successors(first, |key| ring.next_event(*key)) {
                assert_eq!(ring.event_scope(key), Some(scope));
                let cursor = ring.event_cursor(key).unwrap();
                assert!(cursor > last);
                last = cursor;
                events += 1;
            }
        }
        assert_eq!((series, events), (ring.series_count(), ring.event_count()));
        assert_eq!(f.event_keys().len() as u32, events);
    }
    assert!(f.ring.stats().evicted_series > 0 && f.ring.stats().folded > 0);
}

fn number(value: PointValue) -> u64 {
    match value {
        PointValue::Counter(CounterValue::Integer(value)) => value,
        _ => 0,
    }
}

/// A live view that never scans: its totals come only from what each batch changed.
struct View {
    totals: Vec<(SeriesKey, u64)>,
    events: Vec<EventKey>,
}

impl View {
    fn scan(f: &Fixture) -> View {
        View {
            totals: f
                .keys()
                .into_iter()
                .map(|key| (key, f.total(key)))
                .collect(),
            events: f.event_keys(),
        }
    }

    fn follow(&mut self, ring: &mut HotRing) {
        while let Some(delta) = ring.next_delta() {
            match delta {
                IngestDelta::Point { series, value, .. }
                | IngestDelta::Joined { series, value, .. } => {
                    match self.totals.iter_mut().find(|it| it.0 == series) {
                        Some(it) => it.1 += number(value),
                        None => self.totals.push((series, number(value))),
                    }
                }
                IngestDelta::SeriesEvicted { series, .. } => {
                    let at = self.totals.iter().position(|it| it.0 == series);
                    self.totals.swap_remove(at.expect("it was here"));
                }
                IngestDelta::EventStored { event, .. } => self.events.push(event),
                IngestDelta::EventEvicted { event, .. } => {
                    let at = self.events.iter().position(|it| *it == event);
                    self.events.swap_remove(at.expect("it was here"));
                }
            }
        }
    }

    fn check(&self, f: &Fixture) {
        let now = View::scan(f);
        assert_eq!(self.totals.len(), now.totals.len());
        assert!(now.totals.iter().all(|it| self.totals.contains(it)));
        assert_eq!(self.events.len(), now.events.len());
        assert!(now.events.iter().all(|it| self.events.contains(it)));
    }
}

#[test]
fn a_view_that_follows_the_changes_is_never_behind_the_ring() {
    let mut random = fuzz::Rng::new(9);
    let mut f = Fixture::new(LimitsConfig {
        max_prefixes: 24,
        max_overflow_names: 5,
        max_detail_series: 16,
        max_prefix_detail: 8,
        idle_ttl_ms: 3000,
        window_ms: 3000,
        max_points_per_series: 4,
        max_events: 8,
        max_events_per_scope: 3,
        max_deltas: 64,
        ..LimitsConfig::new(4_000_000, 12, 4, 3)
    });
    let mut view = View::scan(&f);
    let mut lags = 0;
    for step in 0..3000u64 {
        f.now += random.below(60);
        let scope = format!("s{}/t{}", random.below(5), random.below(5));
        let user = random.below(9).to_string();
        let pairs = [("user", user.as_str())];
        match random.below(5) {
            0 => {
                f.event(Event::new(step, f.now, &scope, "e", Labels::empty()).unwrap());
            }
            1 => {
                let value = integer(random.below(100));
                f.send(f.now, &scope, "c", &pairs, since(1), value);
            }
            _ => {
                let value = integer(random.below(100));
                f.send(f.now, &scope, "n", &pairs, DELTA, value);
            }
        }
        // Now and then the reader is away for longer than the queue lasts.
        if step % 500 > 350 {
            continue;
        }
        if f.ring.is_lagged() {
            lags += 1;
            assert!(f.ring.next_delta().is_none());
            f.ring.resync();
            assert!(!f.ring.is_lagged());
            view = View::scan(&f);
        }
        view.follow(&mut f.ring);
        view.check(&f);
    }
    assert!(lags > 3 && f.ring.stats().folded > 0);
}

#[test]
fn exact_delta_points_keep_their_own_intervals() {
    let mut f = Fixture::new(narrow(8, 8, 1));
    for width in [1000, 250, NOW + 1] {
        f.send(
            NOW,
            "a/x",
            "c",
            &[],
            Temporality::Delta { window_ms: width },
            integer(1),
        );
        let Some(IngestDelta::Point { start_ms, .. }) = f.ring.next_delta() else {
            panic!("lost delta");
        };
        assert_eq!(start_ms, NOW.checked_sub(width));
    }
}

#[test]
fn a_change_says_where_its_point_is() {
    let mut f = Fixture::new(narrow(8, 8, 1));
    f.send(NOW, "a/x", "c", &[], since(5), integer(10));
    f.send(NOW + 1, "a/x", "c", &[], since(5), integer(14));
    f.delta("a/y", "n", 3);
    f.delta("a/y", "n", 4);
    let mut seen = Vec::new();
    while let Some(delta) = f.ring.next_delta() {
        seen.push(match delta {
            IngestDelta::Point {
                series,
                cursor,
                timestamp_ms,
                start_ms,
                kind,
                value,
            } => {
                let index = f.ring.first_after(series, cursor - 1).unwrap();
                assert_eq!(f.ring.point_cursor(series, index), Some(cursor));
                (kind, timestamp_ms, start_ms, number(value))
            }
            IngestDelta::Joined {
                timestamp_ms,
                value,
                ..
            } => (PointKind::Delta, timestamp_ms, None, 100 + number(value)),
            _ => panic!("nothing went"),
        });
    }
    assert_eq!(
        seen,
        [
            (PointKind::Start, NOW, Some(5), 10),
            (PointKind::Increase, NOW + 1, Some(5), 4),
            (PointKind::Delta, NOW, None, 3),
            (PointKind::Delta, NOW, None, 104),
        ]
    );
}

fn big(value: u64) -> SampleValue {
    let runs: Vec<_> = (0..150).map(|at| (at * 2, value)).collect();
    SampleValue::Histogram(histogram(3, 0, 1.0, &runs))
}

#[test]
fn a_batch_without_bytes_can_come_again_when_there_are_some() {
    let mut f = Fixture::new(tight(24_000, 4));
    // Events take all the bytes that are left. They are gone after the window, and the series of the batch aren't.
    let mut seq = 0;
    loop {
        seq += 1;
        let mut event = event(seq, "a");
        for key in ["one", "two", "three", "four"] {
            event.push_field(key, &"x".repeat(200)).unwrap();
        }
        f.event(event);
        if f.ring.stats().evicted_events > 0 {
            break;
        }
    }
    let ahead = NOW + 60_000;
    let mut batch = one(1000, ahead, "a", "n", 7);
    for name in ["h1", "h2", "h3"] {
        let sample = MetricSample::new(ahead, "a", name, Labels::empty(), DELTA, big(1));
        batch.push_sample(sample.unwrap()).unwrap();
    }
    let before = (dump(&f.ring), f.ring.memory_bytes(), f.ring.stats());
    let full = IngestOutcome::Backpressure(BackpressureReason::MemoryBudget);
    for refusals in 1..4 {
        assert_eq!(f.ingest(NOW, &batch), full);
        // The first sample had room, but it went back with the others.
        let stats = Stats {
            backpressure_batches: refusals,
            ..before.2
        };
        assert_eq!(
            (dump(&f.ring), f.ring.memory_bytes()),
            (before.0.clone(), before.1)
        );
        assert_eq!(f.ring.stats(), stats);
    }
    let later = NOW + 900_001;
    f.ring.advance_clock(clock(later));
    f.ring.sweep(clock(later)).unwrap();
    assert_eq!(committed(f.ingest(later, &batch)).stored, 4);
    assert_eq!(f.below("a", "n"), Some(7));
}

#[test]
fn only_a_real_decrease_of_a_histogram_is_a_reset() {
    let mut f = Fixture::new(wide());
    let send = |f: &mut Fixture, at, sum, runs: &[(i32, u64)]| {
        let value = SampleValue::Histogram(histogram(0, 0, sum, runs));
        f.send(at, "a", "h", &[], since(1), value)
    };
    assert_eq!(send(&mut f, NOW, -f64::MAX, &[(0, 1)]).stored, 1);
    // The counts go up, but the difference of the sums is no number. That isn't a new lifetime.
    let refused = send(&mut f, NOW + 1, f64::MAX, &[(0, 5)]);
    assert_eq!((refused.stored, refused.dropped_range), (0, 1));
    assert_eq!(f.ring.stats().resets, 0);
    let key = f.only("a", false, "h");
    assert_eq!(f.total(key), 1);
    // The snapshot before is still what the next one is compared with.
    assert_eq!(send(&mut f, NOW + 2, 0.0, &[(0, 3)]).stored, 1);
    assert_eq!(f.counted(key)[1].0, PointKind::Increase);
    assert_eq!(f.total(key), 3);
    assert_eq!(send(&mut f, NOW + 3, 0.0, &[(0, 1), (1, 9)]).stored, 1);
    assert_eq!(f.counted(key)[2].0, PointKind::Reset);
    assert_eq!(f.ring.stats().resets, 1);
}

#[test]
fn a_heap_that_refuses_is_no_reset_either() {
    let batch = |round: u64, scale: i8| {
        let mut batch = Batch::new(RunId::new(1).unwrap(), round);
        // Both grids project onto the same two bins at scale 2.
        let step = 1 << (scale - 2);
        let runs = [(-3 * step, round), (5 * step, 2 * round)];
        let value = SampleValue::Histogram(histogram(scale, round, round as f64, &runs));
        let sample = MetricSample::new(NOW + round, "a", "h", Labels::empty(), since(1), value);
        batch.push_sample(sample.unwrap()).unwrap();
        batch
    };
    let sweep = |scale| {
        alloc::sweep(
            "cumulative histogram",
            || {
                let mut f = Fixture::new(narrow(8, 8, 8));
                committed(f.ingest(NOW, &batch(1, 2)));
                f
            },
            || batch(2, scale),
            |f, second| match f.ingest(NOW, &second) {
                IngestOutcome::Committed(summary) => Ok(summary),
                other => Err(other),
            },
            |outcome| *outcome == IngestOutcome::Backpressure(BackpressureReason::AllocationFailed),
            |f, summary| {
                assert_eq!(
                    (f.ring.stats().resets, f.ring.stats().bytes_dropped),
                    (0, 0)
                );
                if summary.is_some() {
                    let key = f.only("a", false, "h");
                    assert_eq!(f.counted(key)[1].0, PointKind::Increase);
                    assert_eq!(f.total(key), 8);
                }
                (dump(&f.ring), f.ring.memory_bytes(), summary)
            },
        )
    };
    let matching = sweep(2);
    let aligned = sweep(3);
    assert!(aligned > 3);
    assert!(matching + 2 <= aligned);
}

#[test]
fn a_seeded_histogram_survives_rebase_and_is_remembered_after_eviction() {
    let mut f = Fixture::new(LimitsConfig {
        idle_ttl_ms: 100,
        ..wide()
    });
    let scope = Scope::parse("a").unwrap();
    let last = histogram(2, 0, 7.0, &[(0, 7)]);
    let seed = |f: &mut Fixture, name: &str, start, at| {
        seed_histogram_baseline(
            &mut f.ring,
            &scope,
            name,
            &labels(&[]),
            Some(start),
            at,
            &last,
        )
    };
    assert_eq!(
        seed(&mut f, "bad", NOW + 1, NOW),
        Err(RingError::InvalidKind)
    );
    assert_eq!(f.ring.prefix_count(), 1);
    for name in ["fresh", "idle"] {
        assert_eq!(seed(&mut f, name, 1, NOW), Ok(true));
    }
    f.ring.advance_clock(clock(NOW + 80));
    assert_eq!(seed(&mut f, "fresh", 1, NOW + 80), Ok(true));
    f.now += 101;
    f.ring.sweep(clock(f.now)).unwrap();
    assert_eq!(f.ring.stats().evicted_series, 1);
    for (name, kind, count) in [
        ("fresh", PointKind::Increase, 2),
        ("idle", PointKind::Baseline, 0),
    ] {
        let value = SampleValue::Histogram(histogram(2, 0, 9.0, &[(0, 9)]));
        assert_eq!(f.send(f.now, "a", name, &[], since(1), value).stored, 1);
        let key = f.only("a", false, name);
        assert_eq!(f.ring.point_kind(key, 0), Some(kind));
        assert_eq!(f.total(key), count);
    }
}

#[test]
fn refused_histogram_seeds_leave_no_series_or_prefix() {
    let scope = Scope::parse("a").unwrap();
    let last = histogram(2, 0, 7.0, &[(0, 7)]);
    let empty = labels(&[]);
    let seed = |f: &mut Fixture, ()| {
        seed_histogram_baseline(&mut f.ring, &scope, "h", &empty, Some(1), NOW, &last)
    };
    let mut f = Fixture::new(tight(32_000, 1));
    let before = f.ring.memory_bytes();
    assert_eq!(seed(&mut f, ()), Ok(true));
    let needed = f.ring.memory_bytes() - before;
    for spare in [0, needed - 1] {
        let mut f = Fixture::new(tight(spare, 1));
        assert_eq!(seed(&mut f, ()), Err(RingError::Limit));
        assert_eq!((f.ring.memory_bytes(), f.ring.prefix_count()), (before, 1));
    }
    alloc::sweep(
        "seed histogram",
        || Fixture::new(tight(32_000, 1)),
        || (),
        seed,
        |error| *error == RingError::AllocationFailed,
        |f, seeded| (f.ring.memory_bytes(), f.ring.prefix_count(), seeded),
    );
}

#[test]
fn after_an_end_a_baseline_never_subtracts_the_previous_histogram() {
    let mut f = Fixture::new(wide());
    let shot = |n, sum| SampleValue::Histogram(histogram(0, 0, sum, &[(0, n)]));
    assert_eq!(
        f.send(NOW, "a", "h", &[], since(1), shot(1, -f64::MAX))
            .stored,
        1
    );
    f.send(NOW + 1, "a", "h", &[], UNKNOWN, SampleValue::EndOfSeries);
    assert_eq!(
        f.send(NOW + 2, "a", "h", &[], UNKNOWN, shot(2, f64::MAX))
            .stored,
        1
    );
    let key = f.only("a", false, "h");
    assert_eq!(f.ring.point_kind(key, 2), Some(PointKind::Baseline));
    assert_eq!(f.ring.point_histogram(key, 2).unwrap().count, 0);
    assert_eq!(f.total(key), 1);
}

#[test]
fn admission_ignores_delta_histograms_that_ingest_will_drop() {
    for (spare, ahead, points) in [(3000, 0, 1), (6000, 60_001, 2)] {
        let mut f = Fixture::new(tight(spare, 1));
        let mut batch = f.batch();
        for name in ["h", "other"].into_iter().take(points) {
            batch
                .push_sample(
                    MetricSample::new(NOW + ahead, "a", name, Labels::empty(), DELTA, big(1))
                        .unwrap(),
                )
                .unwrap();
        }
        let summary = committed(f.ingest(NOW, &batch));
        assert_eq!(
            (summary.dropped_bytes, summary.dropped_future),
            if ahead == 0 { (1, 0) } else { (0, 2) }
        );
    }
}

#[test]
fn a_floor_without_detail_never_pays_for_peer_values() {
    let bytes = |pairs: &[(&str, &str)]| {
        let mut f = Fixture::new(tight(32_000, 1));
        f.delta("a", "fill", 1);
        assert_eq!(f.send(NOW, "a", "n", pairs, DELTA, integer(1)).folded, 1);
        f.ring.memory_bytes()
    };
    assert_eq!(bytes(&[("key", "v")]), bytes(&[]));
}

#[test]
fn a_restart_counts_no_lifetime_again() {
    let mut f = Fixture::new(wide());
    f.source = root(1, labels(&[("node", "n1")]));
    let scope = Scope::parse("a").unwrap();
    let node = labels(&[("node", "n1")]);
    let seed = |f: &mut Fixture, name: &str, start, value| {
        let value = CounterValue::Integer(value);
        seed_counter_baseline(&mut f.ring, &scope, name, &node, start, NOW - 20, value)
    };
    assert_eq!(seed(&mut f, "known", Some(5), 100), Ok(true));
    // The stream is that far already.
    assert_eq!(seed(&mut f, "known", Some(5), 90), Ok(false));
    assert_eq!(seed(&mut f, "restarted", Some(5), 100), Ok(true));
    assert_eq!(seed(&mut f, "", Some(5), 100), Err(RingError::InvalidName));
    // Nothing is to be seen until there is a sample.
    assert_eq!((f.ring.series_count(), f.keys().len()), (0, 0));
    assert!(f.ring.next_delta().is_none());
    f.ring.set_forgotten_ms(NOW - 10);
    f.ring.set_forgotten_ms(3);
    f.send(NOW, "a", "known", &[], since(5), integer(130));
    f.send(NOW, "a", "restarted", &[], since(NOW - 5), integer(7));
    f.send(NOW, "a", "unknown", &[], since(5), integer(900));
    f.send(NOW, "a", "young", &[], since(NOW - 5), integer(9));
    use PointKind::*;
    for (name, expected) in [
        ("known", (Increase, 30)),
        ("restarted", (Reset, 7)),
        ("unknown", (Baseline, 0)),
        ("young", (Start, 9)),
    ] {
        assert_eq!(f.counted(f.only("a", false, name)), [expected], "{name}");
    }
    // A batch that comes again from before the baseline is late, and no decrease.
    for start in [None, Some(5)] {
        let name = if start.is_some() {
            "resent"
        } else {
            "unstarted"
        };
        assert_eq!(seed(&mut f, name, start, 100), Ok(true));
        let temporality = || Temporality::Cumulative { start_ms: start };
        let late = f.send(NOW - 21, "a", name, &[], temporality(), integer(90));
        assert_eq!((late.stored, late.dropped_late), (0, 1));
        f.send(NOW, "a", name, &[], temporality(), integer(130));
        assert_eq!(f.counted(f.only("a", false, name)), [(Increase, 30)]);
    }
    // A baseline that no sample follows goes like any other idle series.
    assert_eq!(seed(&mut f, "gone", Some(5), 1), Ok(true));
    f.ring.advance_clock(clock(NOW + 10_000_000));
    f.ring.sweep(clock(NOW + 10_000_000)).unwrap();
    assert_eq!((f.ring.series_count(), f.ring.prefix_count()), (0, 1));
}

#[test]
fn a_later_snapshot_from_storage_moves_a_live_stream_on() {
    let mut f = Fixture::new(wide());
    let scope = Scope::parse("a").unwrap();
    f.send(NOW - 50, "a", "n", &[], since(5), integer(100));
    let last = CounterValue::Integer(160);
    let seeded = seed_counter_baseline(
        &mut f.ring,
        &scope,
        "n",
        &labels(&[]),
        Some(5),
        NOW - 20,
        last,
    );
    assert_eq!(seeded, Ok(true));
    f.send(NOW, "a", "n", &[], since(5), integer(200));
    let points = f.counted(f.only("a", false, "n"));
    assert_eq!(points, [(PointKind::Start, 100), (PointKind::Increase, 40)]);

    let shot = |count| SampleValue::Histogram(histogram(2, 0, count as f64, &[(0, count)]));
    f.send(NOW - 50, "a", "h", &[], since(5), shot(3));
    let last = histogram(2, 0, 7.0, &[(0, 7)]);
    let before = f.ring.memory_bytes();
    let seeded = seed_histogram_baseline(
        &mut f.ring,
        &scope,
        "h",
        &labels(&[]),
        Some(5),
        NOW - 20,
        &last,
    );
    assert_eq!((seeded, f.ring.memory_bytes()), (Ok(true), before));
    f.send(NOW, "a", "h", &[], since(5), shot(9));
    let key = f.only("a", false, "h");
    assert_eq!(f.total(key), 5);
    let again =
        seed_histogram_baseline(&mut f.ring, &scope, "h", &labels(&[]), Some(5), NOW, &last);
    assert_eq!(again, Ok(false));
}

#[test]
fn ended_series_give_up_their_texts_for_a_new_one() {
    // The pool has few slots for texts this long, and far more series fit. With some counts of labels a few slots are
    // left over, which one more series can't do with.
    let gauge = || SampleValue::Gauge(GaugeValue::Integer(1));
    for (symbols, width) in [(32, 1), (32, 2), (48, 2), (64, 3), (80, 3), (80, 4)] {
        let mut f = Fixture::new(LimitsConfig {
            max_symbols: symbols,
            ..narrow(64, 64, 8)
        });
        let send = |f: &mut Fixture, id: u32, width: u32, value| {
            let values: Vec<_> = (0..width)
                .map(|at| format!("{id}-{at}-{:0>200}", 0))
                .collect();
            let keys = ["one", "two", "three", "four"];
            let pairs: Vec<_> = keys
                .into_iter()
                .zip(values.iter().map(|it| it.as_str()))
                .collect();
            f.now += 1;
            f.send(f.now, "a", "g", &pairs, UNKNOWN, value)
        };
        let mut live = 0;
        while send(&mut f, live, width, gauge()).stored == 1 {
            live += 1;
        }
        assert!((1..64).contains(&live), "{live}");
        assert_eq!(f.ring.stats().evicted_series, 0);
        // Each session that ends makes room for just one more.
        for id in live..live + 100 {
            let end = SampleValue::EndOfSeries;
            assert_eq!(send(&mut f, id - live, width, end).stored, 1);
            assert_eq!(send(&mut f, id, width, gauge()).stored, 1);
            assert_eq!(send(&mut f, 9999, width, gauge()).dropped_cardinality, 1);
        }
        assert_eq!(
            (f.ring.series_count(), f.ring.stats().evicted_series),
            (live, 100)
        );
        // One that needs the texts of several gets them, and all go back to the pool in the end.
        for id in 100..live + 100 {
            send(&mut f, id, width, SampleValue::EndOfSeries);
        }
        assert_eq!(send(&mut f, 5000, live.min(4), gauge()).stored, 1);
        f.now += 1_000_000;
        f.ring.advance_clock(clock(f.now));
        f.ring.sweep(clock(f.now)).unwrap();
        for id in 6000..6000 + live {
            assert_eq!(send(&mut f, id, width, gauge()).stored, 1);
        }
        assert_eq!(send(&mut f, 9999, width, gauge()).stored, 0);
    }
}

/// The bytes of this process that are in memory now.
fn resident() -> i64 {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    let pages = statm.split(' ').nth(1).and_then(|it| it.parse().ok());
    pages.unwrap_or(0i64) * 4096
}

#[test]
fn lazy_slab_does_not_allocate_unused_series_slots() {
    let config = LimitsConfig {
        max_prefixes: 4_096,
        max_points_per_series: 16,
        max_symbols: 1_024,
        ..LimitsConfig::new(256_000_000, 100_000, 16, 4_096)
    };
    let before = alloc::live();
    let f = Fixture::new(config);
    let startup_heap = alloc::live() - before;
    // Before lazy Slab growth, reserving 100k exact series slots allocated ~80 MiB upfront.
    assert!(
        startup_heap < 4_000_000,
        "expected lazy slab startup heap < 4 MiB, got {startup_heap} bytes"
    );
    assert!(startup_heap <= f.ring.memory_bytes() as i64);
}

/// Ten thousand broadcasts, each of its own scope, with four counters, and an allowance for a busy tenant's overflow.
#[test]
fn ten_thousand_leaves_reserve_no_overflow_of_their_own() {
    const LEAVES: u32 = 10_000;
    let config = LimitsConfig {
        max_prefixes: LEAVES + 200,
        max_points_per_series: 16,
        ..LimitsConfig::new(256_000_000, LEAVES * 4, 16, LEAVES)
    };
    let before = (alloc::live(), resident());
    let mut f = Fixture::new(config);
    let empty = f.ring.memory_bytes();
    for leaf in 0..LEAVES {
        let mut batch = f.batch();
        for name in ["bytes", "frames", "groups", "sessions"] {
            let scope = format!("t{}/live/{leaf}", leaf % 16);
            let labels = labels(&[("codec", "av1")]);
            let sample = MetricSample::new(NOW, &scope, name, labels, DELTA, integer(1));
            batch.push_sample(sample.unwrap()).unwrap();
        }
        assert_eq!(committed(f.ingest(NOW, &batch)).stored, 4);
    }
    assert_eq!(f.ring.series_count(), LEAVES * 4);
    assert_eq!(f.ring.prefix_count(), 1 + 16 + 16 + LEAVES);
    let used = f.ring.memory_bytes();
    let heap = alloc::live() - before.0;
    let resident = resident() - before.1;
    println!(
        "{LEAVES} leaves: {empty} table bytes, {used} charged, {heap} heap, {resident} resident"
    );
    assert!(heap <= used as i64);
    // Sixteen reserved slots for each leaf would alone take four times the series that are here.
    let reserved = Limits::new(config).unwrap().config();
    let floors = (reserved.max_tenants + 1) * reserved.max_overflow_names;
    assert!(floors + reserved.max_detail_series < LEAVES * 4 / 3);
    assert!(used < 60_000_000, "{used}");
    assert_eq!(f.below("", "bytes"), Some(LEAVES as u64));
}

/// What a ring makes of a hostile frame, or why it isn't one. `ring.mjs` asks wasm32 the same.
fn frame_answer(frame: &[u8]) -> String {
    let batch = match Batch::decode(frame) {
        Ok(batch) => batch,
        Err(error) => {
            assert!(error != WireError::Allocation);
            return format!("{error:?}");
        }
    };
    let mut ring = small_ring().unwrap();
    let empty = ring.memory_bytes();
    let source = root(1, Labels::empty());
    let first = ring.ingest(clock(GOLDEN_NOW), &source, &batch);
    assert!(is_committed(first), "{first:?}");
    let text = dump(&ring);
    let retry = ring.ingest(clock(GOLDEN_NOW), &source, &batch);
    assert_eq!(retry, IngestOutcome::Duplicate);
    assert_eq!(dump(&ring), text, "a retry changed it");
    ring.advance_clock(clock(u64::MAX));
    ring.sweep(clock(u64::MAX)).unwrap();
    assert_eq!((ring.series_count(), ring.event_count()), (0, 0));
    assert_eq!(ring.memory_bytes(), empty);
    outcome_text(&first) + &text
}

#[test]
fn mutated_frames_never_break_the_ring() {
    let golden = golden();
    let text = frame_answer(&golden);
    assert!(text.starts_with("Committed"), "{text}");
    fuzz::cases("ring frames", 1000, |rng| {
        frame_answer(&fuzz::mutate(rng, &golden));
    });

    let mut parity = fuzz::Parity::new();
    let mut add = |frame: &[u8]| parity.add("frame", frame, &frame_answer(frame));
    add(&golden);
    let rng = &mut fuzz::Rng::new(1);
    for _ in 0..fuzz::iterations(500) {
        add(&fuzz::mutate(rng, &golden));
    }

    let scripts: Vec<Vec<u8>> = include_str!("../rattle/metrics_ring/mir/cases.txt")
        .lines()
        .filter_map(|line| line.strip_prefix("ring_cases "))
        .map(|line| line.split(' ').next().unwrap())
        .map(|hex| {
            (0..hex.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
                .collect()
        })
        .collect();
    for _ in 0..fuzz::iterations(500) {
        let script = rng.pick(&scripts).clone();
        let script = fuzz::mutate(rng, &script);
        parity.add("script", &script, &ring_cases(&script).to_string());
    }
    for _ in 0..40 {
        let script: Vec<u8> = (0..1 + rng.below(600)).map(|_| rng.next() as u8).collect();
        parity.add("points", &script, &point_cases(&script).to_string());
    }
    parity.write();
}

#[test]
fn rebasing_credits_one_snapshot_and_a_real_refusal_remembers_the_time() {
    let scope = Scope::parse("a").unwrap();
    let first = histogram(2, 0, 7., &[(0, 7)]);
    let second = histogram(2, 0, 9., &[(0, 9)]);
    let seed = |f: &mut Fixture, ts, value: &ExpHistogram| {
        seed_histogram_baseline(&mut f.ring, &scope, "h", &labels(&[]), Some(1), ts, value)
    };
    let mut roomy = Fixture::new(tight(32_000, 2));
    let empty = roomy.ring.memory_bytes();
    assert_eq!(seed(&mut roomy, NOW - 2, &first), Ok(true));
    let one = roomy.ring.memory_bytes() - empty;
    let mut f = Fixture::new(tight(one, 2));
    assert_eq!(seed(&mut f, NOW - 2, &first), Ok(true));
    assert_eq!(f.ring.memory_bytes(), empty + one);
    assert_eq!(seed(&mut f, NOW - 1, &second), Ok(true));
    assert_eq!(seed(&mut f, NOW - 1, &first), Ok(false));
    assert_eq!(f.ring.memory_bytes(), empty + one);
    let wider = histogram(2, 0, 10., &[(0, 3), (2, 3), (4, 4)]);
    assert_eq!(seed(&mut f, NOW, &wider), Err(RingError::Limit));
    assert_eq!(f.ring.memory_bytes(), empty + one);
    // Free the one slot. An unrelated lifetime that predates the failed
    // snapshot must start at a baseline even though it has no tombstone.
    f.now += 10_000_000;
    f.ring.advance_clock(clock(f.now));
    f.ring.sweep(clock(f.now)).unwrap();
    assert_eq!(
        f.send(f.now, "a", "n", &[], since(NOW), integer(99)).stored,
        1
    );
    assert_eq!(
        f.counted(f.only("a", false, "n")),
        [(PointKind::Baseline, 0)]
    );
}

#[test]
fn an_event_is_charged_what_it_has_on_the_heap() {
    let mut f = Fixture::new(wide());
    // What one peer and one scope need once, and the slots for some more events.
    for seq in 0..33 {
        f.event(Event::new(seq, NOW, "a/b", "warm", Labels::empty()).unwrap());
    }
    let long = "a value that is longer than a pair of labels may be to fit in place";
    let sets: [&[(&str, &str)]; 5] = [
        &[],
        &[("k", "v")],
        &[("key", "exactly-21-bytes-long"), ("z", "1")],
        &[("key", "exactly-22-bytes--long")],
        &[("a", long), ("b", "short"), ("c", long)],
    ];
    for (at, pairs) in sets.into_iter().enumerate() {
        for fields in [0, 1, 4, 5, 9, 64] {
            f.now += 1;
            let seq = 100 * (at as u64 + 1) + fields;
            let mut event = Event::new(seq, f.now, "a/b", "a-kind", labels(pairs)).unwrap();
            for field in 0..fields {
                event.push_field(&format!("field-{field:02}"), "what it says").unwrap();
            }
            let mut batch = f.batch();
            batch.push_event(event).unwrap();
            let before = (alloc::live(), f.ring.memory_bytes());
            assert_eq!(committed(f.ingest(f.now, &batch)).events_stored, 1);
            let held = alloc::live() - before.0;
            let charged = (f.ring.memory_bytes() - before.1) as i64;
            assert_eq!(charged, held, "{pairs:?} and {fields} fields");
        }
    }
}

// ---- Compact points against the layout before them, which kept every field of every point

#[test]
fn compact_points_answer_like_whole_ones() {
    fuzz::cases("point_cases", 400, |random| {
        let script: Vec<u8> = (0..4000).map(|_| random.next() as u8).collect();
        // Short ones too, which end while the ring is small.
        let script = &script[..random.below(4001) as usize];
        assert_ne!(point_cases(script), 0);
    });
}

/// A point as the changes said it, and the buckets that it had right afterwards.
#[derive(Clone, PartialEq, Debug)]
struct Whole {
    cursor: u64,
    timestamp_ms: u64,
    start_ms: Option<u64>,
    kind: PointKind,
    value: PointValue,
    buckets: String,
}

fn buckets(ring: &HotRing, key: SeriesKey, index: u32) -> String {
    let Some(it) = ring.point_histogram(key, index) else {
        return String::new();
    };
    let positive = (0..it.positive_runs).map(|run| ring.point_positive_run(key, index, run));
    let negative = (0..it.negative_runs).map(|run| ring.point_negative_run(key, index, run));
    let runs: Vec<_> = positive
        .chain(negative)
        .map(|run| run.map(|run| (run.offset, run.count)))
        .collect();
    format!("{} {} {runs:?}", it.scale, it.zero_count)
}

/// Whole points of each series, filled only from what the ring says that changed. The oldest ones may be gone there.
#[derive(Default)]
struct Mirror {
    series: Vec<(SeriesKey, std::collections::VecDeque<Whole>)>,
    longest: usize,
}

impl Mirror {
    /// How many points the ring told of since the last time.
    fn follow(&mut self, ring: &mut HotRing) -> usize {
        let mut told = 0;
        let mut touched = Vec::new();
        while let Some(delta) = ring.next_delta() {
            match delta {
                IngestDelta::Point {
                    series,
                    cursor,
                    timestamp_ms,
                    start_ms,
                    kind,
                    value,
                } => {
                    let at = ring.first_after(series, cursor - 1);
                    let at = at.filter(|at| ring.point_cursor(series, *at) == Some(cursor));
                    let whole = Whole {
                        cursor,
                        timestamp_ms,
                        start_ms,
                        kind,
                        value,
                        buckets: at.map_or(String::new(), |at| buckets(ring, series, at)),
                    };
                    match self.series.iter_mut().find(|it| it.0 == series) {
                        Some(it) => it.1.push_back(whole),
                        None => self.series.push((series, [whole].into())),
                    }
                    touched.push(series);
                    told += 1;
                }
                IngestDelta::Joined {
                    series,
                    cursor,
                    value,
                    ..
                } => {
                    let it = self.series.iter_mut().find(|it| it.0 == series).unwrap();
                    let it = it.1.iter_mut().find(|it| it.cursor == cursor).unwrap();
                    it.value = match (it.value, value) {
                        (
                            PointValue::Counter(CounterValue::Integer(one)),
                            PointValue::Counter(CounterValue::Integer(two)),
                        ) => PointValue::Counter(CounterValue::Integer(one + two)),
                        (
                            PointValue::Counter(CounterValue::Float(one)),
                            PointValue::Counter(CounterValue::Float(two)),
                        ) => PointValue::Counter(CounterValue::Float(
                            NonNegativeFinite::new(one.get() + two.get()).unwrap(),
                        )),
                        (PointValue::Histogram, PointValue::Histogram) => PointValue::Histogram,
                        (one, two) => panic!("{two:?} joined {one:?}"),
                    };
                    if let Some(at) = ring.first_after(series, cursor - 1) {
                        if ring.point_cursor(series, at) == Some(cursor) {
                            it.buckets = buckets(ring, series, at);
                        }
                    }
                    touched.push(series);
                    told += 1;
                }
                IngestDelta::SeriesEvicted { series, .. } => {
                    self.series.retain(|it| it.0 != series);
                    touched.retain(|it| *it != series);
                }
                _ => (),
            }
        }
        assert!(!ring.is_lagged());
        for key in touched {
            self.check(ring, key);
        }
        told
    }

    fn check(&mut self, ring: &HotRing, key: SeriesKey) {
        let whole = &mut self.series.iter_mut().find(|it| it.0 == key).unwrap().1;
        let count = ring.series_point_count(key).unwrap() as usize;
        self.longest = self.longest.max(count);
        whole.drain(..whole.len().checked_sub(count).expect("a point from nowhere"));
        for (index, it) in whole.iter().enumerate() {
            let index = index as u32;
            let counter = ring.point_counter(key, index).map(PointValue::Counter);
            let gauge = ring.point_gauge(key, index).map(PointValue::Gauge);
            let value = match it.value {
                PointValue::Histogram | PointValue::EndOfSeries => {
                    assert_eq!((counter, gauge), (None, None));
                    it.value
                }
                _ => counter.or(gauge).unwrap(),
            };
            let now = Whole {
                cursor: ring.point_cursor(key, index).unwrap(),
                timestamp_ms: ring.point_timestamp_ms(key, index).unwrap(),
                start_ms: ring.point_start_ms(key, index),
                kind: ring.point_kind(key, index).unwrap(),
                value,
                buckets: buckets(ring, key, index),
            };
            assert_eq!(&now, it);
            assert_eq!(ring.first_after(key, it.cursor - 1), Some(index));
        }
        if let Some(it) = whole.back() {
            assert_eq!(ring.first_after(key, it.cursor), None);
            let range = TimeRange::closed(it.timestamp_ms, it.timestamp_ms + 1).unwrap();
            let first = whole.iter().position(|one| one.timestamp_ms == it.timestamp_ms);
            let found = ring.next_in_range(key, 0, range);
            assert_eq!(found, first.map(|at| at as u32));
        }
    }

    fn check_all(&mut self, ring: &HotRing) {
        let keys: Vec<_> = self.series.iter().map(|it| it.0).collect();
        for key in keys {
            self.check(ring, key);
        }
    }
}

/// All that a reader can see of each series, in an order that no table decides.
fn digest(ring: &HotRing) -> u64 {
    let keys = std::iter::successors(ring.next_series(None), |key| ring.next_series(Some(*key)));
    let mut lines: Vec<String> = keys
        .map(|key| {
            let labels: Vec<_> = (0..ring.series_label_count(key).unwrap())
                .map(|at| (ring.series_label_key(key, at), ring.series_label_value(key, at)))
                .collect();
            let points: Vec<_> = (0..ring.series_point_count(key).unwrap())
                .map(|at| {
                    (
                        (ring.point_cursor(key, at), ring.point_timestamp_ms(key, at)),
                        (ring.point_start_ms(key, at), ring.point_kind(key, at)),
                        ring.point_counter(key, at).map(PointValue::Counter),
                        ring.point_gauge(key, at).map(PointValue::Gauge),
                        buckets(ring, key, at),
                    )
                })
                .collect();
            format!(
                "{:?} {:?} {:?} {:?} {labels:?} {:?} {:?} {:?} {:?} {:?} {points:?}",
                ring.series_scope(key),
                ring.series_name(key),
                ring.series_class(key) == Some(SeriesClass::Exact),
                ring.series_kind(key).map(|kind| kind as u8),
                ring.series_total(key).map(PointValue::Counter),
                ring.series_last_counter(key).map(PointValue::Counter),
                ring.series_start_ms(key),
                ring.series_ended_ms(key),
                ring.series_evicted_ms(key),
            )
        })
        .collect();
    lines.sort();
    lines.concat().bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ byte as u64).wrapping_mul(0x100_0000_01b3)
    })
}

/// Seeded traffic of every kind, with what a ring has to take back or give up on the way.
struct Traffic {
    random: fuzz::Rng,
    ring: HotRing,
    source: Source,
    mirror: Mirror,
    /// What each cumulative stream counted so far.
    counted: HashMap<(u64, u64), u64>,
    now: u64,
    sent: u64,
    /// The heap that the ring itself holds.
    held: i64,
    /// Batches and samples that had no room.
    refused: u64,
    /// Whether the heap refuses some batches.
    is_heap_short: bool,
    /// Batches that the heap refused.
    undone: u64,
}

impl Traffic {
    fn new(seed: u64, config: LimitsConfig, now: u64) -> Traffic {
        let limits = Limits::new(config).expect("limits that agree");
        let before = alloc::live();
        let ring = HotRing::new(limits, self::seed(), clock(now)).expect("room for the tables");
        let held = alloc::live() - before;
        Traffic {
            random: fuzz::Rng::new(seed),
            ring,
            source: root(1, labels(&[("node", "n1")])),
            mirror: Mirror::default(),
            counted: HashMap::new(),
            now,
            sent: 0,
            held,
            refused: 0,
            is_heap_short: false,
            undone: 0,
        }
    }

    /// Calls the ring, and counts what that allocates and frees.
    fn call<T>(&mut self, call: impl FnOnce(&mut HotRing, &Source) -> T) -> T {
        let before = alloc::live();
        let result = call(&mut self.ring, &self.source);
        self.held += alloc::live() - before;
        result
    }

    fn sample(&mut self) -> MetricSample {
        let random = &mut self.random;
        // Some scopes get more, so that their series are long.
        let scope = random.below(5).min(random.below(5));
        let stream = random.below(7);
        let late = match random.below(12) {
            0 => random.below(70_000),
            1 | 2 => random.below(3000),
            _ => 0,
        };
        let at = self.now.saturating_sub(late);
        let window_ms = *random.pick(&[1000, 1000, 1000, 1000, 1000, 250, 10_000, self.now + 1]);
        let start_ms = *random.pick(&[Some(5), Some(5), Some(5), Some(5), None, Some(at)]);
        let add = random.below(100);
        let total = self.counted.entry((scope, stream)).or_default();
        *total = if random.one_in(20) { add } else { *total + add };
        let total = *total;
        let count = |count: u64| {
            let runs = [(3, count), (9, count % 7)];
            let runs: Vec<_> = runs.into_iter().filter(|run| run.1 > 0).collect();
            SampleValue::Histogram(histogram(4, count % 3, count as f64, &runs))
        };
        let float = |value: f64| {
            SampleValue::Counter(CounterValue::Float(NonNegativeFinite::new(value).unwrap()))
        };
        let (kind, start_ms, value) = match stream {
            0 => (SeriesKind::DeltaCounterInt { window_ms }, None, integer(add)),
            1 => (SeriesKind::DeltaCounterFloat { window_ms }, None, float(add as f64 / 8.0)),
            2 => (SeriesKind::DeltaHistogram { window_ms }, None, count(add)),
            3 => (SeriesKind::CumulativeCounterInt, start_ms, integer(total)),
            4 => (SeriesKind::CumulativeCounterFloat, start_ms, float(total as f64 / 8.0)),
            5 => (SeriesKind::CumulativeHistogram, start_ms, count(total)),
            _ if add < 50 => {
                let value = GaugeValue::Integer(add as i64 - 25);
                (SeriesKind::GaugeInt, None, SampleValue::Gauge(value))
            }
            _ => {
                let value = GaugeValue::Float(finite(add as f64 / -8.0));
                (SeriesKind::GaugeFloat, None, SampleValue::Gauge(value))
            }
        };
        let (kind, start_ms, value) = match random.below(40) {
            0 => (SeriesKind::UntypedEndOfSeries, None, SampleValue::EndOfSeries),
            1 => (kind, start_ms, SampleValue::EndOfSeries),
            _ => (kind, start_ms, value),
        };
        let name = ["di", "df", "dh", "ci", "cf", "ch", "g"][stream as usize];
        let user = random.below(3).to_string();
        let pairs = [("user", user.as_str())];
        let pairs = labels(&pairs[..random.below(2) as usize]);
        MetricSample::new_typed(at, &format!("t/s{scope}"), name, pairs, kind, start_ms, value).unwrap()
    }

    fn batch(&mut self) -> Batch {
        self.sent += 1;
        let mut batch = Batch::new(RunId::new(1).unwrap(), self.sent);
        for _ in 0..1 + self.random.below(5) {
            let sample = self.sample();
            // One batch can't have the same series twice at one time, or more kinds than one for it.
            let _ = batch.push_sample(sample);
        }
        batch
    }

    fn ingest(&mut self, batch: &Batch) -> IngestOutcome {
        let now = clock(self.now);
        self.call(|ring, source| ring.ingest(now, source, batch))
    }

    fn step(&mut self) {
        self.now += match self.random.below(2000) {
            0 => self.random.below(40_000),
            _ => self.random.below(16),
        };
        let now = clock(self.now);
        match self.random.below(21) {
            0..=14 => {
                let batch = self.batch();
                match self.ingest(&batch) {
                    IngestOutcome::Committed(it) => self.refused += it.dropped_bytes as u64,
                    IngestOutcome::Backpressure(
                        BackpressureReason::Unflushed | BackpressureReason::MemoryBudget,
                    ) => self.refused += 1,
                    it => panic!("{it:?}"),
                }
            }
            15..=17 if self.is_heap_short => {
                // The heap refuses something. Then nothing happened, and the same batch can come again.
                let batch = self.batch();
                self.call(|ring, _| ring.sweep(now)).unwrap();
                self.follow();
                let after = self.random.below(5);
                let refusal = *self.random.pick(&[alloc::Refusal::Once, alloc::Refusal::Onward]);
                let (outcome, _) = self.call(|ring, source| {
                    alloc::refuse(after, refusal, || ring.ingest(now, source, &batch))
                });
                if outcome == IngestOutcome::Backpressure(BackpressureReason::AllocationFailed) {
                    self.undone += 1;
                    // A series that made room for the batch stays out. Of the batch itself, nothing stays.
                    let told = self.mirror.follow(&mut self.ring);
                    assert_eq!(told, 0);
                    self.mirror.check_all(&self.ring);
                    self.ingest(&batch);
                }
            }
            18 | 19 => {
                let token = self.ring.seal();
                if self.random.one_in(2) {
                    self.ring.mark_flushed(token).unwrap();
                }
            }
            _ => self.call(|ring, _| ring.sweep(now)).unwrap(),
        }
        self.follow();
    }

    fn follow(&mut self) {
        self.mirror.follow(&mut self.ring);
    }
}

fn traffic_limits(max_points_per_series: u32) -> LimitsConfig {
    LimitsConfig {
        max_points_per_series,
        max_prefixes: 16,
        max_overflow_names: 12,
        max_detail_series: 24,
        max_prefix_detail: 12,
        max_deltas: 4096,
        window_ms: 60_000,
        idle_ttl_ms: 90_000,
        ..LimitsConfig::new(64_000_000, 32, 8, 8)
    }
}

#[test]
fn traffic_reads_as_it_did_before_points_were_compact() {
    // What the ring of whole points answered, recorded with this test on that layout. The heap refuses nothing here:
    // each layout allocates at other times, and what a refused batch evicted before that stays out.
    const RECORDED: [u64; 12] = [
        0x2977_605b_8e70_951e,
        0x35c9_e366_2527_9431,
        0x8b9f_caf1_ebf7_79fe,
        0x951e_828f_de46_a216,
        0x1565_67ca_bfbd_1193,
        0x7fa6_6f9d_771c_8556,
        0xd481_6d20_a032_f1ca,
        0x41fc_82fd_2638_567c,
        0xc794_fed5_1d91_5eba,
        0x845c_06f5_5146_a511,
        0xb04e_04e6_1e84_5b04,
        0x0ea3_bd53_7669_76a9,
    ];
    let mut digests = [0; 12];
    for (seed, digest) in digests.iter_mut().enumerate() {
        let points = [3, 40, 64, 100, 128, 300][seed % 6];
        // Half of these cross the end of the compact timestamps on the way.
        let now = if seed % 2 == 0 { NOW } else { (1 << 48) - 90_000 };
        let mut traffic = Traffic::new(seed as u64, traffic_limits(points), now);
        for _ in 0..8000 {
            traffic.step();
        }
        traffic.mirror.check_all(&traffic.ring);
        assert_eq!(traffic.refused, 0);
        assert!(traffic.mirror.longest >= points.min(200) as usize, "{}", traffic.mirror.longest);
        *digest = self::digest(&traffic.ring);
    }
    assert_eq!(digests, RECORDED, "{digests:#x?}");
}

#[test]
fn points_survive_without_free_bytes_and_while_they_are_pinned() {
    let (mut refused, mut undone) = (0, 0);
    for seed in 0..16 {
        let mut random = fuzz::Rng::new(seed + 100);
        let keep_unflushed = seed % 2 == 0;
        let config = LimitsConfig {
            keep_unflushed,
            ..traffic_limits(1 + random.below(200) as u32)
        };
        let tables = Traffic::new(seed, config, NOW).ring.memory_bytes();
        let config = LimitsConfig {
            max_bytes: tables + 10_000 + random.below(150_000),
            ..config
        };
        let now = if seed % 4 < 2 { NOW } else { (1 << 48) - 90_000 };
        let mut traffic = Traffic::new(seed, config, now);
        traffic.is_heap_short = true;
        let empty = traffic.ring.memory_bytes();
        for _ in 0..4000 {
            traffic.step();
            let charged = traffic.ring.memory_bytes();
            assert!(charged <= config.max_bytes && traffic.held <= charged as i64);
        }
        refused += traffic.refused;
        undone += traffic.undone;
        // Nothing stays charged once everything went.
        let ring = &mut traffic.ring;
        let token = ring.seal();
        ring.mark_flushed(token).unwrap();
        ring.sweep(clock(traffic.now + 200_000)).unwrap();
        assert_eq!((ring.series_count(), ring.memory_bytes()), (0, empty));
    }
    assert!(refused > 500 && undone > 500, "{refused} {undone}");
}

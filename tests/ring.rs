#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use metrics_ring::{
    Batch, BatchStatus, BucketLimit, BucketRun, CounterValue, Event, ExpHistogram, Finite,
    GaugeValue, HotRing, IngestReport, Labels, Limits, MetricSample, NonNegativeFinite, PointKind,
    RunId, SampleValue, Scale, SeriesKind, Source, StreamKind, Temporality, WireError, ring_cases,
};
use std::collections::HashMap;

const NOW: u64 = 1_000_000;
const DELTA: Temporality = Temporality::Delta { window_ms: 1000 };
const UNKNOWN: Temporality = Temporality::Cumulative { start_ms: None };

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

/// A ring and an emitter that numbers its batches.
struct Fixture {
    ring: HotRing,
    source: Source,
    sent: u64,
    now: u64,
}

impl Fixture {
    fn new(limits: Limits) -> Fixture {
        Fixture {
            ring: HotRing::new(limits, 0x1020_3040, 0x5060_7080).expect("room for the tables"),
            source: Source::new(1, Labels::empty()),
            sent: 0,
            now: NOW,
        }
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
    ) -> IngestReport {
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
        self.ring.ingest(self.now, &self.source, &batch)
    }

    fn delta(&mut self, scope: &str, name: &str, value: u64) -> IngestReport {
        self.send(self.now, scope, name, &[], DELTA, integer(value))
    }

    fn keys(&self) -> Vec<u64> {
        std::iter::successors(self.ring.next_series(None), |key| {
            self.ring.next_series(Some(*key))
        })
        .collect()
    }

    fn find(&self, scope: &str, overflow: bool, name: &str) -> Vec<u64> {
        self.keys()
            .into_iter()
            .filter(|key| {
                self.ring.series_scope(*key) == Some(scope)
                    && self.ring.series_overflow(*key) == Some(overflow)
                    && self.ring.series_name(*key) == Some(name)
            })
            .collect()
    }

    fn only(&self, scope: &str, overflow: bool, name: &str) -> u64 {
        let found = self.find(scope, overflow, name);
        assert_eq!(found.len(), 1, "{scope} {name}");
        found[0]
    }

    /// Each point's kind and increase.
    fn counted(&self, key: u64) -> Vec<(PointKind, u64)> {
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

    fn total(&self, key: u64) -> u64 {
        match self.ring.series_total(key) {
            Some(CounterValue::Integer(total)) => total,
            _ => panic!("no integer total"),
        }
    }

    fn label_pairs(&self, key: u64) -> Vec<(String, String)> {
        (0..self.ring.series_label_count(key).unwrap())
            .map(|at| {
                (
                    self.ring.series_label_key(key, at).unwrap().to_owned(),
                    self.ring.series_label_value(key, at).unwrap().to_owned(),
                )
            })
            .collect()
    }
}

fn wide() -> Limits {
    Limits::new(64_000_000, 64, 16, 16).expect("valid limits")
}

fn narrow(max_series: u32, per_scope: u32, children: u32) -> Limits {
    Limits::new(16_000_000, max_series, per_scope, children).expect("valid limits")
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
        assert_eq!(ring_cases(&input).to_string(), parts[2], "{line}");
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
        assert_eq!(
            f.ring.ingest(NOW, &f.source, &make(id)).status,
            BatchStatus::Applied
        );
    }
    for id in [5, 3, 4, 100] {
        assert_eq!(
            f.ring.ingest(NOW, &f.source, &make(id)).status,
            BatchStatus::Duplicate
        );
    }
    assert_eq!(
        f.ring.ingest(NOW, &f.source, &make(228)).status,
        BatchStatus::Applied
    );
    assert_eq!(
        f.ring.ingest(NOW, &f.source, &make(100)).status,
        BatchStatus::Stale
    );
    assert_eq!(f.ring.delta_total("", "bytes"), Some(15));
    // Another authenticated emitter has batches of its own.
    let other = Source::new(2, Labels::empty());
    assert_eq!(
        f.ring.ingest(NOW, &other, &make(5)).status,
        BatchStatus::Applied
    );
}

#[test]
fn a_retry_from_before_a_restart_is_known() {
    let mut f = Fixture::new(wide());
    for (run, id, status) in [
        (1, 7, BatchStatus::Applied),
        (2, 1, BatchStatus::Applied),
        (1, 7, BatchStatus::Duplicate),
        (1, 8, BatchStatus::Applied),
        (2, 1, BatchStatus::Duplicate),
    ] {
        assert_eq!(
            f.ring
                .ingest(NOW, &f.source, &Batch::new(RunId::new(run).unwrap(), id))
                .status,
            status
        );
    }
}

#[test]
fn active_emitters_are_never_forgotten() {
    let limits = wide()
        .with_emitters(2)
        .unwrap()
        .with_times(1000, 1000, 0)
        .unwrap();
    let mut f = Fixture::new(limits);
    let ingest = |f: &mut Fixture, now, id| {
        f.ring
            .ingest(
                now,
                &Source::new(id, Labels::empty()),
                &Batch::new(RunId::new(1).unwrap(), 1),
            )
            .status
    };
    assert_eq!(ingest(&mut f, NOW, 1), BatchStatus::Applied);
    assert_eq!(ingest(&mut f, NOW, 2), BatchStatus::Applied);
    assert_eq!(ingest(&mut f, NOW, 3), BatchStatus::Refused);
    assert_eq!(ingest(&mut f, NOW, 1), BatchStatus::Duplicate);
    assert_eq!(f.ring.stats().refused_batches, 1);
    assert_eq!(ingest(&mut f, NOW + 1001, 3), BatchStatus::Applied);
}

#[test]
fn a_retry_is_known_for_as_long_as_its_samples_are_accepted() {
    let limits = wide().with_times(60_000, 1000, 5000).unwrap();
    let mut f = Fixture::new(limits);
    let mut batch = f.batch();
    let sample = MetricSample::new(NOW + 5000, "a", "n", Labels::empty(), DELTA, integer(1));
    batch.push_sample(sample.unwrap()).unwrap();
    assert_eq!(f.ring.ingest(NOW, &f.source, &batch).stored, 1);
    // The series is long gone by then, but the sample is still within the window.
    let retry = f.ring.ingest(NOW + 65_000, &f.source, &batch);
    assert_eq!((retry.status, retry.stored), (BatchStatus::Duplicate, 0));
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
            f.source = Source::new(1, labels(&[("node", "verified")]));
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
        let report = f.ring.ingest(NOW + 30, &f.source, &batch);
        let key = f.only("a", false, "n");
        assert_eq!((report.stored, report.dropped), (3, 0));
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
    let report = f.ring.ingest(NOW + 30, &f.source, &batch);
    assert_eq!((report.stored, report.dropped), (3, 1));
    assert_eq!(f.ring.stats().late_dropped, 0);
    assert_eq!(f.ring.stats().cardinality_dropped, 1);
    assert_eq!(
        f.counted(f.only("a", false, "first")),
        [(Baseline, 0), (Increase, 10), (Increase, 10)]
    );
}

#[test]
fn a_full_batch_of_restarts_counts_each_lifetime_once() {
    let mut f = Fixture::new(wide().with_storage(8, 1024).unwrap());
    let mut batch = f.batch();
    for at in (NOW..NOW + 1024).rev() {
        let sample = MetricSample::new(at, "a", "n", Labels::empty(), since(at), integer(1));
        batch.push_sample(sample.unwrap()).unwrap();
    }
    let report = f.ring.ingest(NOW + 1024, &f.source, &batch);
    assert_eq!((report.stored, report.dropped), (1024, 0));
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
    let limits = wide().with_times(1000, 1000, 0).unwrap();
    let mut f = Fixture::new(limits);
    f.send(NOW, "a", "n", &[], since(5), integer(100));
    f.now += 2000;
    f.ring.sweep(f.now);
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
    let limits = narrow(2, 2, 2).with_times(1000, 1000, 0).unwrap();
    let mut f = Fixture::new(limits);
    let mut last = 0;
    for name in ["one", "two", "three"] {
        last = f.now;
        f.send(f.now, "a", name, &[], since(5), integer(100));
        f.now += 2000;
    }
    f.ring.sweep(f.now);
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
    let limits = wide().with_times(1000, 1000, 0).unwrap();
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
            .dropped,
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
    f.ring.ingest(NOW, &f.source, &batch);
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
    f.ring.ingest(NOW + 1, &f.source, &marker);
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
    f.ring.ingest(NOW + 2, &f.source, &batch);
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
    f.ring.ingest(NOW + 1, &f.source, &batch);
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
    assert_eq!((report.stored, report.folded, report.dropped), (0, 1, 0));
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
        assert_eq!(f.ring.delta_total(prefix, "bytes"), Some(total), "{prefix}");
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
    let limits = narrow(8, 8, 1).with_overflow(1, 2, 1000).unwrap();
    let mut f = Fixture::new(limits);
    f.source = Source::new(1, labels(&[("node", "n1")]));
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
        ("us", "__other__", 8),
        ("eu", "__other__", 10),
    ];
    assert_eq!(seen.len(), expected.len(), "{seen:?}");
    for (region, user, total) in expected {
        assert_eq!(seen[&(region.to_owned(), user.to_owned())], total);
    }
}

#[test]
fn overflow_gives_up_peer_labels_before_verified_ones() {
    let limits = narrow(8, 8, 1)
        .with_overflow(1, 16, 1000)
        .and_then(|limits| limits.with_detail(4, 4))
        .unwrap();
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
        f.source = Source::new(value, labels(&[("node", node)]));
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
    assert_eq!(seen, [(1, 2), (2, 2), (4, 2), (8, 2), (48, 1)]);
    assert_eq!(f.ring.delta_total("a", "n"), Some(64));
    // A second name has no room, and says so.
    assert_eq!(f.delta("a/second", "m", 1).dropped, 1);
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
        assert_eq!(cumulative.dropped, 1);
        let gauge = SampleValue::Gauge(GaugeValue::Integer(1));
        assert_eq!(f.send(NOW, scope, "g", &[], UNKNOWN, gauge).dropped, 1);
    }
    assert_eq!(f.ring.stats().cardinality_dropped, 6);
    assert_eq!(f.ring.delta_total("", "n"), Some(32));
}

#[test]
fn an_ended_series_makes_room_only_when_there_is_none() {
    let mut f = Fixture::new(narrow(1, 8, 8));
    f.send(NOW, "a", "old", &[], since(1), integer(1));
    assert_eq!(
        f.send(NOW, "b", "new", &[], since(1), integer(2)).dropped,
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
    assert_eq!(f.delta("a", "n", 1).dropped, 1);
    assert!(NonNegativeFinite::new(-1.0).is_none());
    let float =
        |value| SampleValue::Counter(CounterValue::Float(NonNegativeFinite::new(value).unwrap()));
    assert_eq!(f.send(NOW, "a", "f", &[], DELTA, float(f64::MAX)).stored, 1);
    assert_eq!(
        f.send(NOW, "a", "f", &[], DELTA, float(f64::MAX)).dropped,
        1
    );
    assert_eq!(f.ring.stats().range_dropped, 2);
    assert_eq!(f.total(f.only("a", false, "n")), u64::MAX);
}

#[test]
fn late_samples_count_within_the_window() {
    let limits = wide().with_times(5000, 5000, 100).unwrap();
    let mut f = Fixture::new(limits);
    f.delta("a", "n", 1);
    assert_eq!(
        f.send(NOW - 5000, "a", "n", &[], DELTA, integer(2)).stored,
        1
    );
    assert_eq!(
        f.send(NOW - 5001, "a", "n", &[], DELTA, integer(4)).dropped,
        1
    );
    assert_eq!(
        f.send(NOW + 100, "a", "n", &[], DELTA, integer(8)).stored,
        1
    );
    assert_eq!(
        f.send(NOW + 101, "a", "n", &[], DELTA, integer(16)).dropped,
        1
    );
    assert_eq!(f.ring.delta_total("", "n"), Some(11));
    let key = f.only("a", false, "n");
    assert_eq!(f.ring.next_in_range(key, 0, NOW - 9000, NOW - 1), Some(1));
    assert_eq!(f.ring.next_in_range(key, 1, NOW, NOW), None);
    // An ordered series has no place for an older value.
    let gauge = |value| SampleValue::Gauge(GaugeValue::Integer(value));
    f.send(NOW, "a", "g", &[], UNKNOWN, gauge(1));
    assert_eq!(f.send(NOW - 1, "a", "g", &[], UNKNOWN, gauge(2)).dropped, 1);
    let stats = f.ring.stats();
    assert_eq!((stats.late_dropped, stats.future_dropped), (2, 1));
}

#[test]
fn the_ring_wraps_and_counts_what_was_not_flushed() {
    let mut f = Fixture::new(wide().with_storage(8, 5).unwrap());
    for value in 1..=12u64 {
        f.delta("a", "n", value);
        if value == 9 {
            assert_eq!(f.ring.seal(), 9);
            f.ring.mark_flushed(4);
        }
    }
    let key = f.only("a", false, "n");
    let values: Vec<u64> = f.counted(key).iter().map(|point| point.1).collect();
    assert_eq!(values, [8, 9, 10, 11, 12]);
    let stats = f.ring.stats();
    // Points 1 to 4 went before the flush, and 5 to 7 after the cursor that it had.
    assert_eq!((stats.evicted_points, stats.unflushed_points), (7, 7));
    assert_eq!(f.ring.first_after(key, 0), Some(0));
    assert_eq!(f.ring.first_after(key, 9), Some(2));
    assert_eq!(f.ring.first_after(key, 12), None);
    // Nobody can have flushed what isn't sealed.
    f.ring.mark_flushed(u64::MAX);
    assert_eq!(f.ring.flushed_cursor(), 9);
    f.delta("a", "n", 13);
    f.delta("a", "n", 14);
    assert_eq!(f.ring.stats().unflushed_points, 7);
    f.delta("a", "n", 15);
    assert_eq!(f.ring.stats().unflushed_points, 8);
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

fn runs(ring: &HotRing, key: u64, index: u32) -> Vec<(i32, u64)> {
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
    let mut f = Fixture::new(narrow(8, 8, 1).with_overflow(4, 4, 1000).unwrap());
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

fn event(seq: u64, scope: &str) -> Event {
    let mut event = Event::new(seq, NOW, scope, "joined", labels(&[("region", "us")])).unwrap();
    event.push_field("viewer", "7").unwrap();
    event
}

#[test]
fn events_are_whole_deduplicated_and_bounded_by_scope() {
    let mut f = Fixture::new(wide().with_events(4, 2).unwrap());
    f.source = Source::new(1, labels(&[("node", "n1")]));
    for (seq, scope) in [(1, "a"), (1, "a"), (2, "a"), (3, "b"), (4, "a")] {
        let mut batch = f.batch();
        batch.push_event(event(seq, scope)).unwrap();
        f.ring.ingest(NOW, &f.source, &batch);
    }
    let stats = f.ring.stats();
    assert_eq!((stats.duplicate_events, stats.evicted_events), (1, 1));
    let keys: Vec<u64> =
        std::iter::successors(f.ring.first_event(), |key| f.ring.next_event(*key)).collect();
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
        let mut batch = f.batch();
        batch.push_event(event(seq, scope)).unwrap();
        assert_eq!(f.ring.ingest(NOW, &f.source, &batch).events_stored, 1);
    }
    assert_eq!(f.ring.event_count(), 4);
    assert_eq!(f.ring.event_seq(keys[0]), None);
    f.ring.sweep(NOW + 900_001);
    assert_eq!((f.ring.event_count(), f.ring.prefix_count()), (0, 1));
}

#[test]
fn an_event_that_evicts_its_own_child_keeps_its_prefix() {
    let mut f = Fixture::new(wide().with_events(1, 1).unwrap());
    for (seq, scope) in [(1, "a/b"), (2, "a"), (3, "a/b/c"), (4, "a/b")] {
        let mut batch = f.batch();
        batch.push_event(event(seq, scope)).unwrap();
        assert_eq!(f.ring.ingest(NOW, &f.source, &batch).events_stored, 1);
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
        let limits = Limits::new(1_200_000, 24, 4, 3)
            .unwrap()
            .with_storage(24, 1 + random.below(40) as u32)
            .unwrap()
            .with_overflow(3, 3, 1000)
            .unwrap()
            .with_detail(20, 8)
            .unwrap()
            .with_events(16, 5)
            .unwrap()
            .with_emitters(4)
            .unwrap()
            .with_times(30_000, 60_000, 1000)
            .unwrap();
        let before = alloc::live();
        let mut f = Fixture::new(limits);
        let empty = f.ring.memory_bytes();
        let mut accepted: HashMap<(String, String), u64> = HashMap::new();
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
                    dropped += report.dropped as u64;
                    if report.stored + report.folded == 1 {
                        *accepted.entry((scope, name)).or_default() += value;
                    }
                }
                4 => {
                    dropped += f
                        .send(at, &scope, "c", pairs, since(1), integer(value))
                        .dropped as u64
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
                    dropped += f.send(at, &scope, name, pairs, temporality, value).dropped as u64;
                }
                6 => {
                    let end = SampleValue::EndOfSeries;
                    dropped += f.send(at, &scope, "c", pairs, since(1), end).dropped as u64;
                }
                _ => {
                    let seq = random.below(4000);
                    let mut batch = f.batch();
                    batch
                        .push_event(Event::new(seq, at, &scope, "e", labels(pairs)).unwrap())
                        .unwrap();
                    f.ring.ingest(f.now, &f.source, &batch);
                }
            }
            assert!(f.ring.memory_bytes() <= limits.max_bytes);
            assert!(alloc::live() - before <= f.ring.memory_bytes() as i64 + 4096);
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
                let total = f.ring.delta_total(prefix, name).unwrap();
                if prefix.is_empty() {
                    assert_eq!(total, sum, "seed {seed} {name}");
                } else {
                    assert!(total <= sum, "seed {seed} {prefix} {name}");
                }
            }
        }
        // Nothing stays charged once everything went.
        f.ring.sweep(f.now + 100_000);
        assert_eq!((f.ring.series_count(), f.ring.prefix_count()), (0, 1));
        assert_eq!(f.ring.memory_bytes(), empty);
    }
}

/// Limits that leave this many bytes beside the tables.
fn tight(spare: u64, max_series: u32) -> Limits {
    let with = |max_bytes| {
        Limits::new(max_bytes, max_series, 8, 8)
            .and_then(|limits| limits.with_storage(4, 900))
            .and_then(|limits| limits.with_overflow(1, 1, 1000))
            .and_then(|limits| limits.with_detail(0, 0))
            .and_then(|limits| limits.with_events(64, 64))
            .and_then(|limits| limits.with_emitters(1))
            .unwrap()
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
    for at in 0..900 {
        f.now = NOW + at;
        assert_eq!(f.delta("a", "busy", 1).stored, 1);
    }
    assert!(f.ring.stats().evicted_points > 0);
    assert_eq!(f.delta("b", "new", 1).stored, 1);
    let mut batch = f.batch();
    batch.push_event(event(1, "b")).unwrap();
    assert_eq!(f.ring.ingest(f.now, &f.source, &batch).events_stored, 1);
}

#[test]
fn an_event_that_cant_fit_evicts_nothing() {
    let mut f = Fixture::new(tight(12_000, 1));
    for seq in 1..=3 {
        let mut batch = f.batch();
        batch.push_event(event(seq, "a")).unwrap();
        assert_eq!(f.ring.ingest(NOW, &f.source, &batch).events_stored, 1);
    }
    let mut huge = event(4, "a");
    for at in 0..60 {
        huge.push_field(&format!("field{at}"), &"x".repeat(250))
            .unwrap();
    }
    let mut batch = f.batch();
    batch.push_event(huge).unwrap();
    assert_eq!(f.ring.ingest(NOW, &f.source, &batch).events_dropped, 1);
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
    f.source = Source::new(1, labels(&[("node", "n1")]));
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
        assert_eq!(f.ring.delta_total("a", &name), Some(2));
    }
    assert_eq!(f.ring.delta_total("a", "n0"), Some(400));
    // The names are used up, which is counted.
    assert_eq!(f.delta("a/second", "n16", 1).dropped, 1);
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
            f.source = Source::new(node, labels(&[("node", &name), ("region", &region)]));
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
        assert_eq!(f.ring.delta_total("a", &metric), Some(sum), "{metric}");
    }
}

#[test]
fn a_used_up_pool_costs_only_labels_until_it_is_free() {
    let limits = Limits::new(16_000_000, 8, 8, 1)
        .and_then(|limits| limits.with_detail(100, 60))
        .and_then(|limits| limits.with_times(900_000, 10_000, 60_000))
        .unwrap();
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
    for (prefix, sent) in [("a/b", &first), ("a", &second)] {
        for metric in 0..9 {
            let metric = format!("m{metric}");
            let of = |totals: &HashMap<(String, String, String), u64>| -> u64 {
                let named = totals.iter().filter(|((name, _, _), _)| *name == metric);
                named.map(|(_, value)| value).sum()
            };
            assert_eq!(of(&by_node(&f, prefix)), of(sent), "{prefix} {metric}");
        }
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
    let detailed = |max_bytes| {
        let limits = Limits::new(max_bytes, 8, 8, 8).unwrap();
        limits.with_detail(8, 8).unwrap()
    };
    let tables = Fixture::new(detailed(64_000_000)).ring.memory_bytes();
    let mut f = Fixture::new(detailed(tables));
    f.source = Source::new(1, labels(&[("node", "n1")]));
    // There is no room for a prefix or for label detail, but the catch-all of all scopes is reserved.
    for value in [1, 2] {
        assert_eq!(f.delta("a/b", "n", value).folded, 1);
    }
    let key = f.only("", true, "n");
    let other = "__other__".to_owned();
    assert_eq!(f.label_pairs(key), [(other.clone(), other)]);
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
    assert!(limits.with_detail(10, 11).is_none());
}

/// Turn this on with `IngestOutcome::Backpressure` (`/quest/m1/ring-reshape-and-live-hooks.md`). Until then `ingest`
/// remembers a batch before it applies any of it, so what the heap refuses is dropped, and a retry is a duplicate.
const INGEST_IS_TRANSACTIONAL: bool = false;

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
            ring.series_overflow(key).unwrap(),
            counter(ring.series_total(key)),
        );
        for at in 0..ring.series_label_count(key).unwrap() {
            let key_text = ring.series_label_key(key, at).unwrap();
            text += &format!(" {key_text}={}", ring.series_label_value(key, at).unwrap());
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
    let events = std::iter::successors(ring.first_event(), |key| ring.next_event(*key));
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

fn report_text(report: &IngestReport) -> String {
    let IngestReport {
        status,
        stored,
        folded,
        dropped,
        events_stored,
        events_dropped,
    } = report;
    format!("{status:?} {stored} {folded} {dropped} {events_stored} {events_dropped};")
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
    let limits = Limits::new(16_000_000, 8, 4, 2)?
        .with_storage(16, 8)?
        .with_overflow(2, 2, 1000)?
        .with_detail(4, 2)?
        .with_events(4, 2)?
        .with_emitters(2)?;
    HotRing::new(limits, 1, 2)
}

#[test]
fn refused_allocations_drop_samples_but_break_and_leak_nothing() {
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
    let source = Source::new(1, labels(&[("node", "n1")]));
    let empty = small_ring().unwrap().memory_bytes();
    let clean = {
        let (mut ring, batch) = (small_ring().unwrap(), batch(1));
        let before = alloc::allocations();
        let report = ring.ingest(GOLDEN_NOW, &source, &batch);
        let count = alloc::allocations() - before;
        // The golden frame ends a series that the ring has never seen.
        assert_eq!((report.dropped, report.events_dropped), (1, 0));
        (count, dump(&ring))
    };
    assert!(clean.0 > 10);
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        for after in 0..clean.0 {
            let _step = alloc::Step::new("HotRing::ingest", "refused allocation", after);
            alloc::leaks_nothing(|| {
                let (mut ring, batch) = (small_ring().unwrap(), batch(1));
                let before = alloc::live();
                let (report, refused) =
                    alloc::refuse(after, refusal, || ring.ingest(GOLDEN_NOW, &source, &batch));
                assert!(refused > 0);
                if INGEST_IS_TRANSACTIONAL {
                    assert!(report.status != BatchStatus::Applied);
                    assert_eq!((dump(&ring), ring.memory_bytes()), (String::new(), empty));
                    ring.ingest(GOLDEN_NOW, &source, &batch);
                    assert_eq!(dump(&ring), clean.1);
                } else {
                    // Everything is accounted for, and the budget has at least what the heap does.
                    assert_eq!(report.status, BatchStatus::Applied);
                    assert_eq!(report.stored + report.folded + report.dropped, samples);
                    assert_eq!(report.events_stored + report.events_dropped, 1);
                    let after = dump(&ring);
                    let retry = ring.ingest(GOLDEN_NOW, &source, &batch);
                    assert_eq!((retry.status, retry.stored), (BatchStatus::Duplicate, 0));
                    assert_eq!(dump(&ring), after);
                }
                let grown = alloc::live() - before;
                assert!(grown <= (ring.memory_bytes() - empty) as i64 + 4096);
                // The ring goes on, and nothing stays charged once everything went.
                let mut next = Batch::new(RunId::new(1).unwrap(), 1000);
                let sample =
                    MetricSample::new(120, "next", "n", Labels::empty(), DELTA, integer(1));
                next.push_sample(sample.unwrap()).unwrap();
                let report = ring.ingest(120, &source, &next);
                assert_eq!(report.stored + report.folded, 1);
                ring.sweep(10_000_000);
                assert_eq!((ring.series_count(), ring.event_count()), (0, 0));
                assert_eq!((ring.prefix_count(), ring.memory_bytes()), (1, empty));
            });
        }
    }

    // A sweep has nothing to allocate, so it can't fail either.
    let mut ring = small_ring().unwrap();
    ring.ingest(GOLDEN_NOW, &source, &batch(1));
    let ((), refused) = alloc::refuse(0, alloc::Refusal::Onward, || ring.sweep(10_000_000));
    assert_eq!((refused, ring.memory_bytes()), (0, empty));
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
    let source = Source::new(1, Labels::empty());
    let first = ring.ingest(GOLDEN_NOW, &source, &batch);
    let text = report_text(&first) + &dump(&ring);
    let retry = ring.ingest(GOLDEN_NOW, &source, &batch);
    assert_eq!(first.status, BatchStatus::Applied);
    assert_eq!(retry.status, BatchStatus::Duplicate);
    assert_eq!(
        report_text(&first) + &dump(&ring),
        text,
        "a retry changed it"
    );
    assert!(ring.memory_bytes() <= 16_000_000);
    ring.sweep(u64::MAX);
    assert!(ring.memory_bytes() >= empty);
    text
}

#[test]
fn mutated_frames_never_break_the_ring() {
    let golden = golden();
    let text = frame_answer(&golden);
    assert!(text.starts_with("Applied"), "{text}");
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
        .map(|line| line.split(' ').nth(1).unwrap())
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
    parity.write();
}

#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use metrics_wire::{
    Batch, Bounds, BucketLimit, BucketRun, CounterValue, Event, ExpHistogram, Finite, GaugeValue,
    Labels, MetricSample, NonNegativeFinite, RunId, SampleKind, SampleValue, Scale, SeriesKind,
    SketchError, Temporality, WireError, finite_case, hostile_case, strict_case, wire_cases,
};

const MAX_FRAME_BYTES: usize = 1024 * 1024;
const RUN_ID: u128 = 0x0011_2233_4455_6677_8899_aabb_ccdd_eeff;
const SCOPE: &str = "tenant/service";
const UNKNOWN_START: Temporality = Temporality::Cumulative { start_ms: None };

/// The frame that the wasm32 package also has to write and read.
fn golden() -> Vec<u8> {
    let text = include_str!("metrics_wire.hex").trim();
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hexadecimal"))
        .collect()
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

fn typed_sample(
    at: u64,
    scope: &str,
    name: &str,
    labels: Labels,
    temporality: Temporality,
    value: SampleValue,
) -> Result<MetricSample, WireError> {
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
        (SeriesKind::GaugeInt | SeriesKind::GaugeFloat | SeriesKind::UntypedEndOfSeries, _) => None,
        (_, Temporality::Cumulative { start_ms }) => start_ms,
        (_, Temporality::Delta { .. }) => None,
    };
    MetricSample::new_typed(at, scope, name, labels, kind, start_ms, value)
}

fn push(batch: &mut Batch, at: u64, name: &str, temporality: Temporality, value: SampleValue) {
    let labels = labels(&[("status", "200"), ("method", "GET")]);
    let sample = typed_sample(at, SCOPE, name, labels, temporality, value).expect("sample");
    batch.push_sample(sample).expect("room for a sample");
}

fn full_batch() -> Batch {
    let mut batch = Batch::new(RunId::new(RUN_ID).unwrap(), 77);
    let started = Temporality::Cumulative { start_ms: Some(50) };
    let delta = Temporality::Delta { window_ms: 5 };
    let counter = |value| SampleValue::Counter(CounterValue::Integer(value));
    push(
        &mut batch,
        100,
        "requests",
        started,
        counter(9_007_199_254_740_993),
    );
    push(
        &mut batch,
        101,
        "requests",
        started,
        counter(9_007_199_254_740_994),
    );
    let ratio = SampleValue::Counter(CounterValue::Float(NonNegativeFinite::new(1.5).unwrap()));
    push(&mut batch, 103, "ratio", delta, ratio);
    let temperature = SampleValue::Gauge(GaugeValue::Integer(i64::MIN));
    push(&mut batch, 102, "temperature", UNKNOWN_START, temperature);
    let load = SampleValue::Gauge(GaugeValue::Float(finite(-0.0)));
    push(&mut batch, 104, "load", UNKNOWN_START, load);

    let histogram = ExpHistogram::from_runs(
        Scale::new(2).unwrap(),
        BucketLimit::new(37).unwrap(),
        NonNegativeFinite::new(0.25).unwrap(),
        3,
        &[
            BucketRun {
                offset: -8,
                count: 1,
            },
            BucketRun {
                offset: 4095,
                count: 2,
            },
        ],
        &[BucketRun {
            offset: -7,
            count: 4,
        }],
        10,
        finite(12.5),
        Some(Bounds::new(finite(-0.3125), finite(f64::MAX)).unwrap()),
    )
    .expect("histogram");
    push(
        &mut batch,
        105,
        "latency",
        delta,
        SampleValue::Histogram(histogram),
    );
    push(
        &mut batch,
        106,
        "ended",
        UNKNOWN_START,
        SampleValue::EndOfSeries,
    );

    let mut event =
        Event::new(42, 107, SCOPE, "ready", labels(&[("region", "eu")])).expect("event");
    event.push_field("outcome", "ok").expect("field");
    event.push_field("detail", "").expect("empty value");
    batch.push_event(event).expect("room for an event");
    batch
}

fn check_full(batch: &Batch) {
    assert_eq!(batch.run_id(), RUN_ID);
    assert_eq!(batch.batch_id(), 77);
    assert_eq!((batch.sample_count(), batch.event_count()), (7, 1));

    let times = [100, 101, 103, 102, 104, 105, 106];
    let names = [
        "requests",
        "requests",
        "ratio",
        "temperature",
        "load",
        "latency",
        "ended",
    ];
    for index in 0..batch.sample_count() {
        assert_eq!(
            batch.sample_timestamp_ms(index),
            Some(times[index as usize])
        );
        assert_eq!(batch.sample_scope(index), Some(SCOPE));
        assert_eq!(batch.sample_name(index), Some(names[index as usize]));
        // They went in the other way around.
        assert_eq!(batch.sample_label_count(index), Some(2));
        assert_eq!(batch.sample_label_key(index, 0), Some("method"));
        assert_eq!(batch.sample_label_value(index, 0), Some("GET"));
        assert_eq!(batch.sample_label_key(index, 1), Some("status"));
        assert_eq!(batch.sample_label_value(index, 1), Some("200"));
        assert_eq!(batch.sample_label_key(index, 2), None);
    }

    let started = Some(Temporality::Cumulative { start_ms: Some(50) });
    let delta = Some(Temporality::Delta { window_ms: 5 });
    assert!(batch.sample_temporality(0) == started);
    assert!(batch.sample_temporality(2) == delta);
    assert!(batch.sample_temporality(3).is_none());
    assert!(batch.sample_temporality(6).is_none());

    assert!(batch.sample_kind(0) == Some(SampleKind::Counter));
    assert!(batch.sample_kind(3) == Some(SampleKind::Gauge));
    assert!(batch.sample_kind(5) == Some(SampleKind::Histogram));
    assert!(batch.sample_kind(6) == Some(SampleKind::EndOfSeries));
    assert!(matches!(
        batch.sample_counter(1),
        Some(CounterValue::Integer(9_007_199_254_740_994))
    ));
    assert!(matches!(batch.sample_counter(2), Some(CounterValue::Float(it)) if it.get() == 1.5));
    assert!(matches!(
        batch.sample_gauge(3),
        Some(GaugeValue::Integer(i64::MIN))
    ));
    assert!(
        matches!(batch.sample_gauge(4), Some(GaugeValue::Float(it)) if it.get().to_bits() == (-0.0f64).to_bits())
    );

    let histogram = batch.sample_histogram(5).expect("a histogram");
    assert_eq!(
        (
            histogram.scale,
            histogram.max_buckets,
            histogram.zero_count,
            histogram.count
        ),
        (2, 37, 3, 10)
    );
    assert_eq!(
        (histogram.zero_threshold.get(), histogram.sum.get()),
        (0.25, 12.5)
    );
    assert_eq!(histogram.min.map(|it| it.get()), Some(-0.3125));
    assert_eq!(histogram.max.map(|it| it.get()), Some(f64::MAX));
    assert_eq!((histogram.positive_runs, histogram.negative_runs), (2, 1));
    let run = |offset, count| Some(BucketRun { offset, count });
    assert!(batch.sample_positive_run(5, 0) == run(-8, 1));
    assert!(batch.sample_positive_run(5, 1) == run(4095, 2));
    assert!(batch.sample_positive_run(5, 2).is_none());
    assert!(batch.sample_negative_run(5, 0) == run(-7, 4));

    assert_eq!(batch.event_seq(0), Some(42));
    assert_eq!(batch.event_timestamp_ms(0), Some(107));
    assert_eq!(batch.event_scope(0), Some(SCOPE));
    assert_eq!(batch.event_kind(0), Some("ready"));
    assert_eq!(batch.event_label_count(0), Some(1));
    assert_eq!(batch.event_label_key(0, 0), Some("region"));
    assert_eq!(batch.event_label_value(0, 0), Some("eu"));
    assert_eq!(batch.event_field_count(0), Some(2));
    assert_eq!(batch.event_field_key(0, 0), Some("detail"));
    assert_eq!(batch.event_field_value(0, 0), Some(""));
    assert_eq!(batch.event_field_key(0, 1), Some("outcome"));
    assert_eq!(batch.event_field_value(0, 1), Some("ok"));
}

#[test]
fn every_field_survives_the_frame() {
    let batch = full_batch();
    check_full(&batch);
    let frame = batch.encode().expect("a frame");
    assert_eq!(frame, golden(), "the checked-in golden frame is stale");
    let decoded = Batch::decode(&frame).expect("the encoded frame");
    check_full(&decoded);
    assert_eq!(decoded.encode().expect("a frame"), frame);
}

#[test]
fn accessors_give_nothing_for_another_kind_or_index() {
    let batch = full_batch();
    assert!(batch.sample_counter(3).is_none());
    assert!(batch.sample_gauge(0).is_none());
    assert!(batch.sample_histogram(6).is_none());
    assert!(batch.sample_negative_run(0, 0).is_none());
    for index in [7, u32::MAX] {
        assert!(batch.sample_kind(index).is_none());
        assert!(batch.sample_name(index).is_none());
        assert!(batch.event_kind(index).is_none());
    }
    assert!(batch.event_field_value(0, u32::MAX).is_none());
}

#[test]
fn invalid_values_are_refused_where_they_are_made() {
    assert_eq!(RunId::new(0).err(), Some(WireError::Invalid));
    assert!(NonNegativeFinite::new(-1.0).is_none());
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(Finite::new(value).is_none());
    }

    let mut own = labels(&[("b", "2"), ("a", "1")]);
    assert!(own.insert("a", "3") == Err(WireError::NonCanonical));
    assert!(own.insert("", "3") == Err(WireError::Invalid));
    assert!(own.insert("__peer", "spoof") == Err(WireError::Invalid));
    assert!(own.insert("c", "\n") == Err(WireError::Invalid));

    let new = |scope: &str, name: &str, temporality| {
        MetricSample::new(
            5,
            scope,
            name,
            labels(&[]),
            temporality,
            SampleValue::Counter(CounterValue::Integer(1)),
        )
        .err()
    };
    assert!(new("a/../b", "name", UNKNOWN_START) == Some(WireError::Invalid));
    assert!(new("a/.overflow", "name", UNKNOWN_START) == Some(WireError::Invalid));
    assert!(new("a", "", UNKNOWN_START) == Some(WireError::Invalid));
    let empty_window = Temporality::Delta { window_ms: 0 };
    let bad_counter = SampleValue::Counter(CounterValue::Integer(1));
    assert_eq!(
        MetricSample::new(5, "a", "name", Labels::empty(), empty_window, bad_counter).err(),
        Some(WireError::Invalid)
    );
    let later = Temporality::Cumulative { start_ms: Some(6) };
    assert!(new("a", "name", later) == Some(WireError::Invalid));

    assert_eq!(
        Bounds::new(finite(2.), finite(1.)).err(),
        Some(SketchError::InvalidBounds)
    );
    let check = |zeros, runs: &[BucketRun], total| {
        ExpHistogram::from_runs(
            Scale::new(0).unwrap(),
            BucketLimit::new(160).unwrap(),
            NonNegativeFinite::new(0.).unwrap(),
            zeros,
            runs,
            &[],
            total,
            finite(0.),
            None,
        )
    };
    let run = BucketRun {
        offset: 3,
        count: 1,
    };
    assert!(check(u64::MAX, &[run], 0).is_err());
    assert!(
        check(
            0,
            &[BucketRun {
                offset: 1,
                count: 0
            }],
            0
        )
        .is_err()
    );
    assert!(check(0, &[run], 1).is_ok());
    assert!(check(0, &[run, run], 2).is_err());
    for offset in [-1076, 1024] {
        assert!(check(0, &[BucketRun { offset, count: 1 }], 1).is_err());
    }
}

#[test]
fn typed_groups_preserve_end_markers() {
    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    let sample = MetricSample::new_typed(
        5,
        "a",
        "gauge",
        Labels::empty(),
        SeriesKind::GaugeInt,
        None,
        SampleValue::EndOfSeries,
    )
    .expect("typed marker");
    batch.push_sample(sample).expect("marker room");
    assert_eq!(batch.sample_series_kind(0), Some(SeriesKind::GaugeInt));
    assert_eq!(batch.sample_kind(0), Some(SampleKind::EndOfSeries));
    let decoded = Batch::decode(&batch.encode().expect("typed frame")).expect("typed decode");
    assert_eq!(decoded.sample_series_kind(0), Some(SeriesKind::GaugeInt));
    assert_eq!(decoded.sample_kind(0), Some(SampleKind::EndOfSeries));

    let mut cumulative = Batch::new(RunId::new(2).unwrap(), 1);
    cumulative
        .push_sample(
            MetricSample::new_typed(
                100,
                "a",
                "counter",
                Labels::empty(),
                SeriesKind::CumulativeCounterInt,
                Some(50),
                SampleValue::EndOfSeries,
            )
            .expect("cumulative marker"),
        )
        .expect("cumulative marker room");
    assert_eq!(cumulative.sample_start_ms(0), Some(50));
    let encoded = cumulative.encode().expect("cumulative marker frame");
    let decoded = Batch::decode(&encoded).expect("cumulative marker decode");
    assert_eq!(decoded.sample_start_ms(0), Some(50));
}

#[test]
fn every_list_stops_at_its_limit() {
    let mut own = Labels::empty();
    for index in (0..64).rev() {
        assert!(own.insert(&format!("k{index:02}"), "v").is_ok());
    }
    assert!(own.insert("one-more", "v") == Err(WireError::Limit));

    let runs: Vec<_> = (0..=160)
        .map(|offset| BucketRun { offset, count: 1 })
        .collect();
    let histogram = |n| {
        ExpHistogram::from_runs(
            Scale::new(0).unwrap(),
            BucketLimit::new(160).unwrap(),
            NonNegativeFinite::new(0.0).unwrap(),
            0,
            &[],
            &runs[..n],
            n as u64,
            finite(0.0),
            None,
        )
    };
    let mut one = Batch::new(RunId::new(1).unwrap(), 1);
    push(
        &mut one,
        1,
        "h",
        UNKNOWN_START,
        SampleValue::Histogram(histogram(160).unwrap()),
    );
    check_round_trip(&one);
    assert!(histogram(161).is_err());

    let event = || Event::new(1, 1, "a", "kind", Labels::empty()).expect("event");
    let mut full = event();
    for index in 0..64 {
        assert!(full.push_field(&format!("k{index:02}"), "value").is_ok());
    }
    assert!(full.push_field("k64", "value") == Err(WireError::Limit));

    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    for index in 0..1024 {
        push(
            &mut batch,
            index,
            "name",
            UNKNOWN_START,
            SampleValue::EndOfSeries,
        );
        assert!(batch.push_event(event()).is_ok());
    }
    assert!(batch.push_event(event()) == Err(WireError::Limit));
    let one_more = MetricSample::new(
        1,
        "a",
        "name",
        Labels::empty(),
        UNKNOWN_START,
        SampleValue::EndOfSeries,
    )
    .expect("sample");
    assert!(batch.push_sample(one_more) == Err(WireError::Limit));
    assert_eq!((batch.sample_count(), batch.event_count()), (1024, 1024));
    let decoded = Batch::decode(&batch.encode().expect("a frame")).expect("a batch");
    assert_eq!(decoded.sample_label_key(1023, 63), None);
    assert_eq!(decoded.sample_timestamp_ms(1023), Some(1023));
}

#[test]
fn a_batch_over_the_byte_budget_is_refused_and_stays_usable() {
    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    let value = "v".repeat(256);
    for seq in 0..128 {
        let mut event = Event::new(seq, 1, "a", "kind", Labels::empty()).expect("event");
        for field in 0..64 {
            event
                .push_field(&format!("k{field:02}"), &value)
                .expect("field");
        }
        batch.push_event(event).expect("event");
    }
    assert!(matches!(batch.encode(), Err(WireError::Limit)));
    assert_eq!(batch.event_count(), 128);
}

#[test]
fn recorded_interpreter_cases_match() {
    for line in include_str!("../rattle/metrics_wire/mir/cases.txt").lines() {
        let mut parts = line.split(' ');
        let name = parts.next().expect("a name");
        let input = parts.next().expect("an input");
        let answer: u64 = parts.next().expect("an answer").parse().expect("a number");
        let data: Vec<u8> = (0..input.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&input[at..at + 2], 16).expect("hexadecimal"))
            .collect();
        let run = match name {
            "wire_cases" => wire_cases,
            "hostile_case" => hostile_case,
            "finite_case" => finite_case,
            "strict_case" => strict_case,
            _ => panic!("no case is called {name}"),
        };
        assert_eq!(run(&data), answer, "{line}");
    }
}

// All the values have the same four-byte suffix. Cross full index blocks
// in both directions and exercise UTF-8 on either side of the storage boundary.
fn colliding_groups() -> Vec<u8> {
    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    let pairs: Vec<_> = (0..512)
        .map(|i| {
            let key = if i == 511 {
                "é".repeat(64)
            } else {
                "é".into()
            };
            let size = if i == 511 { 384 } else { 23 + i % 3 };
            let value = format!("東京{i:03}{}-end", "x".repeat(size - key.len() - 13));
            (key, value)
        })
        .collect();
    let point = |i: usize| {
        let (key, value) = &pairs[i];
        MetricSample::new_typed(
            1,
            SCOPE,
            "name",
            labels(&[(key, value)]),
            SeriesKind::GaugeInt,
            None,
            SampleValue::Gauge(GaugeValue::Integer(i as i64)),
        )
        .unwrap()
    };
    for i in 0..512 {
        assert_eq!(batch.push_series(point(i)).unwrap(), i as u32);
    }
    for i in (256..512).rev() {
        assert_eq!(batch.push_series(point(i)).unwrap(), i as u32);
    }
    batch = Batch::decode(&batch.encode().unwrap()).unwrap();
    for i in (0..256).rev() {
        assert_eq!(batch.push_series(point(i)).unwrap(), i as u32);
    }
    for (i, (key, value)) in pairs.iter().enumerate() {
        let at = 2 * i as u32;
        assert_eq!(batch.sample_label_key(at, 0), Some(key.as_str()));
        assert_eq!(batch.sample_label_value(at, 0), Some(value.as_str()));
    }
    batch.encode().unwrap()
}

#[test]
fn hostile_frames_are_refused_or_read_back_the_same() {
    let golden = golden();
    let mut cases = vec![
        Vec::new(),
        b"MW01".to_vec(),
        colliding_groups(),
        vec![0xff; MAX_FRAME_BYTES + 1],
    ];
    let rng = &mut fuzz::Rng::new(1);
    for length in (0..128).map(|it| (it * 37) % 1025) {
        cases.push((0..length).map(|_| rng.next() as u8).collect());
    }
    for cut in 0..golden.len() {
        assert!(
            FRAME_HEAP
                .check(cut, || Batch::decode(&golden[..cut]))
                .is_err(),
            "cut at {cut}"
        );
    }
    let trailing = [&golden[..], &[0]].concat();
    assert!(matches!(
        FRAME_HEAP.check(trailing.len(), || Batch::decode(&trailing)),
        Err(WireError::Invalid)
    ));
    for index in 0..golden.len() {
        for flip in [1, 0x5a, 0x80, 0xff] {
            let mut mutated = golden.clone();
            mutated[index] ^= flip;
            cases.push(mutated);
        }
    }
    cases.extend(malformed().into_iter().map(|(_, frame, _)| frame));
    for data in &cases {
        frame_answer(data);
    }
    fuzz::cases("wire mutations", 3000, |rng| {
        frame_answer(&fuzz::mutate(rng, &golden));
    });

    // wasm32 answers all of these too, and mutations of frames that aren't as full.
    let mut parity = fuzz::Parity::new();
    let mut add = |data: &[u8]| parity.add("frame", data, &frame_answer(data));
    cases.iter().for_each(|data| add(data));
    let mut seeded = Seeded::new();
    let frames: Vec<_> = (0..32).map(|_| seeded.batch().encode().unwrap()).collect();
    let rng = &mut fuzz::Rng::new(2);
    for _ in 0..fuzz::iterations(1000) {
        let frame = match rng.below(2) {
            0 => &golden,
            _ => rng.pick(&frames),
        };
        add(&fuzz::mutate(rng, frame));
    }
    parity.write();
}

/// A delta histogram end marker takes 136 heap bytes for two on the wire. Later
/// groups, events and points keep their own minimum bytes even on truncation.
/// Repeated references to long strings can cost more, up to the decoded budget.
const FRAME_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 136 / 2,
    fixed: 0,
};

/// An accepted frame is the one that `encode` writes, except that a magnitude or an empty sum may be a negative zero.
fn assert_canonical(data: &[u8], frame: &[u8]) {
    assert_eq!(data.len(), frame.len());
    for at in 0..data.len() {
        let is_sign_of_zero = at >= 7
            && (data[at], frame[at]) == (0x80, 0)
            && data[at - 7..at].iter().all(|it| *it == 0);
        assert!(data[at] == frame[at] || is_sign_of_zero, "byte {at}");
    }
}

#[test]
fn the_densest_frames_fit_the_heap_limit() {
    let end = |name: &str, labels: &[(&str, &str)], kind| {
        let labels = self::labels(labels);
        MetricSample::new_typed(1, "a", name, labels, kind, None, SampleValue::EndOfSeries).unwrap()
    };
    let check = |batch: Batch| {
        let frame = batch.encode().unwrap();
        FRAME_HEAP
            .check(frame.len(), || Batch::decode(&frame))
            .unwrap();
    };
    for count in [1, 2, 3, 5, 9, 17, 33, 64, 513, 1024] {
        let names: Vec<_> = (0..count).map(|at| format!("{at:x}")).collect();
        let new = || Batch::new(RunId::new(1).unwrap(), 1);
        let (mut points, mut groups, mut events) = (new(), new(), new());
        let empty = new().encode().unwrap().len();
        for name in &names {
            let kind = SeriesKind::DeltaHistogram { window_ms: 1 };
            points.push_sample(end("a", &[], kind)).unwrap();
            groups
                .push_sample(end("a", &[("k", name)], SeriesKind::GaugeInt))
                .unwrap();
            let mut event = Event::new(1, 1, "a", "a", labels(&[("a", name)])).unwrap();
            event.push_field("a", "a").unwrap();
            events.push_event(event).unwrap();
        }
        // Past the empty frame's header come the dictionary of "a" and the number of groups, which claims all there is.
        let frame = points.encode().unwrap();
        let (head, rest) = frame.split_at(empty);
        assert_eq!(rest[0], 1);
        let claimed = fuzz::varint((rest.len() as u64 - 1) / 6);
        let hostile = [head, &claimed, &rest[1..]].concat();
        // Six bytes per claimed group leave too little for the nested
        // histogram list. Only the groups and their index (128 + 4) fit.
        let reservation = fuzz::HeapLimit {
            per_byte: (128usize + 4).div_ceil(6),
            fixed: 0,
        };
        let read = reservation.check(hostile.len(), || Batch::decode(&hostile));
        assert!(read.is_err() || claimed == [1]);
        [points, groups, events].into_iter().for_each(check);
        if count <= 64 {
            let (mut wide, mut event) =
                (new(), Event::new(1, 1, "a", "a", Labels::empty()).unwrap());
            let pairs: Vec<_> = names.iter().map(|name| (&name[..], "a")).collect();
            wide.push_sample(end("a", &pairs, SeriesKind::GaugeInt))
                .unwrap();
            check(wide);
            for name in &names {
                event.push_field(name, "a").unwrap();
            }
            let mut wide = new();
            wide.push_event(event).unwrap();
            check(wide);
        }
    }
}

/// What a frame reads as, or its error. A batch has to survive its own frame.
fn frame_answer(data: &[u8]) -> String {
    let (hostile, decoded) =
        FRAME_HEAP.check(data.len(), || (hostile_case(data), Batch::decode(data)));
    match decoded {
        Err(error) => {
            assert!((1..=8).contains(&hostile) && error != WireError::Allocation);
            format!("{error:?}")
        }
        Ok(batch) => {
            assert!(hostile & 0x100 != 0);
            let frame = check_round_trip(&batch);
            assert_canonical(data, &frame);
            frame.iter().map(|it| format!("{it:02x}")).collect()
        }
    }
}

#[test]
fn refused_allocations_change_and_leak_nothing() {
    let is_refusal = |error: &WireError| *error == WireError::Allocation;
    let sample = |name: &str, value| {
        let labels = labels(&[("status", "200"), ("method", "GET")]);
        MetricSample::new(9, SCOPE, name, labels, UNKNOWN_START, value).unwrap()
    };
    let integer = |value| SampleValue::Counter(CounterValue::Integer(value));
    let event = || {
        let mut event = Event::new(1, 2, SCOPE, "ready", labels(&[("region", "eu")])).unwrap();
        event.push_field("outcome", "ok").unwrap();
        event
    };
    let with_sample = |sample| {
        let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
        batch.push_sample(sample).unwrap();
        dump(&batch)
    };
    let with_event = |event| {
        let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
        batch.push_event(event).unwrap();
        dump(&batch)
    };

    // Labels and events only show what they hold as part of a batch, which consumes them.
    alloc::sweep_opaque(
        "Labels::insert",
        || labels(&[("a", "1"), ("c", "3"), ("d", "4"), ("e", "5")]),
        |labels| labels.insert("b", "long enough to require owned storage"),
        is_refusal,
        |labels| {
            let end = SampleValue::EndOfSeries;
            with_sample(MetricSample::new(1, "s", "n", labels, UNKNOWN_START, end).unwrap())
        },
    );
    alloc::sweep(
        "MetricSample::new",
        || (),
        || labels(&[("a", "1")]),
        |_, labels| MetricSample::new(9, SCOPE, "n", labels, UNKNOWN_START, integer(1)),
        is_refusal,
        |_, sample| sample.map(with_sample),
    );
    alloc::sweep(
        "Event::new",
        || (),
        || labels(&[("a", "1")]),
        |_, labels| Event::new(1, 2, SCOPE, "ready", labels),
        is_refusal,
        |_, event| event.map(with_event),
    );
    alloc::sweep_opaque(
        "Event::push_field",
        event,
        |event| event.push_field("detail", "x"),
        is_refusal,
        with_event,
    );

    let full = |name| {
        move || {
            let mut batch = full_batch();
            // Fill the spare room of each list, so that the next push has to grow it.
            for at in 0..64 {
                push(&mut batch, at, "grown", UNKNOWN_START, integer(at));
                let name = format!("{name}{at}");
                push(&mut batch, at, &name, UNKNOWN_START, integer(at));
                batch.push_event(event()).unwrap();
            }
            for at in 0..64 {
                if batch.group_count().is_power_of_two() {
                    break;
                }
                let name = format!("more{at}");
                push(&mut batch, at, &name, UNKNOWN_START, integer(at));
            }
            for _ in batch.event_count()..batch.event_count().next_power_of_two() {
                batch.push_event(event()).unwrap();
            }
            batch
        }
    };
    alloc::sweep(
        "push_sample to a new series",
        full("m"),
        || sample("another", integer(1)),
        |batch, sample| batch.push_sample(sample),
        is_refusal,
        |batch, _| dump(batch),
    );
    alloc::sweep(
        "push_sample to a known series",
        full("m"),
        || sample("grown", integer(1)),
        |batch, sample| batch.push_sample(sample),
        is_refusal,
        |batch, _| dump(batch),
    );
    alloc::sweep(
        "push_event",
        full("m"),
        event,
        |batch, event| batch.push_event(event),
        is_refusal,
        |batch, _| dump(batch),
    );
    alloc::sweep(
        "encode",
        full_batch,
        || (),
        |batch, _| batch.encode(),
        is_refusal,
        |batch, frame| (dump(batch), frame),
    );
    let golden = golden();
    alloc::sweep(
        "decode",
        || (),
        || (),
        |_, _| Batch::decode(&golden),
        is_refusal,
        |_, batch| batch.map(|it| dump(&it)),
    );
}

/// The digest of `seeded` frames that `metrics_wire.mjs` also has to write.
const CORPUS_DIGEST: u64 = 0x6a98_7b8b_c372_2535;
const SHARED_BATCHES: u64 = 64;

/// Valid batches from a seed. `metrics_wire.mjs` makes the same draws in the same order.
struct Seeded {
    rng: fuzz::Rng,
    bits: u64,
}

impl Seeded {
    fn new() -> Self {
        Seeded {
            rng: fuzz::Rng::from_state(0x9e37_79b9_7f4a_7c15),
            bits: 0,
        }
    }

    fn next(&mut self) -> u64 {
        self.rng.next()
    }

    fn pick(&mut self, below: u64) -> u64 {
        self.rng.below(below)
    }

    /// Include adjacent bit patterns, signed zeros and subnormals.
    fn float(&mut self) -> Finite {
        self.bits = match self.pick(8) {
            0 => 0,
            1 => 1 << 63,
            2 => self.bits ^ 1 << self.pick(52),
            3 => self.bits ^ 0xff << 20,
            4 => self.bits ^ 3 << 30,
            5 => self.bits,
            6 => self.next(),
            _ => 1,
        };
        if self.bits >> 52 & 0x7ff == 0x7ff {
            self.bits ^= 1 << 62;
        }
        finite(f64::from_bits(self.bits))
    }

    fn time(&mut self, last: u64) -> u64 {
        match self.pick(8) {
            0 => 0,
            1 => u64::MAX,
            2 => self.next(),
            3 | 4 => last,
            5 => last.wrapping_sub(self.pick(1000)),
            _ => last.wrapping_add(self.pick(1000)),
        }
    }

    fn labels(&mut self) -> Labels {
        let mut labels = Labels::empty();
        for key in &["a", "b", "c"][..self.pick(4) as usize] {
            let value = format!("v{}", self.pick(10));
            labels.insert(key, &value).expect("label");
        }
        labels
    }

    fn runs(&mut self, scale: i8) -> Vec<BucketRun> {
        let last = (64 << (scale + 4)) - 1;
        let mut offset = self.pick(8) as i32;
        let mut runs = Vec::new();
        for _ in 0..self.pick(5) {
            runs.push(BucketRun {
                offset,
                count: 1 + self.pick(1000),
            });
            if offset == last {
                break;
            }
            offset = match self.pick(3) {
                0 => last,
                _ => (offset + 1 + self.pick(50) as i32).min(last),
            };
        }
        runs
    }

    fn histogram(&mut self) -> ExpHistogram {
        let scale = self.pick(25) as i8 - 4;
        let threshold = NonNegativeFinite::new([0.0, 0.25][self.pick(2) as usize]).unwrap();
        let zeros = self.pick(100);
        let sum = self.float();
        let bounded = self.pick(2) != 0;
        let mut positive = self.runs(scale);
        let mut negative = self.runs(scale);
        // Pin each outermost run to the known endpoint when reporting extrema.
        let bounds = if bounded {
            let last = (64 << (scale + 4)) - 1;
            for runs in [&mut positive, &mut negative] {
                if runs.last().map(|r| r.offset) != Some(last) {
                    runs.push(BucketRun {
                        offset: last,
                        count: 1,
                    });
                }
            }
            Some(Bounds::new(finite(f64::MIN), finite(f64::MAX)).unwrap())
        } else {
            None
        };
        let total = positive
            .iter()
            .chain(&negative)
            .fold(zeros, |sum, r| sum + r.count);
        let sum = if total == 0 { finite(0.) } else { sum };
        ExpHistogram::from_runs(
            Scale::new(scale).unwrap(),
            BucketLimit::new(160).unwrap(),
            threshold,
            zeros,
            &positive,
            &negative,
            total,
            sum,
            bounds,
        )
        .expect("histogram")
    }

    fn batch(&mut self) -> Batch {
        let run_id = u128::from(self.next()) << 64 | u128::from(self.next());
        let mut batch = Batch::new(RunId::new(run_id).unwrap(), self.next());
        let (mut at, mut kind, mut counter) = (self.next(), 0, 0u64);
        for _ in 0..self.pick(24) {
            at = self.time(at);
            if self.pick(3) == 0 {
                kind = self.pick(6);
            }
            let value = match kind {
                0 => {
                    counter = match self.pick(5) {
                        0 => 0,
                        1 => u64::MAX,
                        2 => self.next(),
                        _ => counter.saturating_add(self.pick(1000)),
                    };
                    SampleValue::Counter(CounterValue::Integer(counter))
                }
                1 => SampleValue::Counter(CounterValue::Float(
                    NonNegativeFinite::new(self.float().get().abs()).unwrap(),
                )),
                2 => SampleValue::Gauge(GaugeValue::Integer(match self.pick(4) {
                    0 => i64::MIN,
                    1 => i64::MAX,
                    2 => self.next() as i64,
                    _ => self.pick(2000) as i64 - 1000,
                })),
                3 => SampleValue::Gauge(GaugeValue::Float(self.float())),
                4 => SampleValue::Histogram(self.histogram()),
                _ => SampleValue::EndOfSeries,
            };
            let temporality = match self.pick(3) {
                0 => UNKNOWN_START,
                1 => {
                    let start = self.next();
                    let start = at.checked_add(1).map_or(start, |end| start % end);
                    Temporality::Cumulative {
                        start_ms: Some(start),
                    }
                }
                _ => Temporality::Delta {
                    window_ms: 1 + self.pick(1000),
                },
            };
            let scope = format!("tenant/s{}", self.pick(3));
            let name = format!("m{}", self.pick(5));
            let labels = self.labels();
            let sample = typed_sample(at, &scope, &name, labels, temporality, value);
            batch.push_sample(sample.expect("sample")).expect("room");
        }
        for _ in 0..self.pick(4) {
            let (seq, at) = (self.next(), self.next());
            let scope = format!("tenant/s{}", self.pick(3));
            let kind = format!("k{}", self.pick(3));
            let labels = self.labels();
            let mut event = Event::new(seq, at, &scope, &kind, labels).expect("event");
            for _ in 0..self.pick(4) {
                let key = format!("f{}_{}", self.next(), self.pick(5));
                let value = "\u{e9}".repeat(self.pick(10) as usize);
                event.push_field(&key, &value).expect("field");
            }
            batch.push_event(event).expect("room");
        }
        batch
    }
}

fn exact(value: &Finite) -> u64 {
    value.get().to_bits()
}

fn exact_counter(value: &NonNegativeFinite) -> u64 {
    value.get().to_bits()
}

/// All that a batch says, with floats by their bits.
fn dump(batch: &Batch) -> Vec<String> {
    let sizes: Vec<_> = (0..batch.group_count())
        .map(|i| batch.group_size(i).unwrap())
        .collect();
    let mut lines = vec![format!("{} {} {sizes:?}", batch.run_id(), batch.batch_id())];
    for at in 0..batch.sample_count() {
        let value = match (batch.sample_counter(at), batch.sample_gauge(at)) {
            (Some(CounterValue::Integer(it)), None) => format!("counter {it}"),
            (Some(CounterValue::Float(it)), None) => format!("counter bits {}", exact_counter(&it)),
            (None, Some(GaugeValue::Integer(it))) => format!("gauge {it}"),
            (None, Some(GaugeValue::Float(it))) => format!("gauge bits {}", exact(&it)),
            _ => match batch.sample_histogram(at) {
                Some(it) => format!(
                    "histogram {} {} {} {} {} {} {:?} {:?} {:?} {:?}",
                    it.scale,
                    it.max_buckets,
                    exact(&it.zero_threshold),
                    it.zero_count,
                    it.count,
                    exact(&it.sum),
                    it.min.as_ref().map(exact),
                    it.max.as_ref().map(exact),
                    (0..it.positive_runs)
                        .map(|run| batch.sample_positive_run(at, run).expect("a run"))
                        .map(|run| (run.offset, run.count))
                        .collect::<Vec<_>>(),
                    (0..it.negative_runs)
                        .map(|run| batch.sample_negative_run(at, run).expect("a run"))
                        .map(|run| (run.offset, run.count))
                        .collect::<Vec<_>>(),
                ),
                None => {
                    assert!(batch.sample_kind(at) == Some(SampleKind::EndOfSeries));
                    "end".to_owned()
                }
            },
        };
        let temporality = match batch.sample_temporality(at) {
            Some(Temporality::Cumulative { start_ms }) => format!("since {start_ms:?}"),
            Some(Temporality::Delta { window_ms }) => format!("over {window_ms}"),
            None => "typed".to_owned(),
        };
        let labels: Vec<_> = (0..batch.sample_label_count(at).expect("a sample"))
            .map(|it| {
                (
                    batch.sample_label_key(at, it),
                    batch.sample_label_value(at, it),
                )
            })
            .collect();
        lines.push(format!(
            "{:?} {:?} {:?} {labels:?} {temporality} {value}",
            batch.sample_timestamp_ms(at),
            batch.sample_scope(at),
            batch.sample_name(at),
        ));
    }
    for at in 0..batch.event_count() {
        let labels: Vec<_> = (0..batch.event_label_count(at).expect("an event"))
            .map(|it| {
                (
                    batch.event_label_key(at, it),
                    batch.event_label_value(at, it),
                )
            })
            .collect();
        let fields: Vec<_> = (0..batch.event_field_count(at).expect("an event"))
            .map(|it| {
                (
                    batch.event_field_key(at, it),
                    batch.event_field_value(at, it),
                )
            })
            .collect();
        lines.push(format!(
            "{:?} {:?} {:?} {:?} {labels:?} {fields:?}",
            batch.event_seq(at),
            batch.event_timestamp_ms(at),
            batch.event_scope(at),
            batch.event_kind(at),
        ));
    }
    lines
}

fn check_round_trip(batch: &Batch) -> Vec<u8> {
    let frame = batch.encode().expect("a frame");
    let decoded = Batch::decode(&frame).expect("its own frame");
    assert_eq!(dump(&decoded), dump(batch));
    assert_eq!(decoded.encode().expect("a frame"), frame);
    frame
}

#[test]
fn seeded_batches_round_trip() {
    let mut seeded = Seeded::new();
    let mut digest = 0xcbf2_9ce4_8422_2325_u64;
    for index in 0..4096 {
        let frame = check_round_trip(&seeded.batch());
        for byte in frame {
            digest = (digest ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
        if index + 1 == SHARED_BATCHES {
            assert_eq!(digest, CORPUS_DIGEST, "got {digest:#x}");
        }
    }
    // All 4,096 v4 frames from 9ba91b8, including the Rust-only suffix.
    assert_eq!(digest, 0xec69_2ef0_8d86_bb5d);
}

/// Reads the values back through the accessors instead of trusting `==`.
#[test]
fn columns_keep_their_extremes() {
    let ends = |times: &[u64]| {
        let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
        for at in times {
            push(
                &mut batch,
                *at,
                "m",
                UNKNOWN_START,
                SampleValue::EndOfSeries,
            );
        }
        batch
    };
    const MAX: u64 = u64::MAX;
    for times in [
        &[10, 5, 5][..],
        &[10, 5, 5, 6, 4, 4, 9],
        &[5, 10, 10, 3, 3],
        &[0, MAX, 0, MAX, MAX, 0, 0],
        &[MAX, 0, 1, 2, MAX, MAX - 1, MAX - 2],
        &[MAX, MAX, 1 << 63, 0, 1 << 63],
    ] {
        let decoded = Batch::decode(&check_round_trip(&ends(times))).expect("a batch");
        let got: Vec<_> = (0..decoded.sample_count())
            .map(|it| decoded.sample_timestamp_ms(it).expect("a sample"))
            .collect();
        let mut expected = times.to_vec();
        expected.sort_unstable();
        assert_eq!(got, expected);
    }

    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    let bits = [
        1.0f64.to_bits(),
        // Change individual bytes, then the exponent and sign.
        1.0f64.to_bits() ^ 0xff << 20,
        1.0f64.to_bits() ^ 0x3c << 20,
        1.0f64.to_bits() ^ 1,
        1 << 63,
        0,
        0,
        1 << 63,
        1,
        f64::MAX.to_bits(),
        f64::MIN.to_bits(),
    ];
    for bits in bits {
        let value = finite(f64::from_bits(bits));
        let value = SampleValue::Gauge(GaugeValue::Float(value));
        push(&mut batch, 1, "m", UNKNOWN_START, value);
    }
    let decoded = Batch::decode(&check_round_trip(&batch)).expect("a batch");
    for (index, bits) in bits.into_iter().enumerate() {
        let Some(GaugeValue::Float(value)) = decoded.sample_gauge(index as u32) else {
            panic!("no float at {index}");
        };
        assert_eq!(value.get().to_bits(), bits);
    }

    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    let integers = [i64::MIN, i64::MAX, -1, 0, 1, i64::MIN];
    for value in integers {
        let value = SampleValue::Gauge(GaugeValue::Integer(value));
        push(&mut batch, 1, "m", UNKNOWN_START, value);
    }
    let decoded = Batch::decode(&check_round_trip(&batch)).expect("a batch");
    for (index, integer) in integers.into_iter().enumerate() {
        let got = decoded.sample_gauge(index as u32);
        assert!(matches!(got, Some(GaugeValue::Integer(it)) if it == integer));
    }
}

#[test]
fn a_full_dictionary_round_trips() {
    // Two strings for the scope and name, 64 keys, and a value for every label.
    let build = |values: usize| {
        let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
        for first in (0..values).step_by(64) {
            let mut labels = Labels::empty();
            for index in first..values.min(first + 64) {
                let (key, value) = (format!("k{:02}", index % 64), format!("v{index}"));
                labels.insert(&key, &value).expect("label");
            }
            let end = SampleValue::EndOfSeries;
            let sample = MetricSample::new(1, "s", "n", labels, UNKNOWN_START, end);
            batch.push_sample(sample.expect("sample")).expect("room");
        }
        batch
    };
    check_round_trip(&build(4096 - 66 - 1));
    check_round_trip(&build(4096 - 66));
    assert!(matches!(build(4096 - 65).encode(), Err(WireError::Limit)));
}

/// `events` full events and one whose values share `spare` bytes.
fn padded(events: u64, width: usize, spare: usize) -> Batch {
    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    for seq in 0..=events {
        let mut event = Event::new(seq, 1, "a", "kind", Labels::empty()).expect("event");
        for field in 0..64 {
            let width = match seq == events {
                true => spare.saturating_sub(field * 256).min(256),
                false => width,
            };
            event
                .push_field(&format!("k{field:02}"), &"v".repeat(width))
                .expect("field");
        }
        batch.push_event(event).expect("event");
    }
    batch
}

/// The most spare bytes that still have a frame.
fn largest(events: u64, width: usize) -> usize {
    let (mut fits, mut over) = (0, 64 * 256);
    assert!(padded(events, width, fits).encode().is_ok());
    assert!(matches!(
        padded(events, width, over).encode(),
        Err(WireError::Limit)
    ));
    while fits + 1 < over {
        let middle = (fits + over) / 2;
        match padded(events, width, middle).encode() {
            Ok(_) => fits = middle,
            Err(error) => {
                assert!(error == WireError::Limit);
                over = middle;
            }
        }
    }
    fits
}

#[test]
fn frames_right_at_the_byte_limits_round_trip() {
    // Long values fill the frame first.
    let frame = check_round_trip(&padded(63, 256, largest(63, 256)));
    assert_eq!(frame.len(), MAX_FRAME_BYTES);

    // Empty ones cost the decoder more than their bytes: 83 a field, 189 an event and 71 for the
    // other lists, all by `DecodeBudget`.
    let decoded = |events: usize, spare: usize| {
        let strings = 3 * (24 + 16) + "a".len() + "kind".len() + "k00".len();
        let event = 128 + 17 + 20 + 24 + 24 + 64 * (48 + 19 + 16);
        strings + 63 * (24 + 16 + "k00".len()) + 3 * 24 + (events + 1) * event + spare
    };
    let events = (2 * MAX_FRAME_BYTES - decoded(0, 0)) / (decoded(1, 0) - decoded(0, 0)) - 1;
    let spare = largest(events as u64, 0);
    let frame = check_round_trip(&padded(events as u64, 0, spare));
    assert!(frame.len() < MAX_FRAME_BYTES);
    assert_eq!(decoded(events, spare), 2 * MAX_FRAME_BYTES);
}

#[test]
fn interleaved_series_keep_first_use_order_and_markers() {
    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    let mut add = |at, scope: &str, name: &str, region: &str, t, value| {
        let labels = labels(&[("region", region)]);
        let sample = typed_sample(at, scope, name, labels, t, value).expect("valid");
        batch.push_sample(sample).expect("push");
    };
    let n = |n| SampleValue::Counter(CounterValue::Integer(n));
    let end = || SampleValue::EndOfSeries;
    add(10, "ab", "a", "a", UNKNOWN_START, n(500));
    add(11, "a", "a", "a", UNKNOWN_START, end());
    add(12, "ab", "abc", "a", UNKNOWN_START, end());
    add(13, "ab", "a", "a", UNKNOWN_START, end());
    add(14, "ab", "a", "ab", UNKNOWN_START, end());
    add(
        15,
        "ab",
        "a",
        "a",
        Temporality::Cumulative { start_ms: Some(0) },
        end(),
    );
    add(
        16,
        "ab",
        "a",
        "a",
        Temporality::Delta { window_ms: 1 },
        end(),
    );
    add(
        17,
        "ab",
        "a",
        "a",
        Temporality::Delta { window_ms: 2 },
        end(),
    );
    add(18, "ab", "a", "a", UNKNOWN_START, n(800));
    add(19, "a", "a", "a", UNKNOWN_START, n(3));
    add(
        20,
        "ab",
        "a",
        "a",
        UNKNOWN_START,
        SampleValue::Gauge(GaugeValue::Integer(-3)),
    );

    assert_eq!(batch.group_count(), 7);
    assert_eq!(batch.group_size(0), Some(2));
    assert_eq!(batch.group_size(1), Some(1));
    assert_eq!(batch.group_size(7), None);
    let times: Vec<_> = (0..batch.sample_count())
        .map(|i| batch.sample_timestamp_ms(i).unwrap())
        .collect();
    assert_eq!(times, [10, 18, 11, 12, 13, 15, 16, 17, 14, 19, 20]);
    let frame = check_round_trip(&batch);
    // The scope, name, label values and keys collide by prefix or repeat across roles.
    assert_eq!(frame[22], 4);
}

fn header() -> Vec<u8> {
    let mut bytes = b"MW01\x04".to_vec();
    bytes.extend([0; 15]);
    bytes.push(1); // Non-zero run ID.
    bytes.push(0); // batch ID.
    bytes
}

fn frame(dictionary: &[&str], body: &[u8]) -> Vec<u8> {
    let mut bytes = header();
    bytes.extend(fuzz::varint(dictionary.len() as u64));
    for text in dictionary {
        bytes.extend(fuzz::varint(text.len() as u64));
        bytes.extend(text.as_bytes());
    }
    bytes.extend(body);
    bytes
}

/// One untyped end marker of the series `n` in the scope `s`, and no event.
const ONE_END: [u8; 8] = [1, 0, 1, 0, 8, 1, 0, 0];

/// Frames that each break one rule, with the error that names it.
fn malformed() -> Vec<(&'static str, Vec<u8>, WireError)> {
    use WireError::{Invalid, Limit, NonCanonical, Truncated};
    let end = &ONE_END;
    let mut cases = vec![
        ("an empty entry", frame(&["s", "n", ""], end), Invalid),
        ("a NUL", frame(&["s", "n", "a\0b"], end), Invalid),
        ("a control", frame(&["s", "n", "a\u{85}"], end), Invalid),
        (
            "an unused entry",
            frame(&["s", "n", "x"], end),
            NonCanonical,
        ),
        ("no use at all", frame(&["s"], &[0, 0]), NonCanonical),
        (
            "entries in another order than their use",
            frame(&["n", "s"], &[1, 1, 0, 0, 8, 1, 0, 0]),
            NonCanonical,
        ),
    ];
    // Each list says that it is as long as it may be, and then the frame ends.
    let names = ["s", "n"];
    let histogram = |cap: u64, runs: &[u8]| {
        let mut body = vec![1, 0, 1, 0, 5, 1, 0, 0, 1, 0];
        body.extend(fuzz::varint(cap));
        body.extend([0; 8]); // Threshold.
        body.extend([0, 3]); // Zero and total count.
        body.extend([0; 8 + 2]); // Sum and no bounds.
        body.extend(runs);
        frame(&names, &body)
    };
    cases.extend([
        (
            "no dictionary",
            [header(), vec![0x80, 0x20]].concat(),
            Truncated,
        ),
        ("no groups", frame(&names, &[0x80, 8]), Truncated),
        (
            "no labels",
            frame(&names, &[1, 0, 1, 64, 0, 0, 0]),
            Truncated,
        ),
        (
            "no points",
            frame(&names, &[1, 0, 1, 0, 3, 0x80, 8]),
            Truncated,
        ),
        ("no runs", histogram(160, &[0xa0, 1]), Truncated),
        ("no events", frame(&names, &[0, 0x80, 8]), Truncated),
        (
            "no fields",
            frame(&names, &[0, 1, 0, 0, 0, 1, 0, 64]),
            Truncated,
        ),
        // Three runs on a side that has room for two.
        (
            "more runs than the capacity",
            histogram(2, &[3, 0, 1, 2, 1, 2, 1, 0, 0]),
            Limit,
        ),
    ]);
    cases
}

#[test]
fn each_rule_of_a_frame_has_its_error() {
    let good = frame(&["s", "n"], &ONE_END);
    assert_eq!(frame_answer(&good).len(), good.len() * 2);
    for (name, data, error) in malformed() {
        assert_eq!(Batch::decode(&data).err(), Some(error), "{name}");
    }
}

#[test]
fn a_count_without_its_items_reserves_no_memory() {
    for (name, data, error) in malformed() {
        let (got, held) = alloc::peak(|| Batch::decode(&data).err());
        assert_eq!(got, Some(error), "{name}");
        // Room for the items before it: a short dictionary, its index and one group.
        assert!(held < 1024, "{name}: {held} bytes");
    }
}

#[test]
fn an_end_marker_only_has_a_temporality_in_a_typed_series() {
    let new = |temporality| {
        let end = SampleValue::EndOfSeries;
        MetricSample::new(5, "a", "name", Labels::empty(), temporality, end).err()
    };
    assert_eq!(new(UNKNOWN_START), None);
    for temporality in [
        Temporality::Delta { window_ms: 0 },
        Temporality::Delta { window_ms: 5 },
        Temporality::Cumulative { start_ms: Some(1) },
    ] {
        assert_eq!(new(temporality), Some(WireError::Invalid));
    }
    let typed = |window_ms| {
        let kind = SeriesKind::DeltaCounterInt { window_ms };
        let end = SampleValue::EndOfSeries;
        MetricSample::new_typed(5, "a", "name", Labels::empty(), kind, None, end).err()
    };
    assert_eq!(typed(0), Some(WireError::Invalid));
    assert_eq!(typed(5), None);
}

#[test]
fn malformed_values_are_refused_as_such_without_memory() {
    let long = &*"v".repeat(4097);
    let invalid = Some(WireError::Invalid);
    let mut own = labels(&[("a", "1")]);
    alloc::needs_no_memory(|| {
        for (key, value) in [("", "v"), ("__x", "v"), ("k", ""), ("k", "\n"), ("k", long)] {
            assert_eq!(own.insert(key, value).err(), invalid);
        }
        assert_eq!(own.insert("a", "2").err(), Some(WireError::NonCanonical));
        for (scope, name) in [
            ("", "n"),
            ("a//b", "n"),
            (long, "n"),
            ("a", ""),
            ("a", long),
        ] {
            let integer = SampleValue::Counter(CounterValue::Integer(1));
            let sample = MetricSample::new(5, scope, name, Labels::empty(), UNKNOWN_START, integer);
            assert_eq!(sample.err(), invalid);
            assert_eq!(
                Event::new(1, 1, scope, name, Labels::empty()).err(),
                invalid
            );
        }
    });
    let mut event = Event::new(1, 1, "a", "kind", labels(&[])).unwrap();
    event.push_field("a", "1").unwrap();
    alloc::needs_no_memory(|| {
        for (key, value) in [("", "v"), ("k", "\n"), ("k", &long[..257])] {
            assert_eq!(event.push_field(key, value).err(), invalid);
        }
        let again = event.push_field("a", "2").err();
        assert_eq!(again, Some(WireError::NonCanonical));
    });
}

#[test]
fn a_negative_zero_keeps_its_sign_only_in_a_gauge() {
    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    let minus = NonNegativeFinite::new(-0.).unwrap();
    let counter = SampleValue::Counter(CounterValue::Float(minus));
    push(&mut batch, 1, "counter", UNKNOWN_START, counter);
    let gauge = SampleValue::Gauge(GaugeValue::Float(finite(-0.)));
    push(&mut batch, 1, "gauge", UNKNOWN_START, gauge);
    let mut data = check_round_trip(&batch);
    let zero = data.windows(8).position(|it| it == [0; 8]).unwrap();
    // The run ID begins with zeros, and the counter comes after it.
    let zero = if zero < 22 {
        22 + data[22..].windows(8).position(|it| it == [0; 8]).unwrap()
    } else {
        zero
    };
    data[zero + 7] = 0x80;
    let decoded = Batch::decode(&data).expect("a negative zero");
    assert_eq!(dump(&decoded), dump(&batch));
}

#[test]
fn counter_increments_restart_after_resets_and_markers() {
    let mut batch = Batch::new(RunId::new(1).unwrap(), 0);
    for (at, n) in [Some(300), Some(301), Some(2), Some(2), None, Some(3)]
        .into_iter()
        .enumerate()
    {
        let value = n.map_or(SampleValue::EndOfSeries, |x| {
            SampleValue::Counter(CounterValue::Integer(x))
        });
        let sample = MetricSample::new(at as u64, "s", "s", Labels::empty(), UNKNOWN_START, value)
            .expect("counter");
        batch.push_sample(sample).expect("point");
    }
    let frame = check_round_trip(&batch);
    assert_eq!(Batch::decode(&frame).expect("v4 frame").sample_count(), 6);
}

#[test]
fn malformed_groups_and_overflowing_increments_are_rejected() {
    let decode = |body: &[u8]| {
        let mut bytes = header();
        bytes.extend([1, 1, b's']);
        bytes.extend(body);
        Batch::decode(&bytes).err()
    };
    // A group must contain at least one point.
    assert_eq!(
        decode(&[1, 0, 0, 0, 6, 0, 0]),
        Some(WireError::NonCanonical)
    );
    // Delta kinds require a non-zero window.
    assert_eq!(decode(&[1, 0, 0, 0, 0, 0, 0]), Some(WireError::Invalid));
    // Two groups with the same exact key are not canonical.
    let group = [0, 0, 0, 6, 1, 0, 1, 0];
    let mut duplicate = vec![2];
    duplicate.extend(group);
    duplicate.extend(group);
    duplicate.push(0);
    assert_eq!(decode(&duplicate), Some(WireError::NonCanonical));

    // The last group repeats a key separated by another group.
    let mut separated = vec![3];
    separated.extend(group);
    separated.extend([0, 0, 0, 8, 1, 0]);
    separated.extend(group);
    separated.push(0);
    assert_eq!(decode(&separated), Some(WireError::NonCanonical));

    // One group cannot claim more than the batch point budget.
    let mut over_limit = vec![1, 0, 0, 0, 6, 0x81, 0x08];
    for _ in 0..1025 {
        over_limit.extend([0, 1, 0]);
    }
    over_limit.push(0);
    assert_eq!(decode(&over_limit), Some(WireError::Limit));

    // Decoding is linear and rejects descending timestamps instead of sorting them.
    let mut descending = golden();
    descending[159] = 1;
    assert_eq!(
        Batch::decode(&descending).err(),
        Some(WireError::NonCanonical)
    );
}

#[test]
fn overlong_varints_and_duplicate_dictionary_entries_are_rejected() {
    let mut overlong = header();
    overlong.extend([0x80, 0x00]);
    assert_eq!(
        Batch::decode(&overlong).err(),
        Some(WireError::NonCanonical)
    );

    let mut duplicate = header();
    duplicate.extend([2, 1, b'a', 1, b'a', 0, 0]);
    assert_eq!(
        Batch::decode(&duplicate).err(),
        Some(WireError::NonCanonical)
    );
}

#[test]
fn every_strict_schema_rejection_is_checked_on_a_frame() {
    let mut zero_run = header();
    zero_run[20] = 0;
    assert_eq!(Batch::decode(&zero_run).err(), Some(WireError::Invalid));

    // DeltaCounterFloat with a negative finite payload.
    let mut negative = frame(&["s", "n"], &[1, 0, 1, 0, 1, 1, 1, 0, 1]);
    negative.extend([0, 0, 0, 0, 0, 0, 0xf0, 0xbf, 0]);
    assert_eq!(Batch::decode(&negative).err(), Some(WireError::Invalid));

    // A reserved peer label is rejected by the wire constructor.
    let reserved = frame(
        &["s", "n", "__peer", "spoof"],
        &[1, 0, 1, 1, 2, 3, 8, 1, 0, 0],
    );
    assert_eq!(Batch::decode(&reserved).err(), Some(WireError::Invalid));

    let event_frame = |fields: &[u8], dictionary: &[&str]| {
        let mut body = vec![0, 1, 0, 0, 0, 1, 0];
        body.extend(fields);
        frame(dictionary, &body)
    };
    // Fields must be sorted by key and unique.
    assert_eq!(
        Batch::decode(&event_frame(
            &[2, 2, 1, b'v', 3, 1, b'v'],
            &["s", "kind", "z", "a"]
        ))
        .err(),
        Some(WireError::NonCanonical)
    );
    assert_eq!(
        Batch::decode(&event_frame(
            &[2, 2, 1, b'v', 2, 1, b'v'],
            &["s", "kind", "z"]
        ))
        .err(),
        Some(WireError::NonCanonical)
    );
    assert_eq!(
        Batch::decode(&event_frame(&[1, 2, 1, b'\n'], &["s", "kind", "z"])).err(),
        Some(WireError::Invalid)
    );
}

#[test]
fn the_worst_case_group_count_decodes() {
    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    let scope = format!("tenant/{}", "x".repeat(256));
    for index in 0..1024 {
        let sample = MetricSample::new(
            index,
            &scope,
            &format!("metric/{:04}/{}", 1023 - index, "x".repeat(128)),
            Labels::empty(),
            UNKNOWN_START,
            SampleValue::EndOfSeries,
        )
        .expect("sample");
        batch.push_sample(sample).expect("group room");
    }
    let frame = batch.encode().expect("frame room");
    let decoded = Batch::decode(&frame).expect("worst-case groups decode");
    assert_eq!(decoded.group_count(), 1024);
    assert_eq!(decoded.sample_count(), 1024);
}

#[test]
fn repeated_dictionary_references_exhaust_the_decoded_budget_on_both_paths() {
    let mut bytes = header();
    let scope = "x".repeat(4096);
    bytes.extend([2, 128, 32]);
    bytes.extend(scope.as_bytes());
    bytes.extend([1, b'k', 0, 128, 4]); // No groups and 512 events.
    let mut batch = Batch::new(RunId::new(1).unwrap(), 0);
    for _ in 0..512 {
        bytes.extend([0, 0, 0, 1, 0, 0]);
        batch
            .push_event(Event::new(0, 0, &scope, "k", Labels::empty()).expect("event"))
            .expect("room");
    }
    assert!(bytes.len() < 8192);
    assert!(matches!(Batch::decode(&bytes), Err(WireError::Limit)));
    assert!(matches!(batch.encode(), Err(WireError::Limit)));
}

#[test]
fn decoded_point_charges_cover_each_mir_layout() {
    use SeriesKind::*;
    for (kind, width) in [
        (DeltaCounterInt { window_ms: 1 }, 40),
        (DeltaCounterFloat { window_ms: 1 }, 40),
        (DeltaHistogram { window_ms: 1 }, 136),
        (CumulativeCounterInt, 40),
        (CumulativeCounterFloat, 40),
        (CumulativeHistogram, 136),
        (GaugeInt, 24),
        (GaugeFloat, 24),
        (UntypedEndOfSeries, 8),
    ] {
        // An end marker occupies the full typed slot with no runs on the heap.
        let measure = |count| {
            let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
            for at in 0..count {
                batch
                    .push_sample(
                        MetricSample::new_typed(
                            at,
                            "s",
                            "n",
                            Labels::empty(),
                            kind,
                            None,
                            SampleValue::EndOfSeries,
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            let frame = batch.encode().unwrap();
            let before = alloc::live();
            let (decoded, peak) = alloc::peak(|| Batch::decode(&frame).unwrap());
            let held = alloc::live() - before;
            assert_eq!(decoded.sample_count() as u64, count);
            assert!(peak <= 2 * MAX_FRAME_BYTES as i64);
            held
        };
        assert_eq!(measure(1024) - measure(1), 1023 * width, "{kind:?}");
        // Fill the remaining budget to the byte. The dictionary already has "a".
        // Group + labels and points headers, two string references, one new name.
        let extra = 132 + 2 * 24 + 2 * 17 + 41 + 1024 * width;
        let fixed = 3 * 24 + 41 + 44 + 64 * 43 + extra;
        let event = 128 + 17 + 20 + 24 + 24 + 64 * (48 + 19 + 16);
        let room = 2 * MAX_FRAME_BYTES as i64 - fixed;
        let build = |spare| {
            let mut batch = padded((room / event - 1) as u64, 0, spare);
            let first = MetricSample::new_typed(
                0,
                "a",
                "n",
                Labels::empty(),
                kind,
                None,
                SampleValue::EndOfSeries,
            )
            .unwrap();
            let index = batch.push_series(first).unwrap();
            for at in 1..1024 {
                batch
                    .push_point(index, at, None, SampleValue::EndOfSeries)
                    .unwrap();
            }
            batch.encode()
        };
        let spare = (room % event) as usize;
        let frame = build(spare).unwrap();
        alloc::bounded(frame.len(), 2 * MAX_FRAME_BYTES, || Batch::decode(&frame)).unwrap();
        assert!(matches!(build(spare + 1), Err(WireError::Limit)));
    }
}

#[test]
fn stable_group_handles_match_first_use_even_after_decode_and_more_insertions() {
    let mut rng = fuzz::Rng::new(31);
    let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
    let mut order = Vec::new();
    let mut expected = Vec::<Vec<(u64, i64)>>::new();
    let value = |i| SampleValue::Gauge(GaugeValue::Integer(i));
    for i in 0..1024 {
        let key = rng.below(251);
        let time = rng.below(4);
        let group = order.iter().position(|old| *old == key).unwrap_or_else(|| {
            order.push(key);
            expected.push(vec![]);
            order.len() - 1
        });
        if expected[group].is_empty() || rng.one_in(2) {
            let sample = MetricSample::new_typed(
                time,
                "s",
                &key.to_string(),
                Labels::empty(),
                SeriesKind::GaugeInt,
                None,
                value(i),
            )
            .unwrap();
            assert_eq!(batch.push_series(sample).unwrap() as usize, group);
        } else {
            batch
                .push_point(group as u32, time, None, value(i))
                .unwrap();
        }
        expected[group].push((time, i));
        assert_eq!(batch.sample_count(), i as u32 + 1);
        if i % 51 == 0 {
            batch = Batch::decode(&batch.encode().unwrap()).unwrap();
            let before = batch.encode().unwrap();
            assert_eq!(
                batch.push_point(group as u32, time, Some(0), value(i)),
                Err(WireError::Invalid)
            );
            assert_eq!(
                batch.push_point(
                    group as u32,
                    time,
                    None,
                    SampleValue::Counter(CounterValue::Integer(0))
                ),
                Err(WireError::NonCanonical)
            );
            assert_eq!(
                batch.push_point(u32::MAX, time, None, value(i)),
                Err(WireError::Invalid)
            );
            assert_eq!(before, batch.encode().unwrap());
        }
    }
    assert_eq!(
        batch.push_point(0, 0, None, value(0)),
        Err(WireError::Limit)
    );
    let mut index = 0;
    for (key, mut points) in order.into_iter().zip(expected) {
        points.sort_by_key(|p| p.0);
        for (at, n) in points {
            assert_eq!(batch.sample_name(index), Some(key.to_string().as_str()));
            assert_eq!(batch.sample_timestamp_ms(index), Some(at));
            assert!(matches!(batch.sample_gauge(index),Some(GaugeValue::Integer(v)) if n==v));
            index += 1;
        }
    }
    assert_eq!(index, batch.sample_count());
}

#[test]
fn every_key_remains_searchable_after_block_rotations() {
    for count in [31u32, 32, 33, 63, 64, 65, 511, 512] {
        for stride in [1u32, 37, 1023] {
            let mut batch = Batch::new(RunId::new(1).unwrap(), 1);
            let sample = |i| {
                let key: u32 = (i * stride) % 1024u32;
                MetricSample::new(
                    1,
                    "s",
                    &format!("{key:04}"),
                    Labels::empty(),
                    UNKNOWN_START,
                    SampleValue::EndOfSeries,
                )
                .unwrap()
            };
            for i in 0..count {
                assert_eq!(batch.push_series(sample(i)).unwrap(), i);
            }
            let mut decoded = Batch::decode(&batch.encode().unwrap()).unwrap();
            for i in (0..count).rev() {
                assert_eq!(batch.push_series(sample(i)).unwrap(), i);
                assert_eq!(decoded.push_series(sample(i)).unwrap(), i);
            }
            assert_eq!(batch.encode().unwrap(), decoded.encode().unwrap());
        }
    }
}

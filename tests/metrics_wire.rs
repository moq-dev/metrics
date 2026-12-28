use metrics_wire::{
    Batch, BucketRun, CounterValue, Event, ExpHistogram, Finite, GaugeValue, Labels, MetricSample,
    SampleKind, SampleValue, Temporality, WireError, finite_case, hostile_case, wire_cases,
};

const MAX_FRAME_BYTES: usize = 1024 * 1024;
const RUN_ID: u128 = 0x0011_2233_4455_6677_8899_aabb_ccdd_eeff;
const SCOPE: &str = "tenant/service";
const UNKNOWN_START: Temporality = Temporality::Cumulative { start_ms: None };

/// The frame that both WebAssembly packages also have to write and read.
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

fn push(batch: &mut Batch, at: u64, name: &str, temporality: Temporality, value: SampleValue) {
    let labels = labels(&[("status", "200"), ("method", "GET")]);
    let sample = MetricSample::new(at, SCOPE, name, labels, temporality, value).expect("sample");
    batch.push_sample(sample).expect("room for a sample");
}

fn full_batch() -> Batch {
    let mut batch = Batch::new(RUN_ID, 77);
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
    let ratio = SampleValue::Counter(CounterValue::Float(finite(1.5)));
    push(&mut batch, 103, "ratio", delta, ratio);
    let temperature = SampleValue::Gauge(GaugeValue::Integer(i64::MIN));
    push(&mut batch, 102, "temperature", UNKNOWN_START, temperature);
    let load = SampleValue::Gauge(GaugeValue::Float(finite(-0.0)));
    push(&mut batch, 104, "load", UNKNOWN_START, load);

    let mut histogram = ExpHistogram::new(
        -4,
        finite(0.25),
        3,
        finite(12.5),
        Some(finite(-2.0)),
        Some(finite(8.0)),
    )
    .expect("histogram");
    histogram.push_positive(i32::MIN, 1).expect("first run");
    histogram.push_positive(i32::MAX, 2).expect("widest gap");
    histogram.push_negative(-7, 4).expect("negative run");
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
    event.push_field("outcome", "ok\n").expect("field");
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
    assert!(batch.sample_temporality(3) == Some(UNKNOWN_START));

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
        (histogram.scale, histogram.zero_count, histogram.count),
        (-4, 3, 10)
    );
    assert_eq!(
        (histogram.zero_threshold.get(), histogram.sum.get()),
        (0.25, 12.5)
    );
    assert_eq!(histogram.min.map(|it| it.get()), Some(-2.0));
    assert_eq!(histogram.max.map(|it| it.get()), Some(8.0));
    assert_eq!((histogram.positive_runs, histogram.negative_runs), (2, 1));
    let run = |offset, count| Some(BucketRun { offset, count });
    assert!(batch.sample_positive_run(5, 0) == run(i32::MIN, 1));
    assert!(batch.sample_positive_run(5, 1) == run(i32::MAX, 2));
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
    assert_eq!(batch.event_field_key(0, 0), Some("outcome"));
    assert_eq!(batch.event_field_value(0, 0), Some("ok\n"));
    assert_eq!(batch.event_field_key(0, 1), Some("detail"));
    assert_eq!(batch.event_field_value(0, 1), Some(""));
}

#[test]
fn every_field_survives_the_frame() {
    let batch = full_batch();
    check_full(&batch);
    let frame = batch.encode().expect("a frame");
    let text: String = frame.iter().map(|it| format!("{it:02x}")).collect();
    assert_eq!(text, include_str!("metrics_wire.hex").trim());
    let decoded = Batch::decode(&golden()).expect("the golden frame");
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
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(Finite::new(value), Err(WireError::NonFinite)));
    }

    let mut own = labels(&[("b", "2"), ("a", "1")]);
    assert!(own.insert("a", "3") == Err(WireError::NonCanonical));
    assert!(own.insert("", "3") == Err(WireError::Invalid));
    assert!(own.insert("c", "\n") == Err(WireError::Invalid));

    let end = || SampleValue::EndOfSeries;
    let new = |scope: &str, name: &str, temporality| {
        MetricSample::new(5, scope, name, labels(&[]), temporality, end()).err()
    };
    assert!(new("a/../b", "name", UNKNOWN_START) == Some(WireError::Invalid));
    assert!(new("a/.overflow", "name", UNKNOWN_START) == Some(WireError::Invalid));
    assert!(new("a", "", UNKNOWN_START) == Some(WireError::Invalid));
    let empty_window = Temporality::Delta { window_ms: 0 };
    assert!(new("a", "name", empty_window) == Some(WireError::Invalid));
    let later = Temporality::Cumulative { start_ms: Some(6) };
    assert!(new("a", "name", later) == Some(WireError::Invalid));

    let zero = || finite(0.0);
    let backwards = ExpHistogram::new(0, zero(), 0, zero(), Some(finite(2.0)), Some(finite(1.0)));
    assert!(matches!(backwards, Err(WireError::Invalid)));
    let mut histogram = ExpHistogram::new(0, zero(), u64::MAX, zero(), None, None).expect("empty");
    assert!(histogram.push_positive(0, 1) == Err(WireError::Overflow));
    let mut histogram = ExpHistogram::new(0, zero(), 0, zero(), None, None).expect("empty");
    assert!(histogram.push_positive(0, 0) == Err(WireError::NonCanonical));
    assert!(histogram.push_positive(3, 1).is_ok());
    assert!(histogram.push_positive(3, 1) == Err(WireError::NonCanonical));
}

#[test]
fn every_list_stops_at_its_limit() {
    let mut own = Labels::empty();
    for index in (0..64).rev() {
        assert!(own.insert(&format!("k{index:02}"), "v").is_ok());
    }
    assert!(own.insert("one-more", "v") == Err(WireError::Limit));

    let mut histogram =
        ExpHistogram::new(0, finite(0.0), 0, finite(0.0), None, None).expect("empty");
    for offset in 0..160 {
        assert!(histogram.push_negative(offset, 1).is_ok());
    }
    assert!(histogram.push_negative(160, 1) == Err(WireError::Limit));

    let event = || Event::new(1, 1, "a", "kind", Labels::empty()).expect("event");
    let mut full = event();
    for _ in 0..64 {
        assert!(full.push_field("key", "value").is_ok());
    }
    assert!(full.push_field("key", "value") == Err(WireError::Limit));

    let mut batch = Batch::new(1, 1);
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
    let mut batch = Batch::new(1, 1);
    let value = "v".repeat(256);
    for seq in 0..128 {
        let mut event = Event::new(seq, 1, "a", "kind", Labels::empty()).expect("event");
        for _ in 0..64 {
            event.push_field("key", &value).expect("field");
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
            _ => panic!("no case is called {name}"),
        };
        assert_eq!(run(&data), answer, "{line}");
    }
}

#[test]
fn hostile_frames_are_refused_or_read_back_the_same() {
    let golden = golden();
    let mut cases = vec![
        Vec::new(),
        b"MW01".to_vec(),
        vec![0xff; MAX_FRAME_BYTES + 1],
    ];
    let mut state = 0x6d2b_79f5_u32;
    let mut random = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    };
    for length in (0..128).map(|it| (it * 37) % 1025) {
        cases.push((0..length).map(|_| random()).collect());
    }
    for cut in 0..golden.len() {
        assert!(Batch::decode(&golden[..cut]).is_err(), "cut at {cut}");
    }
    let trailing = [&golden[..], &[0]].concat();
    assert!(matches!(Batch::decode(&trailing), Err(WireError::Invalid)));
    for index in 0..golden.len() {
        for flip in [1, 0x5a, 0x80, 0xff] {
            let mut mutated = golden.clone();
            mutated[index] ^= flip;
            cases.push(mutated);
        }
    }
    for data in &cases {
        let hostile = hostile_case(data);
        assert!((1..=8).contains(&hostile) || hostile & 0x100 != 0);
        if let Ok(batch) = Batch::decode(data) {
            let frame = batch.encode().expect("a decoded batch has a frame");
            let again = Batch::decode(&frame).expect("its own frame");
            assert_eq!(again.encode().expect("a frame"), frame);
        }
    }
}

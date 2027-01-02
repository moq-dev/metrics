#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use fuzz::{Parity, Rng, mutate};
use metrics_sdk::{
    BatchEvent, BatchLabel, BatchSample, BatchValue, SdkError, SeriesKind, authorized_track,
    batch_case, decode_frame, delta_bits, encode_batch, frame_case, histogram_quantile_bits,
    kind_case, name_case, preset_track, query_plan, query_track, sketch_histogram,
    timed_group_header, validate_metric_name, validate_scope, wire_round_trip,
};

fn hex(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let high = (pair[0] as char).to_digit(16).unwrap();
        let low = (pair[1] as char).to_digit(16).unwrap();
        out.push((high * 16 + low) as u8);
    }
    out
}

fn frame_fixture() -> Vec<u8> {
    include_str!("fixtures/metrics_serve_timed_group.hex")
        .lines()
        .next()
        .unwrap()
        .split_once(' ')
        .map(|(_, bytes)| hex(bytes))
        .unwrap()
}

#[test]
fn canonical_queries_are_v3_and_authorized() {
    let query =
        "metrics('cdn/p1/**', 'egress_bytes') | rate(10s) | sum by (country) | topk(10, value)";
    let track = query_track(query).unwrap();
    assert_eq!(
        track.track,
        "q/AwIADGVncmVzc19ieXRlcwGQTgABAAdjb3VudHJ5AQoA6Aew6gEA"
    );
    assert_eq!(track.broadcast, ".metrics/cdn/p1");
    assert_eq!(query_plan(query).unwrap()[0], 3);
    assert_eq!(authorized_track(query, "cdn/p1").unwrap(), track);
    assert!(authorized_track(query, "cdn/p2").is_err());
}

#[test]
fn frame_and_timed_header_preserve_quality_and_columns() {
    let bytes = frame_fixture();
    let frame = decode_frame(&bytes).unwrap();
    assert_eq!(frame.bytes, bytes);
    assert_eq!((frame.kind, frame.is_keyframe, frame.quality), (0, true, 1));
    assert_eq!((frame.rows, frame.named, frame.columns), (3, 3, 1));
    assert_eq!(frame.folded, 2);
    let header = timed_group_header(&bytes).unwrap();
    assert_eq!(
        (header.sequence, header.group_start_ms, header.quality),
        (0, 1_699_999_200_100, 1)
    );
}

#[test]
fn wire_v4_fixture_round_trips_bit_for_bit() {
    let bytes = hex(include_str!("metrics_wire.hex").trim());
    assert_eq!(wire_round_trip(&bytes).unwrap(), bytes);
}

fn label(key: &str, value: &str) -> BatchLabel {
    BatchLabel {
        key: key.into(),
        value: value.into(),
    }
}

fn sample(labels: Vec<BatchLabel>, kind: SeriesKind, value: BatchValue) -> BatchSample {
    BatchSample {
        timestamp_ms: 10,
        start_ms: None,
        labels,
        kind,
        value,
    }
}

fn encode(labels: Vec<BatchLabel>, samples: Vec<BatchSample>) -> Result<Vec<u8>, SdkError> {
    encode_batch(1, 3, "tenant/service", "requests", labels, samples, vec![])
}

fn end() -> (SeriesKind, BatchValue) {
    (SeriesKind::UntypedEndOfSeries, BatchValue::EndOfSeries)
}

#[test]
fn recorded_cases_match_the_interpreter() {
    for line in include_str!("../rattle/metrics_sdk/mir/cases.txt").lines() {
        let mut parts = line.split_whitespace();
        let (name, data, answer) = (
            parts.next().unwrap(),
            hex(parts.next().unwrap()),
            parts.next().unwrap(),
        );
        assert_eq!(answer_of(name, &data), answer, "{line}");
    }
}

fn answer_of(name: &str, data: &[u8]) -> String {
    match name {
        "name_case" => name_case(data).to_string(),
        "kind_case" => kind_case(data).to_string(),
        "batch_case" => (batch_case(data) as u8).to_string(),
        "frame_case" => frame_case(data).to_string(),
        _ => panic!("unknown case {name}"),
    }
}

/// Random names and mutated frames. `tests/metrics_sdk.mjs` puts the same to wasm32, and no answer may be `0xbad`, which a
/// case gives if the server and the SDK disagree.
#[test]
fn hostile_inputs_agree_with_the_server() {
    let mut parity = Parity::new();
    let pieces = [
        "a",
        "b",
        "/",
        "/",
        "..",
        ".",
        "*",
        "**",
        "\\",
        "\\/",
        ".overflow",
        ".metrics",
        "\u{85}",
        "\u{1f}",
        "\u{7f}",
        "\u{a0}",
        "é",
        "😀",
        " ",
        "q",
    ];
    let mut ask = |name: &str, data: &[u8]| {
        let answer = answer_of(name, data);
        assert_ne!(answer, 0xbad.to_string(), "{name} on {data:02x?}");
        parity.add(name, data, &answer);
    };
    let batch = hex(include_str!("fixtures/metrics_sdk_batch.hex").trim());
    ask("batch_case", &batch);
    for kind in 0..10 {
        for value in 0..6 {
            ask("kind_case", &[kind, value]);
        }
    }
    // The corpus grows here, which `fuzz::cases` would take for a leak.
    let rng = &mut Rng::new(1);
    for _ in 0..fuzz::iterations(3000) {
        let mut data = vec![];
        for part in 0..2 {
            for _ in 0..rng.below(7) {
                data.extend(rng.pick(&pieces).as_bytes());
            }
            if part == 0 {
                data.push(0xff);
            }
        }
        ask("name_case", &data);
    }
    let frame = frame_fixture();
    for _ in 0..fuzz::iterations(2000) {
        ask("frame_case", &mutate(rng, &frame));
    }
    parity.write();
}

#[test]
fn names_follow_the_scope_and_preset_rules() {
    for scope in [
        "acme",
        r"a\/b",
        r"a\/.metrics/b",
        &"a".repeat(4087),
        &vec!["a"; 31].join("/"),
    ] {
        let preset = preset_track(scope, "totals").unwrap();
        assert_eq!(preset.broadcast, format!(".metrics/{scope}"));
        assert_eq!(preset.track, "view/totals");
        let query = format!("events('{scope}')");
        let pair = query_track(&query).unwrap();
        assert_eq!(pair.broadcast, preset.broadcast);
        assert_eq!(pair, authorized_track(&query, scope).unwrap());
    }
    for name in ["../q/foo", "..", ".", "", "a/b", "a\u{85}", "a\nb"] {
        assert_eq!(
            preset_track("acme", name),
            Err(SdkError::Invalid),
            "{name:?}"
        );
    }
    let deep = vec!["a"; 33].join("/");
    for scope in [
        "",
        "/a",
        "a/",
        "a//b",
        "a/../b",
        "a/./b",
        "a/.metrics",
        "a/.overflow",
        "a/*",
        "a/**",
        "a\u{85}b",
        "a\u{7f}",
        "a\\b",
        "a\\",
        &deep,
    ] {
        assert_eq!(validate_scope(scope), Err(SdkError::Invalid), "{scope:?}");
        assert_eq!(
            preset_track(scope, "totals"),
            Err(SdkError::Invalid),
            "{scope:?}"
        );
    }
    for scope in [".self", "a\\/b/c", "é/😀", &deep[2..]] {
        assert_eq!(validate_scope(scope), Ok(()), "{scope:?}");
    }
    // The limits count bytes of UTF-8 and not UTF-16 units.
    assert_eq!(validate_metric_name(&"é".repeat(128)), Ok(()));
    assert_eq!(
        validate_metric_name(&"é".repeat(129)),
        Err(SdkError::Invalid)
    );
    // The wire has names with a slash, but a preset can't.
    assert_eq!(validate_metric_name("http/requests"), Ok(()));
    for scope in [&"x".repeat(4088), &"x".repeat(4096), &deep[2..]] {
        assert_eq!(
            alloc::needs_no_memory(|| preset_track(scope, "x")),
            Err(SdkError::Limit)
        );
        let query = format!("events('{scope}')");
        assert_eq!(query_track(&query), Err(SdkError::Limit));
        assert!(query_plan(&query).is_ok());
    }
}

#[test]
fn batches_refuse_what_the_wire_has_no_form_for() {
    let counter = || (SeriesKind::CumulativeCounterInt, BatchValue::CounterInt(1));
    // A key that a batch and its sample both have would drop one of the two values.
    let (kind, value) = counter();
    assert_eq!(
        encode(
            vec![label("region", "eu")],
            vec![sample(vec![label("region", "us")], kind, value)]
        ),
        Err(SdkError::NonCanonical)
    );
    for bad in [f64::NAN, f64::INFINITY] {
        let (kind, value) = (
            SeriesKind::GaugeFloat,
            BatchValue::GaugeFloat(bad.to_bits()),
        );
        assert_eq!(
            encode(vec![], vec![sample(vec![], kind, value)]),
            Err(SdkError::Invalid)
        );
    }
    let (kind, value) = (
        SeriesKind::CumulativeCounterFloat,
        BatchValue::CounterFloat((-1f64).to_bits()),
    );
    assert_eq!(
        encode(vec![], vec![sample(vec![], kind, value)]),
        Err(SdkError::Invalid)
    );
    // A delta has a window and no start, and a start isn't after its sample.
    let delta = SeriesKind::DeltaCounterInt { window_ms: 1000 };
    for (kind, start) in [(delta, 1), (SeriesKind::CumulativeCounterInt, 11)] {
        let mut started = sample(vec![], kind, BatchValue::CounterInt(1));
        started.start_ms = Some(start);
        assert_eq!(encode(vec![], vec![started]), Err(SdkError::Invalid));
    }
    // The runs of a histogram have to come to its count, and it has both bounds or neither.
    let edits: [fn(&mut metrics_sdk::BatchHistogram); 4] = [
        |it| it.count += 1,
        |it| it.min_bits = None,
        |it| it.positive.reverse(),
        |it| it.scale = 21,
    ];
    for edit in edits {
        let mut of = sketch_histogram(&[1f64.to_bits(), 9f64.to_bits()], 4, 160).unwrap();
        edit(&mut of);
        let (kind, value) = (SeriesKind::CumulativeHistogram, BatchValue::Histogram(of));
        assert_eq!(
            encode(vec![], vec![sample(vec![], kind, value)]),
            Err(SdkError::Invalid)
        );
    }
    let many = |count| {
        (0..count)
            .map(|_| {
                let (kind, value) = end();
                sample(vec![], kind, value)
            })
            .collect()
    };
    assert!(encode(vec![], many(1024)).is_ok());
    assert_eq!(encode(vec![], many(1025)), Err(SdkError::Limit));
}

#[test]
fn refused_allocations_are_errors() {
    let refused = |error: &SdkError| *error == SdkError::Allocation;
    alloc::sweep(
        "preset_track",
        || (),
        || (),
        |_, _| preset_track("a/b", "c"),
        refused,
        |_, it| it,
    );
    let values = [1f64.to_bits(), 2f64.to_bits(), (-1f64).to_bits()];
    alloc::sweep(
        "sketch_histogram",
        || (),
        || (),
        |_, _| sketch_histogram(&values, 4, 160),
        refused,
        |_, it| it.map(|it| (it.positive.len(), it.negative.len(), it.count)),
    );
    let args = || {
        let of = sketch_histogram(&values, 4, 160).unwrap();
        let samples = vec![
            sample(
                vec![label("code", "200")],
                SeriesKind::CumulativeHistogram,
                BatchValue::Histogram(of),
            ),
            sample(vec![], SeriesKind::GaugeInt, BatchValue::GaugeInt(-1)),
        ];
        let events = vec![BatchEvent {
            seq: 1,
            timestamp_ms: 11,
            labels: vec![label("code", "500")],
            fields: vec![label("outcome", "failed")],
        }];
        (vec![label("region", "eu")], samples, events)
    };
    alloc::sweep(
        "encode_batch",
        || (),
        args,
        |_, (labels, samples, events)| encode_batch(1, 3, "a/b", "c", labels, samples, events),
        refused,
        |_, it| it,
    );
}

#[test]
fn histogram_quantiles_use_bit_exact_inputs() {
    let values = [
        0.05f64.to_bits(),
        0.1f64.to_bits(),
        1.0f64.to_bits(),
        5.0f64.to_bits(),
    ];
    let median = histogram_quantile_bits(&values, 8, 160, 0.5f64.to_bits())
        .unwrap()
        .unwrap();
    assert_eq!(median, 0x3fb9_9811_203f_478a);
    assert!(histogram_quantile_bits(&[f64::NAN.to_bits()], 8, 160, 0.5f64.to_bits()).is_err());
}

#[test]
fn deltas_use_bit_exact_finite_inputs() {
    assert_eq!(
        f64::from_bits(delta_bits(1.5f64.to_bits(), 3.0f64.to_bits()).unwrap()),
        1.5
    );
    assert!(delta_bits(f64::NAN.to_bits(), 1.0f64.to_bits()).is_err());
}

#[test]
fn malformed_frames_fail_closed() {
    let bytes = frame_fixture();
    for end in 0..bytes.len() {
        assert!(
            decode_frame(&bytes[..end]).is_err(),
            "accepted prefix {end}"
        );
    }
}

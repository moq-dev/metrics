#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use metrics_sdk::{
    BatchLabel, BatchSample, authorized_track, decode_frame, delta_bits, encode_batch,
    encode_counter, encode_gauge, histogram_quantile_bits, query_plan, query_track,
    timed_group_header, wire_round_trip,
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
        track,
        "cdn/p1/.metrics/q/AwIADGVncmVzc19ieXRlcwGQTgABAAdjb3VudHJ5AQoA6Aew6gEA"
    );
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
    assert_eq!(
        &encode_counter(1, 1, 10, "tenant/service", "requests", Some(1), 9).unwrap()[..4],
        b"MW01"
    );
    assert_eq!(
        &encode_gauge(1, 2, 10, "tenant/service", "load", 0.5).unwrap()[..4],
        b"MW01"
    );
    let labels = vec![BatchLabel {
        key: "region".into(),
        value: "eu".into(),
    }];
    let samples = vec![
        BatchSample {
            timestamp_ms: 10,
            start_ms: Some(1),
            value_bits: 9,
            kind: 0,
        },
        BatchSample {
            timestamp_ms: 11,
            start_ms: None,
            value_bits: 0.5f64.to_bits(),
            kind: 1,
        },
    ];
    assert_eq!(
        &encode_batch(1, 3, "tenant/service", "requests", labels, samples).unwrap()[..4],
        b"MW01"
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

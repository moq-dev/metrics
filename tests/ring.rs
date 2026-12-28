use metrics_ring::{Finite, HotRing, IngestStatus, Limits, PointKind};

fn limits() -> Limits {
    Limits::new(4, 2, 16, 4096, 8, 8, 8).expect("valid limits")
}

#[test]
fn deduplicates_before_delta_apply_and_tracks_exact_total() {
    let mut ring = HotRing::new(limits(), 0x1020_3040_5060_7080, 0x90a0_b0c0_d0e0_f000);
    assert_eq!(
        ring.ingest_delta(1, "cdn/a", "bytes", "", 7, 11, 3),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(2, "cdn/a", "bytes", "", 7, 11, 3),
        IngestStatus::Duplicate
    );
    assert_eq!(ring.series_delta_total(0), Some(3));
    assert_eq!(ring.duplicate_batches(), 1);
}

#[test]
fn cumulative_unknown_start_and_resets_are_explicit() {
    let mut ring = HotRing::new(limits(), 1, 2);
    assert_eq!(
        ring.ingest_cumulative(1, "cdn/a", "requests", "", None, 100),
        IngestStatus::Baseline
    );
    assert_eq!(
        ring.ingest_cumulative(2, "cdn/a", "requests", "", None, 120),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_cumulative(3, "cdn/a", "requests", "", None, 2),
        IngestStatus::Reset
    );
    assert_eq!(ring.reset_count(), 1);
    assert_eq!(ring.point_kind(0, 0), Some(PointKind::Baseline));
    assert_eq!(ring.point_kind(0, 2), Some(PointKind::Reset));
}

#[test]
fn end_marker_clears_series_and_reentry_baselines() {
    let mut ring = HotRing::new(limits(), 3, 4);
    assert_eq!(
        ring.ingest_cumulative(1, "cdn/a", "requests", "", Some(1), 5),
        IngestStatus::Baseline
    );
    assert_eq!(
        ring.end_series(2, "cdn/a", "requests", ""),
        IngestStatus::Ended
    );
    assert_eq!(ring.series_ended(0), Some(true));
    assert_eq!(
        ring.ingest_cumulative(3, "cdn/a", "requests", "", Some(1), 100),
        IngestStatus::Baseline
    );
    assert_eq!(ring.baseline_count(), 2);
    assert_eq!(ring.point_kind(0, 1), Some(PointKind::EndOfSeries));
}

#[test]
fn finite_gauges_reject_non_finite_and_ring_bytes_are_bounded() {
    let mut ring = HotRing::new(Limits::new(4, 4, 8, 64, 2, 2, 2).unwrap(), 5, 6);
    assert!(Finite::new(f64::NAN).is_none());
    let value = Finite::new(1.25).unwrap();
    assert_eq!(
        ring.ingest_gauge(1, "cdn/a", "load", "", value),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_gauge(2, "cdn/a", "load", "", value),
        IngestStatus::Accepted
    );
    assert!(ring.memory_bytes() <= 64);
}

#[test]
fn delta_prefixes_shed_cumulative_series_loudly() {
    let mut ring = HotRing::new(Limits::new(1, 1, 2, 1024, 4, 4, 4).unwrap(), 7, 8);
    assert_eq!(
        ring.ingest_delta(1, "cdn/a", "bytes", "", 1, 1, 5),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(2, "cdn/b", "bytes", "", 1, 2, 6),
        IngestStatus::Folded
    );
    assert_eq!(ring.prefix_delta_total("cdn/__overflow__"), 6);
    assert_eq!(
        ring.ingest_cumulative(3, "cdn/c", "requests", "", Some(3), 1),
        IngestStatus::Dropped
    );
    assert_eq!(ring.cumulative_dropped(), 1);
}

#[test]
fn events_deduplicate_by_emitter_and_sequence() {
    let mut ring = HotRing::new(limits(), 9, 10);
    assert_eq!(ring.push_event(1, "cdn/a", 4, 8), IngestStatus::Accepted);
    assert_eq!(ring.push_event(2, "cdn/b", 4, 8), IngestStatus::Duplicate);
    assert_eq!(ring.push_event(3, "cdn/b", 5, 8), IngestStatus::Accepted);
    assert_eq!(ring.event_count(), 2);
}

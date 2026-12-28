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
fn one_batch_can_carry_multiple_delta_series() {
    let mut ring = HotRing::new(limits(), 19, 20);
    assert_eq!(ring.begin_delta_batch(7, 11), IngestStatus::Accepted);
    assert_eq!(
        ring.ingest_delta(1, "cdn/a", "bytes", "", 7, 11, 3),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(2, "cdn/b", "bytes", "", 7, 11, 4),
        IngestStatus::Accepted
    );
    assert_eq!(ring.end_delta_batch(7, 11), IngestStatus::Accepted);
    assert_eq!(ring.series_delta_total(0), Some(3));
    assert_eq!(ring.series_delta_total(1), Some(4));
}

#[test]
fn histograms_keep_count_and_finite_sum_in_the_point() {
    let mut ring = HotRing::new(limits(), 23, 24);
    let sum = Finite::new(2.5).unwrap();
    assert_eq!(
        ring.ingest_histogram(1, "cdn/a", "latency", "", 7, sum),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.series_kind(0),
        Some(metrics_ring::StreamKind::Histogram)
    );
    assert_eq!(ring.point_kind(0, 0), Some(PointKind::Histogram));
    assert_eq!(ring.point_value(0, 0), Some(7));
    assert_eq!(ring.point_aux(0, 0), Some(sum.get().to_bits()));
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
fn end_series_marks_each_matching_stream_kind() {
    let mut ring = HotRing::new(limits(), 27, 28);
    let gauge = Finite::new(1.0).unwrap();
    assert_eq!(
        ring.ingest_delta(1, "cdn/a", "same", "", 1, 1, 1),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_gauge(1, "cdn/a", "same", "", gauge),
        IngestStatus::Accepted
    );
    assert_eq!(ring.end_series(2, "cdn/a", "same", ""), IngestStatus::Ended);
    assert_eq!(ring.series_count(), 2);
    assert_eq!(ring.series_ended(0), Some(true));
    assert_eq!(ring.series_ended(1), Some(true));
    assert_eq!(ring.ended_count(), 2);
}

#[test]
fn finite_gauges_reject_non_finite_and_ring_bytes_are_bounded() {
    let mut ring = HotRing::new(Limits::new(4, 4, 8, 1024, 2, 2, 2).unwrap(), 5, 6);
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
    assert_eq!(ring.series_kind(0), Some(metrics_ring::StreamKind::Gauge));
    assert!(ring.memory_bytes() <= 1024);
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
    assert_eq!(ring.prefix_delta_total("cdn/.overflow"), 6);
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

#[test]
fn event_cursors_support_incremental_flushes() {
    let mut ring = HotRing::new(limits(), 25, 26);
    assert_eq!(ring.push_event(1, "cdn/a", 4, 8), IngestStatus::Accepted);
    assert_eq!(ring.push_event(2, "cdn/a", 4, 9), IngestStatus::Accepted);
    assert_eq!(ring.event_cursor(0), Some(1));
    assert_eq!(ring.event_cursor(1), Some(2));
    assert_eq!(ring.event_flush_count_after(0), 2);
    ring.mark_events_flushed(1);
    assert_eq!(ring.event_flush_count_after(1), 1);
}

#[test]
fn late_cumulative_samples_are_shed_and_repeated_end_is_idempotent() {
    let mut ring = HotRing::new(limits(), 11, 12);
    assert_eq!(
        ring.ingest_cumulative(10, "cdn/a", "requests", "", Some(1), 100),
        IngestStatus::Baseline
    );
    assert_eq!(
        ring.ingest_cumulative(12, "cdn/a", "requests", "", Some(1), 120),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_cumulative(11, "cdn/a", "requests", "", Some(1), 110),
        IngestStatus::Dropped
    );
    assert_eq!(ring.out_of_order_dropped(), 1);
    assert_eq!(
        ring.end_series(13, "cdn/a", "requests", ""),
        IngestStatus::Ended
    );
    assert_eq!(
        ring.end_series(14, "cdn/a", "requests", ""),
        IngestStatus::Ended
    );
    assert_eq!(ring.ended_count(), 1);
}

#[test]
fn nested_prefix_overflow_preserves_deeper_parent_and_event_payload_is_readable() {
    let mut ring = HotRing::new(Limits::new(8, 1, 8, 4096, 8, 8, 8).unwrap(), 13, 14);
    assert_eq!(
        ring.ingest_delta(1, "cdn/a/room-1", "bytes", "region=west", 1, 1, 2),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(2, "cdn/a/room-2", "bytes", "region=east", 1, 2, 3),
        IngestStatus::Folded
    );
    assert_eq!(ring.prefix_delta_total("cdn/a/.overflow"), 3);
    assert_eq!(ring.series_labels(1), Some("region=east"));
    assert_eq!(
        ring.ingest_delta(3, "cdn/a/room-3", "bytes", "region=north", 1, 3, 4),
        IngestStatus::Folded
    );
    assert_eq!(ring.series_labels(2), Some("region=north"));
    assert_eq!(
        ring.push_event_full(3, "cdn/a", 9, 4, "joined", "region=west", "payload"),
        IngestStatus::Accepted
    );
    assert_eq!(ring.event_kind(0), Some("joined"));
    assert_eq!(ring.event_labels(0), Some("region=west"));
    assert_eq!(ring.event_payload(0), Some("payload"));
    assert_eq!(ring.event_scope(0), Some("cdn/a"));
}

#[test]
fn scope_caps_fold_into_the_full_nested_scope() {
    let mut ring = HotRing::new(Limits::new(1, 8, 8, 4096, 8, 8, 8).unwrap(), 37, 38);
    assert_eq!(
        ring.ingest_delta(1, "cdn/pid/room", "bytes", "", 1, 1, 1),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(2, "cdn/pid/room", "requests", "", 1, 2, 2),
        IngestStatus::Folded
    );
    assert_eq!(ring.series_scope(1), Some("cdn/pid/room/.overflow"));
    assert_eq!(ring.prefix_delta_total("cdn/pid/room/.overflow"), 2);
}

#[test]
fn existing_overflow_metrics_keep_their_identity_after_metric_cap() {
    let mut ring = HotRing::new(Limits::new(8, 1, 32, 16384, 8, 8, 8).unwrap(), 39, 40);
    assert_eq!(
        ring.ingest_delta(1, "cdn/a/room1", "m0", "", 1, 1, 1),
        IngestStatus::Accepted
    );
    for metric in 1..8 {
        let name = format!("m{metric}");
        assert_eq!(
            ring.ingest_delta(2, "cdn/a/room2", &name, "", 1, metric + 1, 1),
            IngestStatus::Folded
        );
    }
    assert_eq!(
        ring.ingest_delta(3, "cdn/a/room3", "m0", "", 1, 10, 2),
        IngestStatus::Folded
    );
    assert!((0..ring.series_count()).any(|index| {
        ring.series_overflow(index) == Some(true)
            && ring.series_metric(index) == Some("m0")
            && ring.series_delta_total(index) == Some(2)
    }));
}

#[test]
fn child_caps_are_scoped_to_the_parent_and_count_unique_children() {
    let mut ring = HotRing::new(Limits::new(8, 2, 16, 8192, 8, 8, 8).unwrap(), 21, 22);
    assert_eq!(
        ring.ingest_delta(1, "a/x", "bytes", "", 1, 1, 1),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(2, "a/x", "requests", "", 1, 2, 1),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(3, "b/y", "bytes", "", 1, 3, 1),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(4, "c/z", "bytes", "", 1, 4, 1),
        IngestStatus::Accepted
    );
    assert_eq!(ring.series_overflow(3), Some(false));
}

#[test]
fn total_series_limit_allows_the_configured_final_slot() {
    let mut ring = HotRing::new(Limits::new(8, 8, 2, 4096, 8, 8, 8).unwrap(), 29, 30);
    assert_eq!(
        ring.ingest_delta(1, "a/x", "bytes", "", 1, 1, 1),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(2, "b/y", "bytes", "", 1, 2, 1),
        IngestStatus::Accepted
    );
    assert_eq!(ring.series_count(), 2);
}

#[test]
fn dedup_window_replaces_the_oldest_emitter() {
    let mut ring = HotRing::new(Limits::new(8, 8, 4, 65536, 8, 8, 8).unwrap(), 31, 32);
    assert_eq!(
        ring.ingest_delta(1, "a", "bytes", "", 1, 1, 1),
        IngestStatus::Accepted
    );
    for emitter in 2..33 {
        assert_eq!(
            ring.ingest_delta(1, "a", "bytes", "", emitter, 1, 1),
            IngestStatus::Accepted
        );
    }
    assert_eq!(
        ring.ingest_delta(1, "a", "bytes", "", 1, 2, 1),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(1, "a", "bytes", "", 33, 1, 1),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(1, "a", "bytes", "", 1, 2, 1),
        IngestStatus::Duplicate
    );
}

#[test]
fn full_point_window_keeps_accepting_delta_batches() {
    let mut ring = HotRing::new(Limits::new(8, 8, 4, 1000, 64, 8, 8).unwrap(), 41, 42);
    for batch in 0..32 {
        assert_eq!(
            ring.ingest_delta(1, "a", "bytes", "", 1, batch, 1),
            IngestStatus::Accepted
        );
    }
    assert_eq!(ring.series_delta_total(0), Some(32));
    assert!(ring.memory_bytes() <= 1000);
}

#[test]
fn late_delta_values_still_contribute_to_the_total() {
    let mut ring = HotRing::new(limits(), 43, 44);
    assert_eq!(
        ring.ingest_delta(100, "a", "bytes", "", 1, 1, 2),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(99, "a", "bytes", "", 2, 1, 3),
        IngestStatus::Accepted
    );
    assert_eq!(ring.series_delta_total(0), Some(5));
}

#[test]
fn folded_end_marker_terminates_the_reserved_overflow_series() {
    let mut ring = HotRing::new(Limits::new(8, 1, 8, 4096, 8, 8, 8).unwrap(), 33, 34);
    assert_eq!(
        ring.ingest_delta(1, "cdn/a/room1", "bytes", "", 1, 1, 1),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(2, "cdn/a/room2", "bytes", "", 1, 2, 1),
        IngestStatus::Folded
    );
    assert_eq!(
        ring.end_series(3, "cdn/a/room2", "bytes", ""),
        IngestStatus::Ended
    );
    assert_eq!(ring.series_ended(1), Some(true));
}

#[test]
fn ended_series_slots_are_reclaimed_for_new_cumulative_streams() {
    let mut ring = HotRing::new(Limits::new(8, 8, 1, 4096, 8, 8, 8).unwrap(), 35, 36);
    assert_eq!(
        ring.ingest_cumulative(1, "a", "old", "", Some(1), 1),
        IngestStatus::Baseline
    );
    assert_eq!(ring.end_series(2, "a", "old", ""), IngestStatus::Ended);
    assert_eq!(
        ring.ingest_cumulative(3, "b", "new", "", Some(3), 2),
        IngestStatus::Baseline
    );
    assert_eq!(ring.series_scope(0), Some("b"));
}

#[test]
fn idle_series_eviction_rebaselines_cumulative_streams() {
    let limits = Limits::new(8, 8, 8, 4096, 8, 8, 8)
        .unwrap()
        .with_idle_ttl(5);
    let mut ring = HotRing::new(limits, 15, 16);
    assert_eq!(
        ring.ingest_cumulative(1, "cdn/a", "requests", "", Some(1), 10),
        IngestStatus::Baseline
    );
    ring.evict_idle(20);
    assert_eq!(
        ring.ingest_cumulative(20, "cdn/a", "requests", "", Some(1), 100),
        IngestStatus::Baseline
    );
    assert_eq!(ring.evicted_series(), 1);
    assert_eq!(ring.series_point_count(0), Some(1));
}

#[test]
fn point_flush_cursor_reports_unflushed_eviction() {
    let mut ring = HotRing::new(Limits::new(4, 4, 4, 1024, 1, 4, 4).unwrap(), 17, 18);
    assert_eq!(
        ring.ingest_delta(1, "cdn/a", "bytes", "", 1, 1, 1),
        IngestStatus::Accepted
    );
    assert_eq!(
        ring.ingest_delta(2, "cdn/a", "bytes", "", 1, 2, 2),
        IngestStatus::Accepted
    );
    assert_eq!(ring.unflushed_evictions(), 1);
    ring.mark_flushed(2);
    assert_eq!(ring.flush_count_after(2), 0);
}

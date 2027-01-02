//! Compare a refused write with an independent engine that never received it.
use super::*;

fn bounded(spare: u64) -> StoreConfig {
    let mut config = small(LOGGED);
    config.max_ring_bytes = Engine::new(config, 1, 2, NOW).unwrap().ring_bytes() + spare;
    config
}

fn envelope(frames: &[Vec<u8>]) -> Envelope {
    let mut envelope = Envelope::new(&system(1)).unwrap();
    for bytes in frames {
        envelope.push_frame(bytes).unwrap();
    }
    envelope
}

#[test]
fn descending_batches_are_checked_before_any_write() {
    let frame = |id| Frame::new(1, id).delta(NOW, "a", "hits", 1).encode();
    let high = frame(129);
    let low = frame(1);
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    let stale = envelope(&[high.clone(), low.clone()]);
    let admission = driver.engine().admit(NOW, &stale);
    let answer = driver.append_all(NOW, &system(1), &[&high, &low], None);
    assert_eq!(admission, Err(StoreError::Stale));
    assert_eq!(answer, AppendOutcome::Refused(StoreError::Stale));
    assert!(world.state().writes.is_empty());
    assert_eq!(driver.engine().knows_batch(1, 1, 129), Known::New);
    // 127 behind is still inside the window, and both frames are retryable.
    let inside = frame(2);
    let frames = [high.as_slice(), inside.as_slice()];
    assert_eq!(
        driver.append_all(NOW, &system(1), &frames, None),
        AppendOutcome::Committed
    );
    assert_eq!(
        driver.append_all(NOW, &system(1), &frames, None),
        AppendOutcome::Duplicate
    );
    driver.flush(NOW).unwrap();
    assert_eq!(world.stored().total("hits"), 2);
}

fn flush(engine: &mut Engine) -> Vec<u8> {
    assert!(engine.seal(NOW + SECOND).unwrap());
    while let Some(page) = engine.page().map(<[u8]>::to_vec) {
        engine.supply(page).unwrap();
    }
    engine.close().unwrap();
    let file = engine.flush_file().unwrap().to_vec();
    engine.commit().unwrap();
    file
}

fn assert_unchanged(actual: Engine, expected: Engine, incoming: &Envelope) {
    assert_eq!(actual.needs_flush(NOW), expected.needs_flush(NOW));
    assert_same_data(actual, expected, incoming);
}

fn assert_same_data(mut actual: Engine, mut expected: Engine, incoming: &Envelope) {
    assert!(!actual.is_halted());
    assert_eq!(actual.logged(), expected.logged());
    assert_eq!(actual.flushed(), expected.flushed());
    assert_eq!(actual.covered(), expected.covered());
    assert_eq!(actual.stream_count(), expected.stream_count());
    assert_eq!(actual.has_unread(), expected.has_unread());
    assert_eq!(actual.admit(NOW, incoming), expected.admit(NOW, incoming));
    assert!(same_window(&actual, &expected));
    // Includes all point values, cursors, scope quality, imported batches, history,
    // covered spans, forgotten watermark, the emitter runs and request table.
    assert_eq!(flush(&mut actual), flush(&mut expected));
    // A retry also observes the old baseline, any surviving event IDs, and clock.
    let next = actual.prepare(NOW, incoming);
    assert_eq!(next, expected.prepare(NOW, incoming));
    if next.is_err() {
        assert!(same_window(&actual, &expected));
        return;
    }
    actual.commit_append().unwrap();
    expected.commit_append().unwrap();
    assert_eq!(flush(&mut actual), flush(&mut expected));
}

#[test]
fn each_failed_allocation_or_cancelled_write_undoes_the_entire_envelope() {
    fuzz::cases("reversible envelope", 8, |rng| {
        // Keep room for the entire generated envelope. The separate tight
        // sweep below refuses each allocation on the pressure path.
        let mut config = bounded(*rng.pick(&[8192, 12_288, 16_384]));
        config.max_coverage_bytes = *rng.pick(&[1, 512, 1024, 2048]);
        config.max_series_per_scope = 1 + rng.below(3) as u32;
        let initial = envelope(&[Frame::new(1, 1)
            .event(1, NOW, "a", "open")
            .event(2, NOW, "a", "open")
            .delta(NOW, "b", "bytes", 2)
            .total(NOW, "a", "count", 3, Some(START))
            .total(LONG_AGO, "b", "spooled", 1, Some(LONG_AGO - 1))
            .encode()]);
        let fresh = || {
            let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
            engine.apply(NOW, &initial).unwrap();
            engine
        };
        let mut frames = Vec::new();
        for i in 2..=3 + rng.below(3) {
            let scope = *rng.pick(&["a", "b", "b/x"]);
            let mut frame = Frame::new(1, i)
                .event(i + 1, NOW + i, "a", "open")
                .event(i, LONG_AGO + i, scope, "archive")
                .delta(NOW + i, "b", "bytes", i)
                .total(LONG_AGO + i, "b", "spooled", i, Some(LONG_AGO - 1))
                .total(NOW + i, "b", "spooled", i + 4, Some(LONG_AGO - 1))
                .total(NOW + i, "a", "count", i + 10, Some(START));
            for j in 0..rng.below(5) {
                frame = frame.delta(NOW + i, scope, &format!("d{j}"), rng.below(10));
            }
            frames.push(frame.encode());
        }
        let mut incoming = envelope(&frames);
        incoming.set_request(99, NOW + HOUR);
        check_rollback(fresh, incoming);
    });
}

#[test]
fn refusing_a_wide_import_restores_the_resident_histogram() {
    let (config, first, history, next) = growing_histogram();
    let initial = envelope(&[first]);
    let fresh = || {
        let mut engine = Engine::new(config, 1, 2, NOW - SECOND).unwrap();
        engine.apply(NOW - SECOND, &initial).unwrap();
        engine
    };
    let mut engine = fresh();
    let incoming = envelope(&[history.clone(), wide(3)]);
    assert_eq!(
        engine.prepare(NOW, &incoming),
        Err(StoreError::Backpressure)
    );
    // After the later frame refuses, a live retry must still see the
    // original buckets, time and budget.
    assert_same_data(engine, fresh(), &envelope(&[next]));
    check_rollback(fresh, envelope(&[history]));
}

#[test]
fn refusing_a_histogram_copy_undoes_the_envelope() {
    let initial = envelope(&[Frame::new(1, 1).delta(NOW, "a", "bytes", 2).encode()]);
    let fresh = || {
        let mut engine = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
        engine.apply(NOW, &initial).unwrap();
        engine
    };
    let incoming = envelope(&[Frame::new(1, 2)
        .observations(NOW, "a", "latency", 1, 0.5, 1)
        .encode()]);
    check_rollback(fresh, incoming);
}

#[test]
fn a_cancelled_historical_end_leaves_the_baseline_open() {
    let initial = envelope(&[Frame::new(1, 1)
        .total(LONG_AGO, "a", "requests", 10, None)
        .encode()]);
    let fresh = || {
        let mut engine = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
        engine.apply(NOW, &initial).unwrap();
        engine
    };
    let incoming = envelope(&[
        Frame::new(1, 2)
            .sample(
                LONG_AGO,
                "a",
                "requests",
                &[],
                wire::SeriesKind::UntypedEndOfSeries,
                None,
                wire::SampleValue::EndOfSeries,
            )
            .encode(),
        Frame::new(1, 3)
            .total(LONG_AGO + 1, "a", "requests", 12, None)
            .encode(),
    ]);
    check_rollback(fresh, incoming);
}

#[test]
fn a_cancelled_backfill_undoes_its_inferred_start_and_reset() {
    let initial = envelope(&[Frame::new(1, 1)
        .total(NOW, "a", "requests", 10, None)
        .encode()]);
    let fresh = || {
        let mut engine = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
        engine.apply(NOW, &initial).unwrap();
        engine
    };
    let incoming = envelope(&[
        Frame::new(1, 2)
            .total(LONG_AGO, "a", "requests", 7, Some(LONG_AGO))
            .encode(),
        Frame::new(1, 3)
            .total(NOW + 1, "a", "requests", 3, None)
            .encode(),
    ]);
    check_rollback(fresh, incoming);
}

#[test]
fn refusing_an_uncertain_increase_restores_the_unconfirmed_start() {
    let initial = envelope(&[Frame::new(1, 1)
        .total(NOW, "a", "r", 10, Some(LONG_AGO))
        .total(NOW + 20, "a", "r", 1000, None)
        .encode()]);
    let fresh = || {
        let mut engine = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
        engine.apply(NOW, &initial).unwrap();
        engine
    };
    let incoming = envelope(&[Frame::new(1, 2)
        .total(NOW + 30, "a", "r", 1003, Some(NOW + 7))
        .encode()]);
    check_rollback(fresh, incoming);
}

fn check_rollback(fresh: impl Fn() -> Engine, incoming: Envelope) {
    let mut baseline = fresh();
    let before = alloc::allocations();
    baseline.prepare(NOW + SECOND, &incoming).unwrap();
    let count = alloc::allocations() - before;
    assert_eq!(baseline.logged(), 1);
    assert_eq!(baseline.seal(NOW), Err(StoreError::Backpressure));
    let (_, allocations) = alloc::refuse(0, alloc::Refusal::Onward, || baseline.abort_append());
    assert_eq!(allocations, 0);
    assert_unchanged(baseline, fresh(), &incoming);
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        for after in 0..count {
            let mut engine = fresh();
            let (result, _) =
                alloc::refuse(after, refusal, || engine.prepare(NOW + SECOND, &incoming));
            if result.is_ok() {
                // An optional allocation (e.g. the digest cache) may be dispensable.
                engine.commit_append().unwrap();
            } else {
                assert_unchanged(engine, fresh(), &incoming);
            }
        }
    }
}

fn wide(id: u64) -> Vec<u8> {
    let mut batch = wire::Batch::new(wire::RunId::new(1).unwrap(), id);
    let mut event = wire::Event::new(id, NOW, "a", "open", wire::Labels::empty()).unwrap();
    for name in ["x", "y"] {
        event.push_field(name, &"x".repeat(200)).unwrap();
    }
    batch.push_event(event).unwrap();
    batch.encode().unwrap()
}

#[test]
fn real_placement_decides_each_frame_before_the_write() {
    for spare in [700, 510, 512] {
        let mut config = bounded(spare);
        let mut gauges = Frame::new(1, 3);
        for i in 0..5 {
            gauges = gauges.gauge(NOW + i, "a", "load", i as i64);
        }
        let frames = match spare {
            700 => vec![
                Frame::new(1, 2).event(2, NOW, "a", "open").encode(),
                gauges.encode(),
            ],
            510 => {
                config.max_children_per_prefix = 1;
                vec![
                    wide(2),
                    Frame::new(1, 3)
                        .event(3, NOW, "b", "open")
                        .event(4, NOW, "b", "open")
                        .event(5, NOW, "b", "open")
                        .encode(),
                    Frame::new(1, 4).event(5, NOW, "b", "open").encode(),
                ]
            }
            _ => {
                config.max_series_per_scope = 1;
                config.max_coverage_bytes = 1;
                vec![
                    Frame::new(1, 2)
                        .total(LONG_AGO, "a", "old", 5, Some(LONG_AGO - 1))
                        .encode(),
                    gauges.encode(),
                ]
            }
        };
        let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
        if spare == 700 {
            engine.apply(NOW, &envelope(&[wide(1)])).unwrap();
            flush(&mut engine);
        }
        let incoming = envelope(&frames);
        let logged = engine.logged();
        // A fifth gauge cannot replace the envelope's first one. The
        // prefix and oversized sample limits still commit marked drops.
        if spare != 510 {
            assert_eq!(engine.prepare(NOW, &incoming), Err(StoreError::Limit));
            assert_eq!(engine.logged(), logged);
            assert!(!engine.needs_flush(NOW));
            continue;
        }
        let record = engine
            .prepare(NOW, &incoming)
            .unwrap_or_else(|e| panic!("{spare}: {e:?}"));
        assert!(!record.is_empty());
        assert_eq!(engine.logged(), logged);
        engine.commit_append().unwrap();
        assert_eq!(engine.logged(), logged + 1);
        assert_eq!(engine.prepare(NOW, &incoming), Err(StoreError::Duplicate));
        assert!(engine.ring_bytes() <= config.max_ring_bytes);
        flush(&mut engine);
    }
}

#[test]
fn an_entire_envelope_reopens_as_blocks_without_populating_the_window() {
    let world = World::default();
    let mut live = Engine::new(small(LOGGED), 1, 2, NOW + 71 * SECOND).unwrap();
    let frames: Vec<_> = script().into_iter().map(|sent| sent.frame).collect();
    let record = live.prepare(NOW, &envelope(&frames)).unwrap();
    live.commit_append().unwrap();
    world
        .state()
        .files
        .insert("00000000000000000001.log".into(), record);
    let recovered = world.open(small(LOGGED), NOW).unwrap();
    assert_eq!(
        recovered.engine().ring_bytes(),
        Engine::new(small(LOGGED), 1, 2, NOW).unwrap().ring_bytes()
    );
    assert_eq!(recovered.engine().covered(), 1);
    assert_eq!(recovered.engine().logged(), live.logged());
    assert_eq!(recovered.engine().stream_count(), live.stream_count());
    check_script(&world.stored(), "one resolved envelope");
}

#[test]
fn a_later_frame_can_refuse_after_history_seeding_events_and_samples() {
    let fresh = || {
        let mut engine = Engine::new(bounded(8192), 1, 2, NOW).unwrap();
        engine
            .apply(
                NOW,
                &envelope(&[Frame::new(1, 1)
                    .total(NOW, "a", "n", 2, Some(START))
                    .event(1, NOW, "a", "open")
                    .encode()]),
            )
            .unwrap();
        engine
    };
    let mut engine = fresh();
    let mut incoming = envelope(&[
        Frame::new(1, 2)
            .total(LONG_AGO, "b", "n", 8, Some(LONG_AGO - 1))
            .total(NOW + 1, "b", "n", 13, Some(LONG_AGO - 1))
            .total(NOW + 1, "a", "n", 5, Some(START))
            .event(2, NOW, "a", "open")
            .encode(),
        histogram_batch(3, NOW, 50),
    ]);
    incoming.set_request(99, NOW + HOUR);
    assert_eq!(
        engine.prepare(NOW + SECOND, &incoming),
        Err(StoreError::Backpressure)
    );
    assert!(engine.needs_flush(NOW));
    assert!(!fresh().needs_flush(NOW));
    assert_same_data(engine, fresh(), &incoming);
}

#[test]
fn a_flushed_event_is_still_a_duplicate_in_the_live_window() {
    let world = World::default();
    let mut driver = world.open(bounded(510), NOW).unwrap();
    let source = system(1);
    commit(
        &mut driver,
        NOW,
        &source,
        &Frame::new(1, 1).event(1, NOW, "a", "open").encode(),
    );
    driver.flush(NOW).unwrap();
    let mut frame = Frame::new(1, 2);
    for seq in 1..=3 {
        frame = frame.event(seq, NOW, "a", "open");
    }
    commit(&mut driver, NOW, &source, &frame.encode());
    driver.flush(NOW).unwrap();
    let stored = world.stored();
    assert_eq!(stored.events.len(), 3);
    assert!(stored.events.values().all(|count| *count == 1));
}

#[test]
fn logged_histograms_use_the_space_released_at_the_collectors_clock() {
    let mut sizing = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
    let empty = sizing.ring_bytes();
    let later = NOW + 101;
    let incoming = envelope(&[histogram_batch(2, later, 1)]);
    sizing.apply(later, &incoming).unwrap();
    let mut config = bounded(sizing.ring_bytes() - empty);
    config.window_ms = 100;
    config.flush_ms = 50;
    for events in [false, true] {
        let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
        let mut frame = Frame::new(1, 1);
        for i in 1..=3 {
            frame = if events {
                frame.event(i, NOW, "b", "open")
            } else {
                frame.gauge(NOW, "b", &format!("g{i}"), 3)
            };
        }
        engine.apply(NOW, &envelope(&[frame.encode()])).unwrap();
        flush(&mut engine);
        assert_eq!(
            engine.prepare(NOW, &incoming),
            Err(StoreError::Backpressure)
        );
        // The host clock was corrected backwards after advancing the collector.
        // Eligibility and actual placement both use the collector's later time.
        engine.advance_clock(later);
        engine.admit(NOW, &incoming).unwrap();
        let record = engine.prepare(NOW, &incoming).unwrap();
        assert!(record_at(&record, 0).unwrap().is_some());
        assert_eq!(engine.logged(), 1);
        engine.commit_append().unwrap();
        assert_eq!(engine.logged(), 2);
        assert_eq!(engine.ring_bytes(), sizing.ring_bytes());
    }
}

#[test]
fn a_flushed_ended_series_can_give_its_slot_to_a_new_gauge() {
    let world = World::default();
    let mut config = small(LOGGED);
    config.max_series = 1;
    config.max_series_per_scope = 1;
    let mut driver = world.open(config, NOW).unwrap();
    let first = Frame::new(1, 1)
        .gauge(NOW, "a", "first", 1)
        .sample(
            NOW + 1,
            "a",
            "first",
            &[],
            wire::SeriesKind::GaugeInt,
            None,
            wire::SampleValue::EndOfSeries,
        )
        .encode();
    commit(&mut driver, NOW, &system(1), &first);
    driver.flush(NOW).unwrap();
    let second = Frame::new(1, 2).gauge(NOW + 2, "b", "second", 2).encode();
    commit(&mut driver, NOW, &system(1), &second);
    driver.flush(NOW).unwrap();
    let stored = world.stored();
    assert_eq!(stored.of("second").next().unwrap().signed, [2]);
}

#[test]
fn an_aborted_write_cannot_rewind_expiry() {
    let mut config = small(LOGGED);
    config.window_ms = 100;
    config.flush_ms = 50;
    let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
    let event = envelope(&[Frame::new(1, 1).event(1, NOW, "a", "open").encode()]);
    engine.apply(NOW, &event).unwrap();
    flush(&mut engine);
    engine.advance_clock(NOW + 90);
    let next = envelope(&[Frame::new(1, 2).event(1, NOW, "a", "open").encode()]);
    engine.prepare(NOW + 101, &next).unwrap();
    engine.abort_append();
    // Only the original expiry clock permits this step without a jump.
    engine.admit(NOW + 201, &next).unwrap();
    let before = engine.ring_bytes();
    engine.apply(NOW + 90, &next).unwrap();
    assert_eq!(engine.ring_bytes(), before);
}

#[test]
fn a_flushed_histogram_can_pay_for_its_replacement() {
    let first = envelope(&[histogram_batch(1, NOW, 1)]);
    let mut sizing = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
    sizing.apply(NOW, &first).unwrap();
    let mut config = small(LOGGED);
    config.max_ring_bytes = sizing.ring_bytes();
    let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
    engine.apply(NOW, &first).unwrap();
    flush(&mut engine);
    let next = envelope(&[histogram_batch(2, NOW + 1, 1)]);
    engine.prepare(NOW, &next).unwrap();
    engine.abort_append();
    assert_eq!(engine.ring_bytes(), config.max_ring_bytes);
    engine.apply(NOW, &next).unwrap();
    assert_eq!(engine.ring_bytes(), config.max_ring_bytes);
    assert_eq!(engine.logged(), 2);
    flush(&mut engine);
}

#[test]
fn a_folded_histogram_pays_only_for_its_merged_buckets() {
    let mut config = small(LOGGED);
    config.max_series_per_scope = 1;
    let first = Frame::new(1, 1).gauge(NOW, "a", "first", 1).encode();
    let points = histogram_batch(2, NOW, 16);
    let mut sizing = Engine::new(config, 1, 2, NOW).unwrap();
    sizing
        .apply(NOW, &envelope(&[first.clone(), points.clone()]))
        .unwrap();
    config.max_ring_bytes = sizing.ring_bytes();
    let world = World::default();
    let mut driver = world.open(config, NOW).unwrap();
    commit(&mut driver, NOW, &system(1), &first);
    commit(&mut driver, NOW, &system(1), &points);
    driver.flush(NOW).unwrap();
    let stored = world.stored();
    let counts: Vec<_> = stored
        .of("latency")
        .flat_map(|row| &row.counts)
        .copied()
        .collect();
    assert_eq!(counts, [16 * 150]);
}

pub(super) fn blocks(engine: &mut Engine) -> BTreeMap<String, Vec<u8>> {
    assert!(engine.seal(NOW + SECOND).unwrap());
    let mut encoder = metrics_block::ZstdEncoder::new();
    while let Some(page) = engine.page() {
        let stored = encoder.compress(page, 1).unwrap();
        engine.supply(stored).unwrap();
    }
    engine.close().unwrap();
    let blocks = (0..engine.flush_block_count())
        .map(|at| {
            (
                engine.flush_key(at).unwrap().to_owned(),
                engine.flush_bytes(at).unwrap().to_vec(),
            )
        })
        .collect();
    engine.commit().unwrap();
    blocks
}

#[test]
fn a_returning_counter_reclaims_a_flushed_ended_slot_during_seed_and_retry() {
    let mut config = small(LOGGED);
    config.max_series = 1;
    config.max_series_per_scope = 1;
    let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
    let counter = Frame::new(1, 1)
        .total(NOW, "a", "hits", 11, Some(START))
        .sample(
            NOW + 1,
            "a",
            "hits",
            &[],
            wire::SeriesKind::CumulativeCounterInt,
            Some(START),
            wire::SampleValue::EndOfSeries,
        )
        .encode();
    engine.apply(NOW, &envelope(&[counter])).unwrap();
    assert_eq!(Stored::read(&blocks(&mut engine)).total("hits"), 11);
    let other = Frame::new(1, 2)
        .gauge(NOW + 2, "b", "other", 1)
        .sample(
            NOW + 3,
            "b",
            "other",
            &[],
            wire::SeriesKind::GaugeInt,
            None,
            wire::SampleValue::EndOfSeries,
        )
        .encode();
    engine.apply(NOW, &envelope(&[other])).unwrap();
    assert_eq!(
        Stored::read(&blocks(&mut engine))
            .of("other")
            .next()
            .unwrap()
            .signed,
        [1]
    );
    let returning = envelope(&[Frame::new(1, 3)
        .total(NOW + 4, "a", "hits", 17, Some(START))
        .encode()]);
    let record = engine.prepare(NOW, &returning).unwrap();
    engine.abort_append();
    // The flushed eviction may stand. The seed, incoming point, and batch ID cannot.
    assert_eq!(engine.logged(), 2);
    assert_eq!(engine.prepare(NOW, &returning).unwrap(), record);
    engine.commit_append().unwrap();
    assert_eq!(Stored::read(&blocks(&mut engine)).total("hits"), 6);
    assert_eq!(engine.prepare(NOW, &returning), Err(StoreError::Duplicate));
}

#[test]
fn frame_boundaries_preserve_marks_and_increases_without_a_flush() {
    fuzz::cases("journal frame boundaries", 32, |rng| {
        let mut config = small(LOGGED);
        config.max_children_per_prefix = 1 + rng.below(2) as u32;
        config.max_series_per_scope = 1 + rng.below(3) as u32;
        let mut together = Engine::new(config, 1, 2, NOW).unwrap();
        let mut apart = Engine::new(config, 1, 2, NOW).unwrap();
        let mut frames = Vec::new();
        for batch in 1..=2 {
            let mut frame = Frame::new(1, batch)
                .total(NOW + batch, "a", "hits", batch * 10, Some(START))
                .event(1, NOW, "a", "start");
            for i in 0..1 + rng.below(6) {
                let scope = *rng.pick(&["a", "b", "c", "a/sub"]);
                frame = frame
                    .gauge(NOW + batch, scope, &format!("load{i}"), i as i64)
                    .delta(NOW + batch, scope, "sent", i + 1)
                    .event(batch * 10 + i, NOW, scope, "step");
            }
            frames.push(frame.encode());
        }
        let both = envelope(&frames);
        let mut retried = Engine::new(config, 1, 2, NOW).unwrap();
        retried.prepare(NOW, &both).unwrap();
        retried.abort_append();
        assert!(same_window(&retried, &apart));
        retried.apply(NOW, &both).unwrap();
        together.apply(NOW, &both).unwrap();
        for frame in &frames {
            apart
                .apply(NOW, &envelope(std::slice::from_ref(frame)))
                .unwrap();
        }
        assert_eq!((together.logged(), apart.logged()), (1, 2));
        assert!(same_window(&together, &apart));
        let expected = blocks(&mut together);
        assert_eq!(expected, blocks(&mut apart));
        // An abort can advance a free slot's generation. Its next occupant
        // gets a fresh handle, but must produce the same persisted data.
        assert_eq!(expected, blocks(&mut retried));
    });
}

#[test]
fn a_torn_log_keeps_only_the_journal_pending_until_repair() {
    for loss in LOSSES {
        let world = World::default();
        let control = World::default();
        let mut writer = world.open(small(LOGGED), NOW).unwrap();
        let mut untouched = control.open(small(LOGGED), NOW).unwrap();
        let source = system(1);
        let first = Frame::new(1, 1)
            .total(NOW, "a", "hits", 11, Some(START))
            .encode();
        for driver in [&mut writer, &mut untouched] {
            commit(driver, NOW, &source, &first);
        }
        let more = Frame::new(1, 2)
            .total(NOW + 1, "a", "hits", 17, Some(START))
            .event(1, NOW, "a", "open")
            .encode();
        let next = Frame::new(1, 3).delta(NOW + 2, "b", "bytes", 7).encode();
        let frames = [more, next];
        let mut incoming = envelope(&frames);
        incoming.set_request(99, NOW + HOUR);
        let send = |driver: &mut StoreDriver| {
            driver.append_all(
                NOW,
                &source,
                &[&frames[0], &frames[1]],
                Some((99, NOW + HOUR)),
            )
        };
        // Lose the write or its answer, then fail the first repair as well.
        for fault in [loss, Loss::Nothing] {
            world.arm(Some(Fault {
                at: 1,
                loss: fault,
                is_crash: false,
            }));
            assert_eq!(send(&mut writer), AppendOutcome::Ambiguous);
            assert_eq!(writer.engine().logged(), 1);
            assert_eq!(writer.engine().admit(NOW, &incoming), Ok(()));
            assert!(same_window(writer.engine(), untouched.engine()));
        }
        assert_eq!(world.state().failures, 2);
        assert_eq!(send(&mut writer), AppendOutcome::Committed);
        assert_eq!(send(&mut untouched), AppendOutcome::Committed);
        assert_eq!(send(&mut writer), AppendOutcome::Duplicate);
        writer.flush(NOW).unwrap();
        untouched.flush(NOW).unwrap();
        assert_eq!(world.state().objects, control.state().objects);
        assert_eq!(world.stored().total("hits"), 17);
    }
}

/// The real descriptor failures are injected by tests/metrics_server/objects.sh.
/// Exercise the two fallible journal transitions on either side of that write too.
#[test]
fn failed_reservation_and_length_acknowledgement_leave_no_live_append() {
    let first = envelope(&[Frame::new(1, 1).delta(NOW, "a", "hits", 3).encode()]);
    let next = envelope(&[Frame::new(1, 2)
        .delta(NOW, "b", "hits", 7)
        .event(1, NOW, "b", "open")
        .encode()]);
    let initial = || {
        let mut engine = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
        let mut journal = Journal::new();
        let record = engine.prepare(NOW, &first).unwrap();
        journal.append(&engine).unwrap();
        journal.appended(record.len() as u64).unwrap();
        engine.commit_append().unwrap();
        (engine, journal, record)
    };
    let (mut engine, _, _) = initial();
    engine.prepare(NOW, &next).unwrap();
    let mut empty = Journal::new();
    let (result, refused) = alloc::refuse(0, alloc::Refusal::Once, || empty.append(&engine));
    assert!(refused > 0);
    assert_eq!(result, Err(StoreError::Allocation));
    engine.abort_append();
    assert_eq!((empty.repair(), empty.active()), (None, None));
    assert_unchanged(engine, initial().0, &next);

    let (mut engine, mut journal, first_bytes) = initial();
    let world = World::default();
    let mut disk = world.clone();
    let name = journal.active().unwrap().to_owned();
    disk.append(&name, &first_bytes).unwrap();
    let bytes = engine.prepare(NOW, &next).unwrap();
    journal.append(&engine).unwrap();
    disk.append(&name, &bytes).unwrap();
    // An impossible length forces the checked-add failure after a successful write.
    assert_eq!(journal.appended(u64::MAX), Err(StoreError::Limit));
    engine.abort_append();
    let len = journal.repair().unwrap();
    assert_eq!(len, first_bytes.len() as u64);
    disk.truncate(&name, len).unwrap();
    journal.repaired();
    assert_eq!(world.read(&name).unwrap(), first_bytes);
    assert_unchanged(engine, initial().0, &next);
}

#[test]
fn every_allocation_before_a_pin_refusal_leaves_the_envelope_retryable() {
    for events in [false, true] {
        let c = bounded(512);
        let initial = envelope(&[if events {
            Frame::new(1, 1)
                .event(1, NOW, "a", "open")
                .event(2, NOW, "a", "open")
                .encode()
        } else {
            (1..=4)
                .fold(Frame::new(1, 1), |f, i| f.delta(NOW + i, "a", "hits", i))
                .encode()
        }]);
        let incoming = envelope(&[
            Frame::new(1, 2)
                .delta(LONG_AGO, "a", "historical", 5)
                .encode(),
            if events {
                Frame::new(1, 3).event(3, NOW, "a", "open").encode()
            } else {
                Frame::new(1, 3).delta(NOW + 5, "a", "hits", 5).encode()
            },
        ]);
        let fresh = || {
            let mut e = Engine::new(c, 1, 2, NOW).unwrap();
            e.apply(NOW, &initial).unwrap();
            e
        };
        let mut reference = fresh();
        let before = alloc::allocations();
        assert_eq!(
            reference.prepare(NOW, &incoming),
            Err(StoreError::Backpressure)
        );
        let count = alloc::allocations() - before;
        assert!(reference.needs_flush(NOW));
        for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
            for after in 0..count {
                let mut e = fresh();
                let (result, _) = alloc::refuse(after, refusal, || e.prepare(NOW, &incoming));
                assert!(
                    matches!(
                        result,
                        Err(StoreError::Allocation | StoreError::Backpressure)
                    ),
                    "{after} {result:?}"
                );
                assert_eq!(e.needs_flush(NOW), result == Err(StoreError::Backpressure));
                assert_same_data(e, fresh(), &incoming);
            }
        }
    }
}

#[test]
fn refusing_two_frames_does_not_publish_either_on_abort_or_oom() {
    let mut config = small(LOGGED);
    config.max_children_per_prefix = 1;
    let first = envelope(&[Frame::new(1, 1).gauge(NOW, "b", "kept", 7).encode()]);
    check_rollback(
        || {
            let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
            engine.apply(NOW, &first).unwrap();
            engine
        },
        envelope(&[
            Frame::new(1, 2).gauge(NOW, "a", "lost", 1).encode(),
            Frame::new(1, 3).event(1, NOW, "c", "lost").encode(),
        ]),
    );
}

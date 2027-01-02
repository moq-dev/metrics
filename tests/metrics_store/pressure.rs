//! Force each eviction path through the driver. Read the compressed blocks
//! independently, including after replay of the last acknowledged record.
use super::*;

use super::recovery::bounded;

#[test]
fn a_full_series_keeps_accepting_batches_after_flush_and_wrap() {
    let world = World::default();
    let mut config = small(LOGGED);
    config.max_points_per_series = 1025;
    let mut driver = world.open(config, NOW).unwrap();
    for batch in 0..3 {
        let mut frame = Frame::new(1, batch + 1);
        for i in 1..=1024 {
            frame = frame.delta(NOW + batch * 1024 + i, "a", "hits", batch * 1024 + i);
        }
        commit(&mut driver, NOW, &system(1), &frame.encode());
        assert_eq!(driver.engine().flushed(), batch);
        assert!(driver.engine().needs_flush(NOW));
    }
    drop(driver);
    let mut driver = world.open(config, NOW).unwrap();
    driver.flush(NOW).unwrap();
    let stored = world.stored();
    let mut values: Vec<_> = stored
        .of("hits")
        .flat_map(|c| c.counts.iter().copied())
        .collect();
    values.sort_unstable();
    assert_eq!(values, (1..=3072).collect::<Vec<_>>());
}

#[test]
fn event_slots_wrap_across_scopes_and_within_one_scope() {
    let world = World::default();
    let mut config = small(LOGGED);
    config.max_events_per_scope = 1025;
    let mut driver = world.open(config, NOW).unwrap();
    // Once all slots are occupied, the new scope needs flushed slots
    // belonging to others even after inserting its first event.
    let scopes = ["a", "a", "b", "c", "d", "e", "f"];
    for (index, scope) in scopes.iter().enumerate() {
        let mut frame = Frame::new(1, index as u64 + 1);
        for seq in 1..=1024 {
            frame = frame.event(index as u64 * 1024 + seq, NOW, scope, "joined");
        }
        commit(&mut driver, NOW, &system(1), &frame.encode());
        assert_eq!(driver.engine().flushed(), index as u64);
    }
    drop(driver);
    let mut driver = world.open(config, NOW).unwrap();
    driver.flush(NOW).unwrap();
    let stored = world.stored();
    assert_eq!(stored.events.len(), scopes.len() * 1024);
    for ((scope, _, _, _, _, seq), count) in &stored.events {
        assert_eq!(scope, scopes[(*seq as usize - 1) / 1024]);
        assert_eq!(*count, 1);
    }
}

#[test]
fn a_record_cannot_push_out_its_own_first_frame() {
    let world = World::default();
    let mut config = small(LOGGED);
    config.max_points_per_series = 1025;
    config.max_events_per_scope = 1025;
    let mut driver = world.open(config, NOW).unwrap();
    for path in ["points", "scope", "global"] {
        let count = if path == "global" { 4 } else { 2 };
        let mut frames: Vec<_> = (1..=count)
            .map(|batch| {
                let mut frame = Frame::new(1, batch);
                for i in 1..=1024 {
                    let seq = (batch - 1) * 1024 + i;
                    frame = match path {
                        "points" => frame.delta(NOW + seq, "a", "hits", seq),
                        "scope" => frame.event(seq, NOW, "a", "joined"),
                        _ => frame.event(seq, NOW, &format!("t{batch}"), "joined"),
                    };
                }
                frame.encode()
            })
            .collect();
        if path == "global" {
            // Exactly fill all 4 * 1025 slots before the first event of
            // another scope must take the globally oldest event.
            let mut fill = Frame::new(1, 5);
            for i in 1..=4 {
                fill = fill.event(4096 + i, NOW, &format!("t{i}"), "joined");
            }
            frames.push(fill.encode());
            frames.push(Frame::new(1, 6).event(4101, NOW, "t5", "joined").encode());
        }
        let refs: Vec<_> = frames.iter().map(Vec::as_slice).collect();
        assert_eq!(
            driver.append_all(NOW, &system(1), &refs, None),
            AppendOutcome::Refused(StoreError::Limit),
            "{path}"
        );
        assert!(!driver.engine().needs_flush(NOW));
        assert_eq!(driver.engine().logged(), 0);
        assert!(world.files_ending(".log").is_empty());
    }
    commit(
        &mut driver,
        NOW,
        &system(1),
        &Frame::new(1, 1).delta(NOW, "b", "hits", 3).encode(),
    );
    driver.flush(NOW).unwrap();
    assert_eq!(world.stored().total("hits"), 3);
}

#[test]
fn byte_pressure_waits_for_durable_flush_then_replays_once() {
    // On the native targets these leave space for a four-point buffer
    // without its next growth, two wide histograms, or two events.
    for (spare, path, first_full) in [(512, "points", 4), (4060, "buckets", 2), (510, "events", 2)]
    {
        for failure in [1, 2] {
            // writing the flush file, then publishing a block
            let world = World::default();
            let config = bounded(spare);
            let mut driver = world.open(config, NOW).unwrap();
            let source = system(1);
            let frame = |id| match path {
                "points" => Frame::new(1, id).delta(NOW + id, "a", "hits", id).encode(),
                "buckets" => histogram_batch(id, NOW + id, 1),
                _ => Frame::new(1, id).event(id, NOW, "a", "joined").encode(),
            };
            for id in 1..=first_full {
                commit(&mut driver, NOW, &source, &frame(id));
            }
            assert!(!driver.engine().needs_flush(NOW));
            let before = driver.engine().ring_bytes();
            assert!(before <= config.max_ring_bytes);
            let next = frame(first_full + 1);
            for at in [failure, 1, 1] {
                world.arm(Some(Fault {
                    at,
                    loss: Loss::Nothing,
                    is_crash: false,
                }));
                assert_eq!(
                    driver.append(NOW, &source, &next),
                    AppendOutcome::Refused(StoreError::Backpressure),
                    "{path}"
                );
                assert!(driver.engine().needs_flush(NOW));
                assert_eq!(driver.engine().logged(), first_full);
                assert_eq!(driver.engine().ring_bytes(), before);
                assert!(!driver.engine().is_halted());
            }
            world.arm(None);
            commit(&mut driver, NOW, &source, &next);
            assert_eq!(driver.engine().flushed(), 1);
            drop(driver);
            let mut driver = world.open(config, NOW).unwrap();
            assert_eq!(driver.append(NOW, &source, &next), AppendOutcome::Duplicate);
            driver.flush(NOW).unwrap();
            let stored = world.stored();
            let mut times: Vec<_> = stored
                .chunks
                .iter()
                .flat_map(|c| c.times.iter().copied())
                .collect();
            times.sort_unstable();
            if path == "events" {
                assert_eq!(
                    stored.events.keys().map(|e| e.5).collect::<Vec<_>>(),
                    [1, 2, 3]
                );
                assert!(stored.events.values().all(|c| *c == 1));
            } else {
                assert_eq!(
                    times,
                    (1..=first_full + 1).map(|i| NOW + i).collect::<Vec<_>>()
                );
                if path == "points" {
                    assert_eq!(stored.total("hits"), 15);
                } else {
                    assert_eq!(stored.total("latency"), 450);
                }
            }
        }
    }
}

#[test]
fn byte_pressure_in_one_scope_leaves_others_their_slots() {
    let world = World::default();
    let config = bounded(768);
    let mut driver = world.open(config, NOW).unwrap();
    for id in 1..=12 {
        let scope = if id % 3 == 0 { "b" } else { "a" };
        commit(
            &mut driver,
            NOW,
            &system(1),
            &Frame::new(1, id).delta(NOW + id, scope, "hits", 1).encode(),
        );
        assert!(driver.engine().ring_bytes() <= config.max_ring_bytes);
    }
    assert!(driver.engine().flushed() > 0);
    driver.flush(NOW).unwrap();
    let totals = world.stored().totals(Resolution::Raw);
    assert_eq!(
        totals,
        BTreeMap::from([
            (("a".into(), "hits".into()), 8),
            (("b".into(), "hits".into()), 4)
        ])
    );
}

#[test]
fn events_in_prior_frames_count_against_ring_growth() {
    for spare in (700..=1500).step_by(25) {
        let world = World::default();
        let config = bounded(spare);
        let mut driver = world.open(config, NOW).unwrap();
        let first = Frame::new(1, 1).event(1, NOW, "a", "joined").encode();
        let mut second = Frame::new(1, 2);
        for i in 1..=5 {
            second = second.delta(NOW + i, "a", "hits", i);
        }
        let result = driver.append_all(NOW, &system(1), &[&first, &second.encode()], None);
        match result {
            AppendOutcome::Committed => {
                driver.flush(NOW).unwrap();
                let stored = world.stored();
                assert_eq!(stored.total("hits"), 15, "{spare}");
                assert_eq!(stored.events.len(), 1, "{spare}");
            }
            AppendOutcome::Refused(StoreError::Limit) => assert_eq!(driver.engine().logged(), 0),
            _ => panic!("{result:?} at {spare}"),
        }
    }
}

#[test]
fn only_the_scope_that_can_reuse_the_bytes_requests_a_flush() {
    let config = bounded(510);
    let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
    let envelope = |id, scope| {
        let mut e = Envelope::new(&system(1)).unwrap();
        e.push_frame(&Frame::new(1, id).event(id, NOW, scope, "joined").encode())
            .unwrap();
        e
    };
    for id in 1..=2 {
        let e = envelope(id, "a");
        engine.admit(NOW, &e).unwrap();
        engine.apply(NOW, &e).unwrap();
    }
    let before = engine.ring_bytes();
    let full = Err(StoreError::Backpressure);
    assert_eq!(engine.prepare(NOW, &envelope(3, "b")), full);
    assert!(!engine.needs_flush(NOW));
    assert_eq!(engine.prepare(NOW, &envelope(3, "a")), full);
    assert!(engine.needs_flush(NOW));
    assert_eq!(engine.ring_bytes(), before);
    assert_eq!(engine.logged(), 2);

    // Publishing A cannot release its event bytes to B. Even a mixed
    // envelope must stay retryable until A's entries expire.
    let mut stored = crate::append::blocks(&mut engine);
    let mut mixed = Envelope::new(&system(1)).unwrap();
    mixed
        .push_frame(
            &Frame::new(1, 3)
                .delta(LONG_AGO, "b", "hits", 4)
                .event(3, NOW + 1, "b", "joined")
                .encode(),
        )
        .unwrap();
    assert_eq!(engine.prepare(NOW, &mixed), full);
    assert!(!engine.needs_flush(NOW));
    assert_eq!(engine.logged(), 2);
    let later = NOW + config.window_ms + 1;
    engine.advance_clock(later);
    engine.apply(later, &mixed).unwrap();
    stored.extend(crate::append::blocks(&mut engine));
    let contents = Stored::read(&stored);
    assert_eq!(contents.events.len(), 3);
    assert_eq!(contents.total("hits"), 4);
}

#[test]
fn importing_history_cannot_take_bytes_away_after_admission() {
    for live in [false, true] {
        let mut mixed = Frame::new(1, 1);
        for i in 1..=5 {
            mixed = mixed.delta(NOW + i, "a", "hits", i);
        }
        mixed = mixed.total(LONG_AGO, "a", "total", 1, Some(LONG_AGO - 1));
        if live {
            mixed = mixed.total(NOW, "a", "total", 2, Some(LONG_AGO - 1));
        }
        let frame = mixed.encode();
        let world = World::default();
        // Enough to grow a series from four points to eight only if the
        // cumulative baseline that must be seeded first is overlooked.
        let mut driver = world.open(bounded(900), NOW).unwrap();
        assert_eq!(
            driver.append(NOW, &system(1), &frame),
            AppendOutcome::Refused(StoreError::Limit)
        );
        assert_eq!(driver.engine().logged(), 0);
        assert!(!driver.engine().is_halted());
        drop(driver);
        let config = bounded(2048);
        let mut driver = world.open(config, NOW).unwrap();
        commit(&mut driver, NOW, &system(1), &frame);
        drop(driver);
        let mut driver = world.open(config, NOW).unwrap();
        assert_eq!(
            driver.append(NOW, &system(1), &frame),
            AppendOutcome::Duplicate
        );
        driver.flush(NOW).unwrap();
        assert_eq!(world.stored().total("hits"), 15);
        assert_eq!(world.stored().total("total"), if live { 2 } else { 1 });
    }
}

#[test]
fn crashing_at_each_pressure_flush_write_preserves_every_acknowledgement() {
    let run = |fault: Option<Fault>| {
        let world = World::default();
        let config = bounded(512);
        let mut d = world.open(config, NOW).unwrap();
        let f = |id| Frame::new(1, id).delta(NOW + id, "a", "hits", id).encode();
        let source = system(1);
        for id in 1..=4 {
            commit(&mut d, NOW, &source, &f(id));
        }
        let before = world.state().writes.len();
        world.arm(fault);
        let outcome = d.append(NOW, &source, &f(5));
        let writes = world.state().writes.len() - before;
        assert_eq!(world.is_down(), fault.is_some());
        drop(d);
        world.arm(None);
        let mut d = world.open(config, NOW).unwrap();
        let retry = d.append(NOW, &source, &f(5));
        match outcome {
            AppendOutcome::Committed => assert_eq!(retry, AppendOutcome::Duplicate),
            AppendOutcome::Refused(StoreError::Backpressure) => {
                assert_eq!(retry, AppendOutcome::Committed)
            }
            AppendOutcome::Ambiguous => assert!(matches!(
                retry,
                AppendOutcome::Committed | AppendOutcome::Duplicate
            )),
            other => panic!("{other:?}"),
        }
        d.flush(NOW).unwrap();
        let mut values = world
            .stored()
            .of("hits")
            .flat_map(|chunk| chunk.counts.iter().copied())
            .collect::<Vec<_>>();
        values.sort_unstable();
        assert_eq!(values, [1, 2, 3, 4, 5]);
        writes as u64
    };
    let writes = run(None);
    assert!(writes >= 4);
    for at in 1..=writes {
        for loss in LOSSES {
            run(Some(Fault {
                at,
                loss,
                is_crash: true,
            }));
        }
    }
}

#[test]
fn a_seeded_baseline_can_release_bytes_even_before_its_first_live_sample() {
    let world = World::default();
    let mut c = small(LOGGED);
    c.max_coverage_bytes = 1;
    let source = system(1);
    let mut driver = world.open(c, NOW).unwrap();
    let fixed = driver.engine().ring_bytes();
    let total = Frame::new(1, 1)
        .total(NOW, "a", "requests", 10, Some(NOW - 1))
        .encode();
    commit(&mut driver, NOW, &source, &total);
    driver.flush(NOW).unwrap();
    drop(driver);

    // On restart the forgotten stream occupies a series slot and its
    // initial buffer. Leave exactly enough room for that baseline.
    let seeded = world.open(c, NOW).unwrap();
    c.max_ring_bytes = seeded.engine().ring_bytes();
    assert!(c.max_ring_bytes > fixed);
    drop(seeded);
    let mut driver = world.open(c, NOW).unwrap();
    assert_eq!(driver.engine().ring_bytes(), c.max_ring_bytes);
    // Reuse the existing prefix. The event stays live when the baseline expires.
    let event = Frame::new(1, 2).event(1, NOW + 1, "a", "joined").encode();
    assert_eq!(
        driver.append(NOW, &source, &event),
        AppendOutcome::Refused(StoreError::Backpressure)
    );
    assert!(!driver.engine().needs_flush(NOW));
    assert_eq!(driver.engine().logged(), 1);
    let later = NOW + c.window_ms + 1;
    driver.advance_clock(later);
    commit(&mut driver, later, &source, &event);
    driver.flush(later).unwrap();
    assert_eq!(world.stored().events.len(), 1);
}

//! Reopen an acknowledged log under conditions the writer never saw.
//! Compare the contents of the published blocks with the input, independently of the ring.
use super::*;

fn recover(
    world: &World,
    mut d: StoreDriver,
    config: StoreConfig,
    checkpoint: Option<bool>,
) -> StoreDriver {
    let Some(flush) = checkpoint else { return d };
    if flush {
        d.flush(NOW).unwrap();
    }
    drop(d);
    world.open(config, NOW).unwrap()
}

fn late(stored: &Stored, scope: &str) -> bool {
    stored
        .quality
        .iter()
        .any(|(_, name, q)| name == scope && q & 8 != 0)
}

#[test]
fn a_wide_import_cannot_leave_a_stale_histogram_in_the_ring() {
    let (config, first, history, next) = growing_histogram();
    for evict in [true, false] {
        let mut config = config;
        if evict {
            // Enough for the opening span, too little for the wide snapshot.
            config.max_coverage_bytes = 1024;
        }
        for checkpoint in [None, Some(false), Some(true)] {
            let world = World::default();
            let mut d = world.open(config, NOW - SECOND).unwrap();
            commit(&mut d, NOW - SECOND, &system(1), &first);
            assert_eq!(d.engine().stream_count(), 1);
            commit(&mut d, NOW, &system(1), &history);
            assert_eq!(d.engine().stream_count(), usize::from(!evict));
            let mut d = recover(&world, d, config, checkpoint);
            if checkpoint.is_some() {
                let stored = world.stored();
                assert_eq!(stored.total("h"), 110);
                assert!(late(&stored, "a"));
            }
            commit(&mut d, NOW, &system(1), &next);
            d.flush(NOW).unwrap();
            let stored = world.stored();
            assert_eq!(stored.total("other"), 7);
            let mut counts: Vec<_> = stored
                .of("h")
                .flat_map(|c| c.counts.iter().copied())
                .collect();
            counts.sort_unstable();
            assert_eq!(counts, [0, 10, 100], "{evict} {checkpoint:?}");
            assert!(late(&stored, "a"));
            assert!(!late(&stored, "b"));
            // Both the import and the live baseline carry their own warning.
            assert_eq!(stored.all_imports().len(), 2);
        }
    }
}

#[test]
fn an_inferred_start_cannot_prove_an_overlapping_restart() {
    let at = LONG_AGO;
    let config = small(LOGGED);
    for checkpoint in [None, Some(false), Some(true)] {
        for next in [NOW, at + 50] {
            let world = World::default();
            let mut d = world.open(config, NOW).unwrap();
            let first = Frame::new(1, 1).total(at + 20, "a", "r", 10, None).total(
                at + 40,
                "a",
                "r",
                1_000_000,
                None,
            );
            let earlier = Frame::new(1, 2).total(at + 10, "a", "r", 7, Some(at));
            for frame in [first, earlier] {
                commit(&mut d, NOW, &system(1), &frame.encode());
            }
            let mut d = recover(&world, d, config, checkpoint);
            let later = Frame::new(1, 3).total(next, "a", "r", 1_000_003, Some(at + 27));
            commit(&mut d, NOW, &system(1), &later.encode());
            // Replay the resolved increase and its quality mark as well.
            let mut d = recover(&world, d, config, checkpoint);
            d.flush(NOW).unwrap();
            let stored = world.stored();
            // 999,990 already counted, 7 + 3 from the backfill, then only 3.
            assert_eq!(stored.total("r"), 1_000_003, "{checkpoint:?} {next}");
            assert!(late(&stored, "a"), "{checkpoint:?} {next}");
            assert_eq!(stored.of("r").map(|c| c.resets).sum::<u64>(), 0);
            // The warning has the batch as its source even for live input.
            assert_eq!(stored.all_imports().len(), 3);
        }
    }
}

fn full_coverage(world: &World, config: StoreConfig) -> StoreDriver {
    let at = NOW - SECOND - config.window_ms;
    let mut d = world.open(config, NOW - SECOND).unwrap();
    // On the fourth insertion the two oldest leave coverage but remain
    // in the ring. The three remaining slots end at 40, 60 and 70.
    for (id, name, tick) in [
        (1, "b", 1),
        (2, "x", 2),
        (3, "c", 60),
        (4, "d", 70),
        (5, "r", 40),
    ] {
        let frame = Frame::new(1, id).total(at + tick, "a", name, 12, Some(at + tick - 1));
        commit(&mut d, NOW - SECOND, &system(1), &frame.encode());
    }
    assert_eq!(d.engine().stream_count(), 3);
    d
}

#[test]
fn closing_one_stream_cannot_displace_another_end_in_the_same_frame() {
    let mut config = small(LOGGED);
    config.max_coverage_bytes = 3 * 512;
    let at = NOW - SECOND - config.window_ms;
    for order in [[("b", 51), ("r", 55)], [("r", 55), ("b", 51)]] {
        for checkpoint in [None, Some(false), Some(true)] {
            let world = World::default();
            let mut d = full_coverage(&world, config);
            let mut frame = Frame::new(1, 6);
            for (name, tick) in order {
                frame = frame.sample(
                    at + tick,
                    "a",
                    name,
                    &[],
                    wire::SeriesKind::CumulativeCounterInt,
                    None,
                    wire::SampleValue::EndOfSeries,
                );
            }
            commit(&mut d, NOW, &system(1), &frame.encode());
            let mut d = recover(&world, d, config, checkpoint);
            let inside = Frame::new(1, 7).total(at + 53, "a", "r", 20, Some(at + 45));
            commit(&mut d, NOW, &system(1), &inside.encode());
            let later = Frame::new(1, 8).total(NOW, "a", "r", 18, None);
            commit(&mut d, NOW, &system(1), &later.encode());
            d.flush(NOW).unwrap();
            let stored = world.stored();
            assert_eq!(stored.total("r"), 12, "{order:?} {checkpoint:?}");
            assert!(late(&stored, "a"));
            assert_eq!(
                stored
                    .of("r")
                    .flat_map(|c| c.ends.iter().copied())
                    .collect::<Vec<_>>(),
                [at + 55]
            );
        }
    }
}

#[test]
fn restoring_a_second_stream_cannot_evict_the_baseline_being_imported() {
    let mut config = small(LOGGED);
    config.max_coverage_bytes = 3 * 512;
    let at = NOW - SECOND - config.window_ms;
    for kind in [
        wire::SeriesKind::UntypedEndOfSeries,
        wire::SeriesKind::CumulativeCounterInt,
    ] {
        for checkpoint in [None, Some(false), Some(true)] {
            let world = World::default();
            let mut d = full_coverage(&world, config);
            // Both points are now history. Restoring b too early would displace r.
            let frame = Frame::new(1, 6)
                .total(at + 50, "a", "r", 15, Some(at + 39))
                .sample(
                    at + 51,
                    "a",
                    "b",
                    &[],
                    kind,
                    None,
                    wire::SampleValue::EndOfSeries,
                );
            commit(&mut d, NOW, &system(1), &frame.encode());
            let mut d = recover(&world, d, config, checkpoint);
            // The imported total also has to reach the next live write.
            let after = Frame::new(1, 7).total(NOW + 1, "a", "r", 18, Some(at + 39));
            commit(&mut d, NOW, &system(1), &after.encode());
            // A restart cannot make a snapshot before b's end count again.
            let inside = Frame::new(1, 8).total(at + 45, "a", "b", 20, Some(at + 30));
            commit(&mut d, NOW, &system(1), &inside.encode());
            d.flush(NOW).unwrap();
            let stored = world.stored();
            let mut counts: Vec<_> = stored
                .of("r")
                .flat_map(|c| c.counts.iter().copied())
                .collect();
            counts.sort_unstable();
            assert_eq!(counts, [3, 3, 12], "{checkpoint:?}");
            assert_eq!(stored.total("r"), 18, "{checkpoint:?}");
            assert_eq!(stored.total("b"), 12, "{checkpoint:?}");
            assert!(late(&stored, "a"));
            assert_eq!(
                stored
                    .of("b")
                    .flat_map(|c| c.ends.clone())
                    .collect::<Vec<_>>(),
                [at + 51]
            );
        }
    }
}

#[test]
fn a_late_live_end_breaks_continuity_before_a_backfill() {
    let config = small(LOGGED);
    for kind in [
        wire::SeriesKind::CumulativeCounterInt,
        wire::SeriesKind::UntypedEndOfSeries,
    ] {
        for checkpoint in [None, Some(false), Some(true)] {
            let world = World::default();
            let mut d = world.open(config, NOW).unwrap();
            let first = Frame::new(1, 1).total(NOW, "a", "r", 10, None).total(
                NOW + 20,
                "a",
                "r",
                1000,
                None,
            );
            for frame in [first, end(2, NOW + 5, "r", kind)] {
                commit(&mut d, NOW, &system(1), &frame.encode());
            }
            let mut d = recover(&world, d, config, checkpoint);
            let earlier = Frame::new(1, 3).total(LONG_AGO, "a", "r", 7, Some(LONG_AGO));
            let later = Frame::new(1, 4).total(NOW + 30, "a", "r", 1003, Some(NOW + 7));
            for frame in [earlier, later] {
                commit(&mut d, NOW, &system(1), &frame.encode());
            }
            d.flush(NOW).unwrap();
            let stored = world.stored();
            assert_eq!(stored.total("r"), 990 + 10 + 3, "{checkpoint:?}");
            assert!(late(&stored, "a"), "{checkpoint:?}");
        }
    }
}

#[test]
fn a_late_end_only_breaks_spans_it_intersects() {
    let config = small(LOGGED);
    for checkpoint in [None, Some(false), Some(true)] {
        let world = World::default();
        let mut d = world.open(config, NOW).unwrap();
        let first = Frame::new(1, 1)
            .total(NOW, "a", "earlier", 10, None)
            .total(NOW + 20, "a", "earlier", 1000, None)
            .total(NOW, "b", "inside", 10, None)
            .total(NOW + 20, "b", "inside", 1000, None);
        let kind = wire::SeriesKind::UntypedEndOfSeries;
        let markers = end(2, NOW - 1, "earlier", kind).sample(
            NOW + 5,
            "b",
            "inside",
            &[],
            kind,
            None,
            wire::SampleValue::EndOfSeries,
        );
        for frame in [first, markers] {
            commit(&mut d, NOW, &system(1), &frame.encode());
        }
        let mut d = recover(&world, d, config, checkpoint);
        let mut earlier = Frame::new(1, 3);
        let mut later = Frame::new(1, 4);
        for (scope, name) in [("a", "earlier"), ("b", "inside")] {
            earlier = earlier.total(LONG_AGO, scope, name, 7, Some(LONG_AGO));
            later = later.total(NOW + 30, scope, name, 4, Some(LONG_AGO));
        }
        for frame in [earlier, later] {
            commit(&mut d, NOW, &system(1), &frame.encode());
        }
        d.flush(NOW).unwrap();
        let stored = world.stored();
        // Only the uninterrupted span can recognize the earlier lifetime.
        assert_eq!(stored.total("earlier"), 1000);
        assert_eq!(stored.total("inside"), 1004);
        assert!(!late(&stored, "a"));
        assert!(late(&stored, "b"));
    }
}

#[test]
fn an_ended_sibling_cannot_hide_a_late_untyped_end() {
    let world = World::default();
    let mut d = world.open(small(LOGGED), NOW).unwrap();
    let first = Frame::new(1, 1)
        .total(NOW, "a", "r", 10, None)
        .total(NOW + 20, "a", "r", 1000, None)
        .gauge(NOW, "a", "r", 5);
    for frame in [
        first,
        end(2, NOW + 1, "r", wire::SeriesKind::GaugeInt),
        end(3, NOW + 5, "r", wire::SeriesKind::UntypedEndOfSeries),
        Frame::new(1, 4).total(LONG_AGO, "a", "r", 7, Some(LONG_AGO)),
        Frame::new(1, 5).total(NOW + 30, "a", "r", 4, Some(LONG_AGO)),
    ] {
        commit(&mut d, NOW, &system(1), &frame.encode());
    }
    d.flush(NOW).unwrap();
    let stored = world.stored();
    assert_eq!(stored.total("r"), 1004);
    assert!(late(&stored, "a"));
}

#[test]
fn mixed_start_streams_match_a_plain_sum_through_recovery() {
    fuzz::cases("mixed counter lifetimes", 24, |rng| {
        let mut config = small(LOGGED);
        config.max_coverage_bytes = 3 * 512;
        let world = World::default();
        let mut d = world.open(config, NOW).unwrap();
        let at = NOW - config.window_ms;
        let mut first = Frame::new(1, 1).total(at, "a", "idle", 1, Some(at)).total(
            at + 1,
            "a",
            "old",
            2,
            Some(at),
        );
        let mut backfill = Frame::new(1, 3);
        let mut next = Frame::new(1, 4);
        let mut live = Frame::new(1, 5);
        let mut expected = BTreeMap::new();
        let mut names = ["alpha", "beta", "gamma"];
        rng.shuffle(&mut names);
        for (i, name) in names.into_iter().enumerate() {
            let start = at + 5 + rng.below(4);
            let before = 8 + rng.below(30);
            let middle = before + 1 + rng.below(1000);
            let known = (i == 0).then_some(start);
            first = first.total(at + 20, "a", name, before, known).total(
                at + 40,
                "a",
                name,
                middle,
                known,
            );
            // Both the known and backfilled series have now counted through
            // middle. A hidden restart could have contributed part of that
            // total, so the reference counts only subsequent growth.
            backfill = backfill.total(at + 10, "a", name, rng.below(before), Some(start));
            let mut sum = middle;
            let mut total = middle;
            let mut since = if i == 0 {
                start
            } else {
                at + 21 + rng.below(18)
            };
            for step in 0..6 {
                let tick = at + 50 + step * 10;
                let added = rng.below(50);
                let restart = step > 0 && rng.one_in(3);
                if restart {
                    since = tick - 1;
                    total = 0;
                }
                total += added;
                sum += added;
                let reported = (step == 0 || restart || rng.one_in(2)).then_some(since);
                if tick < at + 80 {
                    next = next.total(tick, "a", name, total, reported);
                } else {
                    live = live.total(tick, "a", name, total, reported);
                }
            }
            expected.insert(name, sum);
        }
        commit(&mut d, NOW, &system(1), &first.encode());
        let kind = *rng.pick(&[
            wire::SeriesKind::UntypedEndOfSeries,
            wire::SeriesKind::CumulativeCounterInt,
        ]);
        let late_end = end(2, at + 25, names[2], kind);
        commit(&mut d, NOW, &system(1), &late_end.encode());
        let now = NOW + 80;
        let frames = [backfill, next, live];
        let restart = rng.below(3) as usize;
        for (i, frame) in frames.into_iter().enumerate() {
            if i == restart {
                if rng.one_in(2) {
                    d.flush(now).unwrap();
                }
                drop(d);
                d = world.open(config, now).unwrap();
            }
            commit(&mut d, now, &system(1), &frame.encode());
        }
        d.flush(now).unwrap();
        let stored = world.stored();
        for (name, sum) in expected {
            assert_eq!(stored.total(name), sum, "{name} restart={restart}");
        }
        assert!(late(&stored, "a"));
    });
}

#[test]
fn an_ended_counter_can_restart_and_end_again_after_reopen() {
    let at = LONG_AGO;
    let world = World::default();
    for (id, frame, now) in [
        (
            1,
            Frame::new(1, 1).total(at + 20, "a", "requests", 10, None),
            at + 25,
        ),
        (
            2,
            Frame::new(1, 2)
                .total(at + 30, "a", "requests", 12, None)
                .total(at + 40, "a", "requests", 20, None),
            at + 45,
        ),
    ] {
        let mut driver = world.open(small(LOGGED), now).unwrap();
        let frame = frame.sample(
            now,
            "a",
            "requests",
            &[],
            wire::SeriesKind::CumulativeCounterInt,
            None,
            wire::SampleValue::EndOfSeries,
        );
        commit(&mut driver, now, &system(1), &frame.encode());
        assert_eq!(driver.engine().logged(), id);
    }
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    let both = Frame::new(1, 3)
        .total(at + 10, "a", "requests", 7, Some(at))
        .total(at + 50, "a", "requests", 25, Some(at + 27));
    commit(&mut driver, NOW, &system(1), &both.encode());
    driver.flush(NOW).unwrap();
    assert_eq!(world.stored().total("requests"), 10 + 8 + 5);
}

#[test]
fn an_end_cannot_silently_cover_late_totals() {
    let at = LONG_AGO;
    for restart_first in [false, true] {
        let mut engine = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
        let mut input = Envelope::new(&system(1)).unwrap();
        let mut frames = [
            Frame::new(1, 1).total(at + 20, "a", "requests", 10, None),
            end(
                2,
                at + 50,
                "requests",
                wire::SeriesKind::CumulativeCounterInt,
            ),
            Frame::new(1, 3)
                .total(at + 30, "a", "requests", 12, None)
                .total(at + 40, "a", "requests", 20, None),
            Frame::new(1, 4).total(at + 60, "a", "requests", 25, None),
        ];
        if restart_first {
            frames.swap(2, 3);
        }
        for frame in frames {
            input.push_frame(&frame.encode()).unwrap();
        }
        engine.prepare(NOW, &input).unwrap();
        let summary = engine.commit_append().unwrap();
        // Two baselines and one end were stored. The intervening totals arrived late.
        assert_eq!((summary.stored, summary.dropped_late), (3, 2));
        let stored = Stored::read(&append::blocks(&mut engine));
        assert_eq!(stored.total("requests"), 0);
        assert!(
            stored
                .quality
                .iter()
                .any(|(_, scope, q)| scope == "a" && q & 8 != 0)
        );
    }
}

#[test]
fn explicit_start_uses_the_end_time_in_live_and_historical_frames() {
    let at = LONG_AGO;
    for live in [true, false] {
        for split in [true, false] {
            for (start, expected) in [(24, 2), (25, 2), (26, 12)] {
                let world = World::default();
                let now = if live { at + 30 } else { NOW };
                let mut driver = world.open(small(LOGGED), now).unwrap();
                let mut frame = Frame::new(1, 1)
                    .total(at + 20, "a", "requests", 10, None)
                    .sample(
                        at + 25,
                        "a",
                        "requests",
                        &[],
                        wire::SeriesKind::CumulativeCounterInt,
                        None,
                        wire::SampleValue::EndOfSeries,
                    );
                if split {
                    commit(&mut driver, now, &system(1), &frame.encode());
                    frame = Frame::new(1, 2);
                }
                frame = frame.total(at + 30, "a", "requests", 12, Some(at + start));
                commit(&mut driver, now, &system(1), &frame.encode());
                driver.flush(now).unwrap();
                assert_eq!(
                    world.stored().total("requests"),
                    expected,
                    "live={live} split={split} start={start}"
                );
            }
        }
    }
}

#[test]
fn an_interior_end_in_its_own_frame_stops_start_inference() {
    let at = LONG_AGO;
    for kind in [
        wire::SeriesKind::CumulativeCounterInt,
        wire::SeriesKind::UntypedEndOfSeries,
    ] {
        for live in [false, true] {
            for reopen in [false, true] {
                let world = World::default();
                let mut d = world.open(small(LOGGED), NOW).unwrap();
                let initial = Frame::new(1, 1)
                    .total(at + 20, "a", "requests", 10, None)
                    .total(at + 40, "a", "requests", 12, None);
                commit(&mut d, NOW, &system(1), &initial.encode());
                commit(
                    &mut d,
                    NOW,
                    &system(1),
                    &end(2, at + 25, "requests", kind).encode(),
                );
                if reopen {
                    drop(d);
                    d = world.open(small(LOGGED), NOW).unwrap();
                }
                let backfill = Frame::new(1, 3).total(at + 10, "a", "requests", 7, Some(at));
                let next = Frame::new(1, 4).total(
                    if live { NOW } else { at + 50 },
                    "a",
                    "requests",
                    15,
                    Some(at + 27),
                );
                commit(&mut d, NOW, &system(1), &backfill.encode());
                commit(&mut d, NOW, &system(1), &next.encode());
                d.flush(NOW).unwrap();
                // Already published 2, then 7 + 3 up to the first anchor.
                // Only 15 - 12 can be added beyond the second anchor.
                assert_eq!(
                    world.stored().total("requests"),
                    2 + 10 + 3,
                    "live={live} reopen={reopen}"
                );
            }
        }
    }
}

#[test]
fn a_repeated_end_keeps_the_first_boundary_until_a_restart() {
    let at = LONG_AGO;
    for live in [true, false] {
        for split in [false, true] {
            for separate_end in [false, true] {
                let world = World::default();
                let now = if live { at + 30 } else { NOW };
                let mut d = world.open(small(LOGGED), now).unwrap();
                let kind = wire::SeriesKind::CumulativeCounterInt;
                let mut frame = Frame::new(1, 1)
                    .total(at + 20, "a", "requests", 10, None)
                    .sample(
                        at + 25,
                        "a",
                        "requests",
                        &[],
                        kind,
                        None,
                        wire::SampleValue::EndOfSeries,
                    );
                if separate_end {
                    commit(&mut d, now, &system(1), &frame.encode());
                    frame = Frame::new(1, 2);
                }
                frame = frame.sample(
                    at + 27,
                    "a",
                    "requests",
                    &[],
                    kind,
                    None,
                    wire::SampleValue::EndOfSeries,
                );
                if split {
                    commit(&mut d, now, &system(1), &frame.encode());
                    if !live {
                        drop(d);
                        d = world.open(small(LOGGED), now).unwrap();
                    }
                    frame = Frame::new(1, 3);
                }
                let frame = frame.total(at + 30, "a", "requests", 12, Some(at + 26));
                commit(&mut d, now, &system(1), &frame.encode());
                d.flush(now).unwrap();
                let stored = world.stored();
                assert_eq!(
                    stored.total("requests"),
                    12,
                    "live={live} split={split} separate_end={separate_end}"
                );
                assert_eq!(
                    stored
                        .of("requests")
                        .flat_map(|c| &c.ends)
                        .copied()
                        .collect::<Vec<_>>(),
                    [at + 25],
                    "live={live} split={split} separate_end={separate_end}"
                );
            }
        }
    }
}

#[test]
fn only_an_accepted_snapshot_can_reopen_a_counter_between_ends() {
    let at = LONG_AGO;
    for kind in [
        wire::SeriesKind::CumulativeCounterInt,
        wire::SeriesKind::UntypedEndOfSeries,
    ] {
        let close = |frame: Frame, ts| {
            frame.sample(
                ts,
                "a",
                "r",
                &[],
                kind,
                None,
                wire::SampleValue::EndOfSeries,
            )
        };
        for split in [false, true] {
            // A stale lifetime between the markers must not make the second end effective.
            for intervening in [None, Some(at + 9), Some(at + 26)] {
                let world = World::default();
                let mut d = world.open(small(LOGGED), NOW).unwrap();
                let old = intervening.map(|_| at + 10);
                let mut frame = close(Frame::new(1, 1).total(at + 20, "a", "r", 10, old), at + 25);
                if split {
                    commit(&mut d, NOW, &system(1), &frame.encode());
                    drop(d);
                    d = world.open(small(LOGGED), NOW).unwrap();
                    frame = Frame::new(1, 2);
                }
                if intervening.is_some() {
                    frame = frame.total(at + 30, "a", "r", 12, intervening);
                }
                commit(&mut d, NOW, &system(1), &close(frame, at + 35).encode());
                drop(d);
                let mut d = world.open(small(LOGGED), NOW).unwrap();
                let mut expected = vec![at + 25];
                if intervening == Some(at + 26) {
                    expected.push(at + 35);
                } else {
                    let backfill = Frame::new(1, 3).total(at + 30, "a", "r", 12, Some(at + 26));
                    commit(&mut d, NOW, &system(1), &backfill.encode());
                }
                d.flush(NOW).unwrap();
                let stored = world.stored();
                let mut ends: Vec<_> = stored.of("r").flat_map(|c| c.ends.clone()).collect();
                ends.sort_unstable();
                assert_eq!(ends, expected, "split={split} intervening={intervening:?}");
                assert_eq!(stored.total("r"), if old.is_some() { 22 } else { 12 });
            }
        }
    }
}

#[test]
fn a_trailing_historical_end_survives_the_next_import() {
    let at = LONG_AGO;
    for kind in [
        wire::SeriesKind::CumulativeCounterInt,
        wire::SeriesKind::UntypedEndOfSeries,
    ] {
        for (alone, end_ms, reopen) in [
            (false, at + 25, false),
            (false, at + 25, true),
            (true, at + 25, true),
            (true, at + 20, false),
        ] {
            let world = World::default();
            let mut driver = world.open(small(LOGGED), NOW).unwrap();
            let first = Frame::new(1, 1).total(at + 20, "a", "requests", 10, None);
            if alone {
                commit(&mut driver, NOW, &system(1), &first.encode());
                if reopen {
                    drop(driver);
                    driver = world.open(small(LOGGED), NOW).unwrap();
                }
                commit(
                    &mut driver,
                    NOW,
                    &system(1),
                    &end(2, end_ms, "requests", kind).encode(),
                );
            } else {
                let first = first.sample(
                    end_ms,
                    "a",
                    "requests",
                    &[],
                    kind,
                    None,
                    wire::SampleValue::EndOfSeries,
                );
                commit(&mut driver, NOW, &system(1), &first.encode());
            }
            if reopen {
                driver.flush(NOW).unwrap();
                drop(driver);
                driver = world.open(small(LOGGED), NOW).unwrap();
            }
            let later = Frame::new(1, 3)
                .total(at + 30, "a", "requests", 12, None)
                .total(at + 40, "a", "requests", 20, None);
            commit(&mut driver, NOW, &system(1), &later.encode());
            let both = Frame::new(1, 4)
                .total(at + 10, "a", "requests", 7, Some(at))
                .total(at + 50, "a", "requests", 25, Some(at + 27));
            commit(&mut driver, NOW, &system(1), &both.encode());
            driver.flush(NOW).unwrap();
            assert_eq!(
                world.stored().total("requests"),
                10 + 8 + 5,
                "alone={alone} reopen={reopen} end={end_ms}"
            );
        }
    }
}

#[test]
fn a_backfill_cannot_bridge_an_end_and_restart_in_one_frame() {
    let at = LONG_AGO;
    for live in [true, false] {
        for kind in [
            wire::SeriesKind::CumulativeCounterInt,
            wire::SeriesKind::UntypedEndOfSeries,
        ] {
            let world = World::default();
            let now = if live { at + 40 } else { NOW };
            let mut driver = world.open(small(LOGGED), now).unwrap();
            let baseline = Frame::new(1, 1)
                .total(at + 20, "a", "requests", 10, None)
                .sample(
                    at + 25,
                    "a",
                    "requests",
                    &[],
                    kind,
                    None,
                    wire::SampleValue::EndOfSeries,
                )
                .total(at + 30, "a", "requests", 12, None)
                .total(at + 40, "a", "requests", 20, None);
            commit(&mut driver, now, &system(1), &baseline.encode());
            drop(driver);
            let mut driver = world.open(small(LOGGED), NOW).unwrap();
            let both = Frame::new(1, 2)
                .total(at + 10, "a", "requests", 7, Some(at))
                .total(at + 50, "a", "requests", 25, Some(at + 27));
            commit(&mut driver, NOW, &system(1), &both.encode());
            driver.flush(NOW).unwrap();
            // 10 in the first lifetime, then 8 + 5 since the baseline of 12.
            assert_eq!(world.stored().total("requests"), 10 + 8 + 5, "live={live}");
        }
    }
}

#[test]
fn an_unchanged_end_still_allows_learning_the_start() {
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    for frame in [
        Frame::new(1, 1).total(NOW, "a", "requests", 10, None),
        end(2, NOW, "requests", wire::SeriesKind::CumulativeCounterInt),
        Frame::new(1, 3).total(LONG_AGO, "a", "requests", 7, Some(LONG_AGO)),
        Frame::new(1, 4).total(NOW + 1, "a", "requests", 4, Some(LONG_AGO)),
    ] {
        commit(&mut driver, NOW, &system(1), &frame.encode());
    }
    driver.flush(NOW).unwrap();
    assert_eq!(world.stored().total("requests"), 10);
}

// The two endpoints (10 and 12) hide a reset to 3. Backfilling the
// first lifetime must not also give its start to the second lifetime.
#[test]
fn a_backfill_cannot_bridge_a_hidden_reset() {
    let at = LONG_AGO;
    for (live, restart, flush) in [
        (true, true, true),
        (false, false, false),
        (false, true, false),
        (false, true, true),
    ] {
        let world = World::default();
        let now = if live { at + 40 } else { NOW };
        let mut driver = world.open(small(LOGGED), now).unwrap();
        let baseline = Frame::new(1, 1)
            .total(at + 20, "a", "requests", 10, None)
            .total(at + 30, "a", "requests", 3, None)
            .total(at + 40, "a", "requests", 12, None);
        commit(&mut driver, now, &system(1), &baseline.encode());
        if flush {
            driver.flush(now).unwrap();
        }
        if restart {
            drop(driver);
            driver = world.open(small(LOGGED), NOW).unwrap();
        }
        let both = Frame::new(1, 2)
            .total(at + 10, "a", "requests", 7, Some(at))
            .total(at + 50, "a", "requests", 15, Some(at + 25));
        commit(&mut driver, NOW, &system(1), &both.encode());
        driver.flush(NOW).unwrap();
        let stored = world.stored();
        assert_eq!(stored.total("requests"), 10 + 15, "restart={restart}");
        assert_eq!(stored.of("requests").map(|c| c.resets).sum::<u64>(), 1);
    }
}

#[test]
fn a_backfill_keeps_the_inferred_start_for_the_next_import() {
    let at = LONG_AGO;
    for (restart, later_ms) in [(false, NOW), (false, at + 30), (true, at + 30), (true, NOW)] {
        let world = World::default();
        let mut driver = world.open(small(LOGGED), NOW).unwrap();
        let baseline = Frame::new(1, 1)
            .total(at + 20, "a", "requests", 10, None)
            .total(at + 21, "a", "requests", 12, None);
        let earlier = Frame::new(1, 2).total(at + 10, "a", "requests", 7, Some(at));
        for frame in [baseline, earlier] {
            commit(&mut driver, NOW, &system(1), &frame.encode());
        }
        if restart {
            drop(driver);
            driver = world.open(small(LOGGED), NOW).unwrap();
        }
        // A drop under the same start contributes zero.
        let later = Frame::new(1, 3).total(later_ms, "a", "requests", 4, Some(at));
        commit(&mut driver, NOW, &system(1), &later.encode());
        driver.flush(NOW).unwrap();
        assert_eq!(
            world.stored().total("requests"),
            12,
            "restart={restart} later={later_ms}"
        );
    }
}

#[test]
fn a_backfill_cannot_seed_zero_over_the_live_total() {
    for flush in [false, true] {
        let world = World::default();
        let mut config = small(LOGGED);
        config.max_coverage_bytes = 512; // one counter
        let mut driver = world.open(config, NOW).unwrap();
        for frame in [
            Frame::new(1, 1).total(NOW, "a", "requests", 10, Some(NOW)),
            Frame::new(1, 2).total(LONG_AGO, "a", "requests", 7, Some(LONG_AGO)),
            Frame::new(1, 3).total(NOW + 1, "a", "other", 1, Some(NOW)),
        ] {
            commit(&mut driver, NOW, &system(1), &frame.encode());
        }
        assert_eq!(driver.engine().stream_count(), 1);
        if flush {
            driver.flush(NOW).unwrap();
        }
        drop(driver);
        let mut driver = world.open(config, NOW).unwrap();
        let stored = world.stored();
        assert_eq!(stored.total("requests"), 7 + 10);
        let names = world.files_ending(".flush");
        assert_eq!(names.len(), 1);
        let file = FlushFile::decode(&world.state().files[&names[0]]).unwrap();
        assert_eq!(file.block_count(), 2);
        assert!(!stored.cursors[file.key(0).unwrap()].is_empty());
        assert!(!stored.imports[file.key(1).unwrap()].is_empty());
        let backfill = stored
            .of("requests")
            .find(|chunk| chunk.key == file.key(1).unwrap())
            .unwrap();
        assert_eq!(backfill.latest, None);
        let later = Frame::new(1, 4).total(NOW + 2, "a", "requests", 15, Some(NOW));
        commit(&mut driver, NOW, &system(1), &later.encode());
        driver.flush(NOW).unwrap();
        assert_eq!(world.stored().total("requests"), 7 + 15, "flush={flush}");
    }
}

pub(super) fn bounded(spare: u64) -> StoreConfig {
    let mut config = small(LOGGED);
    config.max_ring_bytes = Engine::new(config, 1, 2, NOW).unwrap().ring_bytes() + spare;
    config
}

fn assert_deltas(world: &World, last: u64) {
    let mut received: Vec<_> = world
        .stored()
        .of("hits")
        .flat_map(|chunk| {
            chunk
                .times
                .iter()
                .copied()
                .zip(chunk.counts.iter().copied())
        })
        .collect();
    received.sort_unstable();
    assert_eq!(
        received,
        (1..=last).map(|i| (NOW + i, i)).collect::<Vec<_>>()
    );
}

#[test]
fn two_full_frames_in_one_log_record_survive_a_1025_point_cap() {
    let world = World::default();
    let source = system(1);
    let mut driver = world
        .open(
            StoreConfig {
                max_points_per_series: 2048,
                ..small(LOGGED)
            },
            NOW,
        )
        .unwrap();
    let frames = [1, 2].map(|batch| {
        let mut frame = Frame::new(1, batch);
        for i in 1..=1024 {
            let seq = (batch - 1) * 1024 + i;
            frame = frame.delta(NOW + seq, "a", "hits", seq);
        }
        frame.encode()
    });
    let frames = frames.each_ref().map(Vec::as_slice);
    assert_eq!(
        driver.append_all(NOW, &source, &frames, None),
        AppendOutcome::Committed
    );
    assert_eq!(
        (driver.engine().logged(), driver.engine().covered()),
        (1, 0)
    );
    drop(driver);

    let config = StoreConfig {
        max_points_per_series: 1025,
        ..small(LOGGED)
    };
    let mut driver = world.open(config, NOW).unwrap();
    assert_eq!(
        (driver.engine().flushed(), driver.engine().covered()),
        (1, 1)
    );
    assert_eq!(
        driver.append_all(NOW, &source, &frames, None),
        AppendOutcome::Duplicate
    );
    assert_deltas(&world, 2048);
}

#[test]
fn recovery_never_readmits_history_against_a_smaller_staging_budget() {
    for timestamp in [NOW, LONG_AGO] {
        let world = World::default();
        let first = Frame::new(1, 1).delta(timestamp, "a", "hits", 1).encode();
        let mut second = Frame::new(1, 2);
        for i in 1..=100 {
            second = second.delta(timestamp + i, "a", "hits", i);
        }
        let second = second.encode();
        let config = StoreConfig {
            max_staged_bytes: (second.len() + first.len() / 2) as u64,
            ..small(LOGGED)
        };
        assert!((first.len() as u64) < config.max_staged_bytes / 2);
        let mut driver = world.open(small(LOGGED), NOW).unwrap();
        commit(&mut driver, NOW, &system(1), &first);
        assert!(!driver.engine().needs_flush(NOW));
        commit(&mut driver, NOW, &system(1), &second);
        assert_eq!(driver.engine().covered(), 0);
        drop(driver);
        let wall = NOW + config.window_ms + SECOND;
        let mut driver = world.open(config, wall).unwrap();
        driver.flush(wall).unwrap();
        let stored = world.stored();
        assert_eq!(stored.total("hits"), 5051);
        // On the log's clock only the already historical records are imports.
        assert_eq!(
            stored.all_imports().len(),
            if timestamp == NOW { 0 } else { 2 }
        );
        assert_eq!(
            stored.cursors.values().flatten().count() > 0,
            timestamp == NOW
        );
    }
}

#[test]
fn consecutive_records_with_the_same_clock_reopen_with_fewer_bytes() {
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    for id in 1..=11 {
        commit(
            &mut driver,
            NOW,
            &system(1),
            &Frame::new(1, id).delta(NOW + id, "a", "hits", id).encode(),
        );
    }
    assert_eq!(driver.engine().covered(), 0);
    drop(driver);
    let config = bounded(512);
    let mut driver = world.open(config, NOW).unwrap();
    assert_eq!(driver.engine().logged(), 11);
    driver.flush(NOW).unwrap();
    assert!(driver.engine().ring_bytes() <= config.max_ring_bytes);
    drop(driver);
    let _driver = world.open(config, NOW).unwrap();
    assert_deltas(&world, 11);
}

fn crash_during_recovery(fault: Option<Fault>) -> u64 {
    let world = World::default();
    let source = system(1);
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    commit(
        &mut driver,
        NOW,
        &source,
        &Frame::new(1, 1)
            .total(NOW, "b", "requests", 10, Some(START))
            .encode(),
    );
    driver.flush(NOW).unwrap();
    let mut first = Frame::new(1, 2);
    for i in 1..=20 {
        first = first.delta(NOW + i, "a", "hits", i);
    }
    let first = first.encode();
    let second = Frame::new(1, 3)
        .total(NOW + 1, "b", "requests", 12, Some(START))
        .event(1, NOW, "b", "joined")
        .encode();
    let frames = [first.as_slice(), second.as_slice()];
    assert_eq!(
        driver.append_all(NOW, &source, &frames, None),
        AppendOutcome::Committed
    );
    assert_eq!(driver.engine().covered(), 1);
    drop(driver);

    let config = bounded(512);
    let from = world.state().writes.len();
    world.arm(fault);
    let recovered = world.open(config, NOW);
    let writes = world.state().writes.len() - from;
    if fault.is_some() {
        assert!(world.is_down(), "{fault:?}");
    } else {
        assert_eq!(recovered.as_ref().unwrap().engine().covered(), 2);
    }
    drop(recovered);
    world.arm(None);
    let mut driver = world.open(config, NOW).unwrap();
    assert_eq!(
        driver.append_all(NOW, &source, &frames, None),
        AppendOutcome::Duplicate
    );
    assert_eq!(driver.engine().covered(), 2);
    assert_deltas(&world, 20);
    let stored = world.stored();
    assert_eq!(stored.total("requests"), 12, "{fault:?}");
    assert_eq!(stored.events.values().copied().collect::<Vec<_>>(), [1]);
    writes as u64
}

#[test]
fn crashing_at_every_write_of_an_oversized_record_counts_each_delta_once() {
    let writes = crash_during_recovery(None);
    assert!(writes >= 5); // flush file, two tenants, checkpoint and log removal
    for at in 1..=writes {
        for loss in LOSSES {
            crash_during_recovery(Some(Fault {
                at,
                loss,
                is_crash: true,
            }));
        }
    }
}

#[test]
fn forgotten_streams_seed_only_the_baseline_for_the_next_increase() {
    for coverage in [1, small(LOGGED).max_coverage_bytes] {
        let mut config = small(LOGGED);
        config.max_coverage_bytes = coverage;
        let run = |spare: Option<u64>| {
            let world = World::default();
            let mut d = world.open(config, NOW).unwrap();
            for (id, total) in [(1, 10), (2, 12), (3, 15), (4, 17)] {
                let f = Frame::new(1, id).total(NOW + id, "b", "requests", total, Some(START));
                commit(&mut d, NOW, &system(1), &f.encode());
                if id == 1 {
                    d.flush(NOW).unwrap();
                }
                if id == 3 {
                    if let Some(bytes) = spare {
                        drop(d);
                        let mut again = config;
                        again.max_ring_bytes = bounded(bytes).max_ring_bytes;
                        d = world.open(again, NOW).unwrap();
                        assert!(!d.flush(NOW).unwrap());
                        assert_eq!(d.engine().covered(), 3);
                    } else {
                        d.flush(NOW).unwrap();
                    }
                    assert_eq!(world.stored().total("requests"), 15);
                    if spare == Some(1) {
                        return world;
                    }
                }
            }
            d.flush(NOW).unwrap();
            assert_eq!(world.stored().total("requests"), 17);
            world
        };
        run(Some(1));
        assert_eq!(contents(&run(None)), contents(&run(Some(512))));
    }
}

#[test]
fn a_restart_before_the_next_sample_keeps_the_last_lifetime_in_log_order() {
    for kind in [
        Some(wire::SeriesKind::CumulativeCounterInt),
        Some(wire::SeriesKind::UntypedEndOfSeries),
        None,
    ] {
        for flush in [true, false] {
            let mut script = vec![step(
                NOW,
                Frame::new(1, 1).total(NOW, "a", "r", 10, None),
                false,
            )];
            let second = match kind {
                Some(k) => end(2, NOW + 1, "r", k),
                None => Frame::new(1, 2).total(NOW, "a", "r", 12, None),
            };
            script.push(step(NOW + 1, second, flush));
            let run = |restart: bool| {
                let world = World::default();
                let mut d = world.open(small(LOGGED), NOW).unwrap();
                for (at, _, frames, _) in &script {
                    commit(&mut d, *at, &system(1), &frames[0]);
                }
                if flush || !restart {
                    d.flush(NOW + 1).unwrap();
                }
                if restart {
                    drop(d);
                    d = world.open(small(LOGGED), NOW + 1).unwrap();
                }
                commit(
                    &mut d,
                    NOW + 2,
                    &system(1),
                    &Frame::new(1, 3).total(NOW + 2, "a", "r", 15, None).encode(),
                );
                d.flush(NOW + 2).unwrap();
                contents(&world)
            };
            assert_eq!(run(true), run(false), "{kind:?} flush={flush}");
        }
    }
}

// Compare decoded rows and the entire decompressed columns (including histogram
// buckets, event fields and interval starts). File hashes and cursor epochs change.
fn contents(world: &World) -> (Vec<String>, Vec<((u64, u64), Vec<String>, Vec<Vec<u8>>)>) {
    let mut blocks = Vec::new();
    for bytes in world.state().objects.values() {
        let index = metrics_block::Index::open(bytes, bytes.len() as u64).unwrap();
        let strings = (0..)
            .map_while(|i| index.text(i).map(str::to_owned))
            .collect();
        let pages = (0..index.page_count())
            .map(|i| {
                metrics_block::decompress(
                    index.stored(i, bytes).unwrap(),
                    index.page(i).unwrap().raw_len,
                )
                .unwrap()
            })
            .collect();
        blocks.push((index.time_range(), strings, pages));
    }
    blocks.sort();
    let mut stored = world.stored();
    let mut out = Vec::new();
    for chunk in &mut stored.chunks {
        chunk.key.clear();
        out.push(format!("{chunk:?} {:?} {:?}", chunk.starts, chunk.ends));
    }
    for (_, scope, q) in stored.quality {
        out.push(format!("mark {scope}={q}"));
    }
    out.push(format!("{:?}", stored.events));
    for imports in stored.imports.into_values() {
        out.push(format!("imports {imports:?}"));
    }
    out.sort();
    (out, blocks)
}

type Step = (u64, u64, Vec<Vec<u8>>, bool);
fn run(config: StoreConfig, script: &[Step], restart: bool) -> World {
    let world = World::default();
    let mut driver = world.open(config, NOW).unwrap();
    for (at, emitter, frames, flush) in script {
        let frames: Vec<_> = frames.iter().map(Vec::as_slice).collect();
        let result = driver.append_all(*at, &system(*emitter), &frames, None);
        assert!(
            matches!(result, AppendOutcome::Committed | AppendOutcome::Duplicate),
            "{result:?}"
        );
        if *flush {
            driver.flush(*at).unwrap();
        }
    }
    let last = script.last().unwrap().0;
    if restart {
        drop(driver);
        driver = world.open(config, last).unwrap();
    }
    driver.flush(last).unwrap();
    world
}
fn compare(config: StoreConfig, script: &[Step]) {
    let recovered = contents(&run(config, script, true));
    let live = contents(&run(config, script, false));
    assert_eq!(recovered.0, live.0);
    assert_eq!(recovered.1, live.1);
}

fn step(at: u64, f: Frame, flush: bool) -> Step {
    (at, 1, vec![f.encode()], flush)
}
fn end(id: u64, ts: u64, name: &str, kind: wire::SeriesKind) -> Frame {
    Frame::new(1, id).sample(
        ts,
        "a",
        name,
        &[],
        kind,
        None,
        wire::SampleValue::EndOfSeries,
    )
}

#[test]
fn recorded_placement_wins_over_empty_slots_and_growth() {
    for spare in [512, 100000] {
        for flush in [true, false] {
            let mut c = bounded(spare);
            c.max_series_per_scope = 1;
            compare(
                c,
                &[
                    step(NOW, Frame::new(1, 1).gauge(NOW, "a", "saved", 1), flush),
                    step(
                        NOW,
                        Frame::new(1, 2).gauge(NOW + 1, "a", "other", 2).gauge(
                            NOW + 2,
                            "a",
                            "saved",
                            3,
                        ),
                        false,
                    ),
                ],
            );
        }
    }
}

#[test]
fn recorded_ends_and_equal_time_totals() {
    for c in [small(LOGGED), bounded(512)] {
        for flush in [true, false] {
            for kind in [
                wire::SeriesKind::GaugeInt,
                wire::SeriesKind::UntypedEndOfSeries,
            ] {
                compare(
                    c,
                    &[
                        step(NOW, Frame::new(1, 1).gauge(NOW, "a", "g", 7), flush),
                        step(NOW + 1, end(2, NOW + 1, "g", kind), false),
                    ],
                );
            }
            compare(
                c,
                &[
                    step(NOW, Frame::new(1, 1).total(NOW, "a", "r", 100, None), false),
                    step(
                        NOW + 1,
                        end(2, NOW + 1, "r", wire::SeriesKind::CumulativeCounterInt),
                        flush,
                    ),
                    step(
                        NOW + 2,
                        Frame::new(1, 3).total(NOW + 2, "a", "r", 150, None),
                        false,
                    ),
                ],
            );
            compare(
                c,
                &[
                    step(
                        NOW,
                        Frame::new(1, 1).total(NOW, "a", "r", 10, Some(START)),
                        false,
                    ),
                    step(
                        NOW,
                        Frame::new(1, 2).total(NOW, "a", "r", 12, Some(START)),
                        flush,
                    ),
                    step(
                        NOW + 1,
                        Frame::new(1, 3).total(NOW + 1, "a", "r", 15, Some(START)),
                        false,
                    ),
                ],
            );
        }
    }
}

fn labeled(f: Frame, at: u64, value: &str, n: u64) -> Frame {
    f.sample(
        at,
        "a",
        "h",
        &[("v", value)],
        wire::SeriesKind::DeltaCounterInt { window_ms: 1000 },
        None,
        integer(n),
    )
}

#[test]
fn random_scripts_flush_identically_after_reopening() {
    fuzz::cases("resolved log", 32, |rng| {
        let mut config = small(LOGGED);
        config.max_series_per_scope = 1 + rng.below(6) as u32;
        config.max_events_per_scope = 1025;
        let mut script = Vec::new();
        for i in 1..=10 {
            let at = NOW + i;
            let emitter = 1 + rng.below(3);
            let mut frames = Vec::new();
            for j in 0..=rng.below(2) {
                let id = 2 * i + j;
                let mut f = Frame::new(1, id)
                    .total(at, "a", "r", rng.below(30), Some(START))
                    .delta(at, "a", "d", i)
                    .shape(at, "b", "histogram", id)
                    .event(id, at, "a", "open")
                    .event(id, LONG_AGO + i, "b", "past")
                    .delta(LONG_AGO + i, "b", "old", id);
                f = if rng.one_in(3) {
                    f.sample(
                        at,
                        "b",
                        "g",
                        &[],
                        *rng.pick(&[
                            wire::SeriesKind::GaugeInt,
                            wire::SeriesKind::UntypedEndOfSeries,
                        ]),
                        None,
                        wire::SampleValue::EndOfSeries,
                    )
                } else {
                    f.gauge(at, "b", "g", id as i64)
                };
                for k in 0..rng.below(6) {
                    f = labeled(f, at, &format!("v{k}"), k + 1);
                }
                frames.push(f.encode());
            }
            if rng.one_in(3) {
                frames.push(kinds(at, 100 + i, i));
            }
            let flush = i < 10 && rng.one_in(4);
            script.push((at, emitter, frames.clone(), flush));
            if rng.one_in(3) {
                script.push((at, emitter, frames, false));
            }
        }
        compare(config, &script);

        // Fill one event scope, then cross its bound with a duplicate
        // followed by fresh events. Only flushed occupants may be displaced.
        let old = (1..=1024).fold(Frame::new(1, 1), |f, i| f.event(i, NOW, "a", "open"));
        let more = (1025..=1026 + rng.below(6))
            .fold(Frame::new(1, 2).event(1024, NOW, "a", "open"), |f, i| {
                f.event(i, NOW, "a", "open")
            });
        compare(config, &[step(NOW, old, true), step(NOW + 1, more, false)]);

        // A tight byte budget and a full scope force a recorded refusal
        // without depending on how many unflushed points can be evicted.
        let mut tight = bounded(512 + rng.below(512));
        tight.max_series_per_scope = 1;
        let first = Frame::new(1, 1).gauge(NOW, "a", "saved", 1);
        let next = (0..1 + rng.below(5)).fold(Frame::new(1, 2), |f, i| {
            f.gauge(NOW, "a", &format!("other{i}"), i as i64)
        });
        compare(
            tight,
            &[
                step(NOW, first, rng.one_in(2)),
                step(NOW + 1, next.gauge(NOW + 1, "a", "saved", 3), false),
            ],
        );
    });
}

#[test]
fn reclaimed_series_and_fold_plans_survive_a_checkpoint() {
    let mut one = small(LOGGED);
    one.max_series = 1;
    one.max_series_per_scope = 1;
    compare(
        one,
        &[
            step(
                NOW,
                Frame::new(1, 1).total(NOW, "a", "r", 100, Some(START)),
                false,
            ),
            step(
                NOW + 1,
                end(2, NOW + 1, "r", wire::SeriesKind::CumulativeCounterInt),
                true,
            ),
            step(NOW + 2, Frame::new(1, 3).gauge(NOW + 2, "b", "g", 7), false),
        ],
    );
    let mut per = small(LOGGED);
    per.max_series_per_scope = 1;
    let mut first = labeled(Frame::new(1, 1), NOW, "x", 1);
    for i in 0..16 {
        first = labeled(first, NOW, &format!("v{i}"), 1);
    }
    let next = labeled(
        labeled(Frame::new(1, 2), NOW + 1, "x", 1),
        NOW + 1,
        "late",
        5,
    );
    compare(per, &[step(NOW, first, true), step(NOW + 1, next, false)]);
}

#[test]
fn fewer_emitters_cannot_silently_drop_duplicate_protection() {
    for flush in [true, false] {
        let world = World::default();
        let mut config = small(LOGGED);
        let mut d = world.open(config, NOW).unwrap();
        for emitter in 1..=2 {
            commit(
                &mut d,
                NOW,
                &system(emitter),
                &Frame::new(1, 1).delta(NOW, "a", "hits", 1).encode(),
            );
        }
        if flush {
            d.flush(NOW).unwrap();
        }
        drop(d);
        config.max_emitters = 1;
        let before = world.state().files.clone();
        assert!(matches!(
            world.open(config, NOW),
            Err(DriverError::Store(StoreError::Limit))
        ));
        assert_eq!(before, world.state().files);
    }
}

#[test]
fn growth_after_a_flush_cannot_displace_kept_events_on_reopen() {
    let mut c = small(LOGGED);
    c.max_series = 4;
    c.max_series_per_scope = 4;
    c.max_emitters = 1;
    let fixed = Engine::new(c, 1, 2, NOW).unwrap().ring_bytes();
    // A tight budget can require the sender to split an envelope. Send the
    // same values again with the still-free batch IDs, one item at a time.
    let mut split = 0;
    let mut whole = 0;
    for spare in [600, 760, 920, 1080, 1240, 1480, 1800, 2040, 2520, 2960] {
        c.max_ring_bytes = fixed + spare;
        for n in 1..=8 {
            for together in [true, false] {
                let run = |restart| {
                    let world = World::default();
                    let mut d = world.open(c, NOW).unwrap();
                    let mut id = 1;
                    let mut splits = 0;
                    let items = |mut f: Frame, from, to| {
                        for i in from..to {
                            f = if i < 5 {
                                f.delta(NOW + i + 1, "a", "h", i + 1)
                            } else if i < 5 + n {
                                f.event(i - 4, NOW, "b", "j")
                            } else {
                                let value = i + 6 - n;
                                f.delta(NOW + value, "a", "h", value)
                            };
                        }
                        f.encode()
                    };
                    let mut from = 0;
                    for to in [5, 5 + n, 10 + n] {
                        if together && to == 5 + n {
                            continue;
                        }
                        let mut frames = Vec::new();
                        if together && from == 5 {
                            frames.push(items(Frame::new(1, id), from, 5 + n));
                            frames.push(items(Frame::new(1, id + 1), 5 + n, to));
                        } else {
                            frames.push(items(Frame::new(1, id), from, to));
                        }
                        let refs: Vec<_> = frames.iter().map(Vec::as_slice).collect();
                        let before = d.engine().logged();
                        match d.append_all(NOW, &system(1), &refs, None) {
                            AppendOutcome::Committed => id += frames.len() as u64,
                            AppendOutcome::Refused(StoreError::Limit) => {
                                assert_eq!(d.engine().logged(), before);
                                splits += 1;
                                for i in from..to {
                                    commit(
                                        &mut d,
                                        NOW,
                                        &system(1),
                                        &items(Frame::new(1, id), i, i + 1),
                                    );
                                    id += 1;
                                }
                            }
                            outcome => panic!("{spare} {n} {together} {from} {outcome:?}"),
                        }
                        if to == 5 {
                            d.flush(NOW).unwrap();
                        }
                        from = to;
                    }
                    if restart {
                        drop(d);
                        d = world.open(c, NOW).unwrap();
                    }
                    d.flush(NOW).unwrap();
                    (world, splits)
                };
                let (live, splits) = run(false);
                let (recovered, replay_splits) = run(true);
                assert_eq!(splits, replay_splits);
                if splits == 0 {
                    whole += 1;
                } else {
                    split += 1;
                }
                let ls = live.stored();
                let rs = recovered.stored();
                for stored in [&ls, &rs] {
                    let mut values = stored
                        .of("h")
                        .flat_map(|c| c.counts.iter().copied())
                        .collect::<Vec<_>>();
                    values.sort_unstable();
                    assert_eq!(
                        values,
                        [1, 2, 3, 4, 5, 11, 12, 13, 14, 15],
                        "{spare} {n} {together}"
                    );
                    assert_eq!(
                        stored.events.keys().map(|k| k.5).collect::<Vec<_>>(),
                        (1..=n).collect::<Vec<_>>()
                    );
                    assert!(stored.events.values().all(|n| *n == 1));
                }
                assert_eq!(contents(&live), contents(&recovered));
            }
        }
    }
    assert!(whole > 0 && split > 0);
}

// d257c67b accepted [129, 1] in a fresh run. The first frame contains
// 10, 3, 12 without starts, the second a delta of 1 recorded as skipped.
// There is no reset flag in v3. A backfill must not assume continuity.
#[test]
fn a_resolved_stale_frame_remains_skipped() {
    let record = vec![
        94, 1, 0, 0, 161, 254, 255, 255, 1, 0, 0, 0, 0, 0, 0, 0, 0, 104, 229, 207, 139, 1, 0, 0, 0,
        0, 0, 0, 3, 1, 0, 0, 0, 0, 0, 0, 0, 0, 104, 229, 207, 139, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 129, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 1, 0, 0, 0, 0, 2, 0, 0, 0, 1, 3, 0, 0, 0, 1, 1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1,
        97, 148, 121, 174, 207, 139, 1, 0, 0, 168, 121, 174, 207, 139, 1, 0, 0, 1, 0, 0, 0, 156, 9,
        131, 60, 30, 8, 34, 5, 98, 161, 65, 178, 178, 254, 98, 53, 185, 25, 3, 181, 19, 140, 187,
        67, 189, 53, 94, 30, 190, 215, 106, 162, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 150, 85, 101,
        255, 105, 241, 34, 68, 152, 187, 205, 75, 143, 31, 165, 5, 147, 211, 33, 86, 223, 26, 122,
        119, 197, 10, 179, 239, 174, 138, 5, 121, 2, 0, 1, 97, 8, 114, 101, 113, 117, 101, 115,
        116, 115, 0, 1, 0, 12, 0, 168, 243, 185, 253, 188, 49, 3, 0, 0, 0, 1, 236, 220, 219, 1, 2,
        0, 1, 226, 220, 219, 1, 6, 3, 1, 216, 220, 219, 1, 2, 9, 95, 0, 0, 0, 150, 85, 101, 255,
        105, 241, 34, 68, 152, 187, 205, 75, 143, 31, 165, 5, 147, 211, 33, 86, 223, 26, 122, 119,
        197, 10, 179, 239, 174, 138, 5, 121, 1, 0, 10, 0, 148, 243, 185, 253, 188, 49, 0, 12, 0,
        168, 243, 185, 253, 188, 49, 0, 150, 85, 101, 255, 105, 241, 34, 68, 152, 187, 205, 75,
        143, 31, 165, 5, 147, 211, 33, 86, 223, 26, 122, 119, 197, 10, 179, 239, 174, 138, 5, 121,
        0, 0, 12, 0, 168, 243, 185, 253, 188, 49, 0, 60, 57, 58, 63,
    ];
    let world = World::default();
    world.state().files.insert(FIRST.into(), record);
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    assert_eq!(world.stored().total("hits"), 0);
    assert_eq!(driver.engine().knows_batch(1, 1, 129), Known::Duplicate);
    assert_eq!(driver.engine().knows_batch(1, 1, 1), Known::Stale);
    let at = LONG_AGO;
    let both = Frame::new(1, 130)
        .total(at + 10, "a", "requests", 7, Some(at))
        .total(at + 50, "a", "requests", 15, Some(at + 25));
    commit(&mut driver, NOW, &system(1), &both.encode());
    driver.flush(NOW).unwrap();
    assert_eq!(world.stored().total("requests"), 10 + 15);
}

const FIRST: &str = "00000000000000000001.log";

fn v1() -> Vec<u8> {
    let mut payload = 1u64.to_le_bytes().to_vec();
    payload.extend(NOW.to_le_bytes());
    let source = system(1);
    payload.extend((source.len() as u32).to_le_bytes());
    payload.extend(source);
    payload.push(0);
    payload.extend(1u32.to_le_bytes());
    let batch = Frame::new(1, 1).delta(NOW, "a", "hits", 1).encode();
    payload.extend((batch.len() as u32).to_le_bytes());
    payload.extend(batch);
    reframe(&payload)
}

#[test]
fn older_records_need_the_old_writer_only_when_uncovered() {
    // The v2 writer on cff53048 also skipped batch 1 after 129.
    let v2 = vec![
        122, 0, 0, 0, 133, 255, 255, 255, 1, 0, 0, 0, 0, 0, 0, 0, 0, 104, 229, 207, 139, 1, 0, 0,
        0, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 104, 229, 207, 139, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 129, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 1, 0, 0, 0, 0, 2, 0, 0, 0, 1, 1, 0, 0, 0, 8, 0, 0, 0, 1, 97, 4, 104, 105, 116,
        115, 0, 0, 1, 232, 7, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 143, 112, 15,
    ];
    for bytes in [v1(), v2] {
        check_upgrade(bytes);
    }
}

fn check_upgrade(mut bytes: Vec<u8>) {
    let world = World::default();
    let config = small(LOGGED);
    bytes.extend([1, 2, 3]);
    world.state().files.insert(FIRST.into(), bytes.clone());
    world.state().files.insert("checkpoint.tmp".into(), vec![0]);
    let files = world.state().files.clone();
    let err = world.open(config, NOW).err().unwrap();
    assert!(
        err.to_string()
            .contains("Open and flush with the old version")
    );
    assert_eq!(files, world.state().files);
    assert!(world.state().writes.is_empty());
    let world = World::default();
    let mut driver = world.open(config, NOW).unwrap();
    commit(
        &mut driver,
        NOW,
        &system(1),
        &Frame::new(1, 1).delta(NOW, "a", "hits", 1).encode(),
    );
    driver.flush(NOW).unwrap();
    drop(driver);
    world.state().files.insert(FIRST.into(), bytes);
    world.open(config, NOW).unwrap();
    assert_eq!(world.stored().total("hits"), 1);
    assert!(!world.state().files.contains_key(FIRST));
}

#[test]
fn checkpoint_versions_read_the_same_runs_and_restore_written() {
    let world = World::default();
    let config = small(LOGGED);
    let mut d = world.open(config, NOW).unwrap();
    commit(
        &mut d,
        NOW,
        &system(1),
        &Frame::new(1, 1)
            .total(NOW, "a", "r", 10, Some(START))
            .encode(),
    );
    d.flush(NOW).unwrap();
    let bytes = world.state().files["checkpoint"].clone();
    let mut payload = bytes[8..bytes.len() - 4].to_vec();
    assert_eq!(payload[0], 4);
    assert_eq!(&payload[25..33], &(NOW + 1).to_le_bytes());
    payload[25..33].fill(0xff);
    for version in [4, 3, 2, 1] {
        payload[0] = version;
        if version == 3 {
            assert_eq!(payload.pop(), Some(0)); // v3 lacks reset history
        }
        if version == 2 {
            // Header, native table with one single-run sender, then no HTTP owners.
            let owners = 33 + 20 + 57;
            assert_eq!(&payload[owners..owners + 4], &[0; 4]);
            payload.drain(owners..owners + 4);
        }
        if version == 1 {
            payload.drain(25..33);
            assert_eq!(payload.pop(), Some(0)); // v1 has no ended flag
        }
        let checkpoint = reframe(&payload);
        assert_eq!(checkpoint_sequence(&checkpoint), Ok(1));
        let mut engine = Engine::new(config, 3, 4, NOW).unwrap();
        engine.restore(&checkpoint).unwrap();
        assert_eq!(engine.knows_batch(1, 1, 1), Known::Duplicate);
        assert_eq!(engine.stream_count(), 1);
        if version >= 2 {
            assert_eq!(engine.compact_before(), Err(StoreError::Limit));
            // Before numbered blocks, v2 and v3 reserved a zero word.
            // A restart with an earlier clock still advances past the seal.
            let mut legacy = payload.clone();
            legacy[25..33].fill(0);
            let mut upgraded = Engine::new(config, 3, 4, NOW - 1).unwrap();
            upgraded.restore(&reframe(&legacy)).unwrap();
            assert_eq!(upgraded.knows_batch(1, 1, 1), Known::Duplicate);
            assert_eq!(upgraded.stream_count(), 1);
            assert_eq!(upgraded.compact_before(), Ok(NOW + 1));
        } else {
            assert_eq!(engine.compact_before(), Ok(NOW + 1));
        }
    }
}

fn mixed_log() -> Vec<u8> {
    let mut env = Envelope::new(&system(1)).unwrap();
    env.push_frame(
        &Frame::new(1, 1)
            .total(NOW, "a", "r", 10, Some(START))
            .shape(NOW, "a", "h", 3)
            .event(1, NOW, "a", "j")
            .gauge(NOW, "lost", "refused", 1)
            .event(3, NOW, "other", "refused")
            .event(2, LONG_AGO, "b", "j")
            .delta(LONG_AGO, "a", "old", 5)
            .encode(),
    )
    .unwrap();
    env.set_request(77, NOW + HOUR);
    let mut config = small(LOGGED);
    config.max_children_per_prefix = 1;
    Engine::new(config, 1, 2, NOW)
        .unwrap()
        .prepare(NOW, &env)
        .unwrap()
}

fn opening(config: StoreConfig, now: u64) -> (Recovery, Journal, Engine) {
    let mut engine = Engine::new(config, 3, 4, now).unwrap();
    let mut journal = Journal::new();
    let mut recovery = Recovery::new();
    recovery.discover(FIRST).unwrap();
    assert_eq!(
        recovery.advance(&mut journal, &mut engine, now, None),
        Ok(Reload::Checkpoint)
    );
    assert_eq!(
        recovery.advance(&mut journal, &mut engine, now, None),
        Ok(Reload::Segment)
    );
    (recovery, journal, engine)
}

#[test]
fn every_recovery_allocation_can_be_refused_before_publication() {
    let bytes = mixed_log();
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        let (mut r, mut j, mut e) = opening(small(LOGGED), NOW);
        let log = bytes.clone();
        let before = alloc::allocations();
        assert_eq!(r.advance(&mut j, &mut e, NOW, Some(log)), Ok(Reload::Flush));
        let count = alloc::allocations() - before;
        for after in 0..count {
            let (mut r, mut j, mut e) = opening(small(LOGGED), NOW);
            let log = bytes.clone();
            let (result, _) =
                alloc::refuse(after, refusal, || r.advance(&mut j, &mut e, NOW, Some(log)));
            assert_eq!(
                result,
                Err(StoreError::Allocation),
                "allocation {after} of {count}"
            );
            assert_eq!(e.covered(), 0);
        }
    }
}

pub(super) fn read_checked(
    config: StoreConfig,
    now: u64,
    data: &[u8],
) -> Result<Reload, StoreError> {
    // A four-byte history sample can grow a 144-byte Row vector with
    // 1.5x capacity live during reallocation. Allow another copy for the
    // block builder and fixed space for the flush and dictionary.
    const HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
        per_byte: 128,
        fixed: 16 * 1024,
    };
    let (mut r, mut j, mut e) = opening(config, now);
    let bytes = reframe(data);
    let result = HEAP.check(bytes.len(), || r.advance(&mut j, &mut e, now, Some(bytes)));
    assert_eq!(e.covered(), 0);
    assert_ne!(result, Err(StoreError::Allocation));
    result
}

#[test]
fn resolved_log_interior_truncation_and_mutation_after_repairing_the_crc() {
    let bytes = mixed_log();
    let payload = &bytes[8..bytes.len() - 4];
    assert_eq!(payload[20], 5);
    let read = |data: &[u8]| read_checked(small(LOGGED), NOW, data);
    for at in 0..payload.len() {
        assert!(read(&payload[..at]).is_err(), "{at}");
    }
    fuzz::cases("resolved record corruption", 512, |rng| {
        let _ = read(&fuzz::mutate(rng, payload));
    });
}
#[test]
fn a_seal_time_mark_only_repeats_when_the_scope_loses_again() {
    let world = World::default();
    let mut c = small(LOGGED);
    c.max_series_per_scope = 1;
    let mut d = world.open(c, NOW).unwrap();
    for id in 1..=3 {
        let mut f = Frame::new(1, id).gauge(NOW, "a", "in", 1);
        if id != 2 {
            f = f.gauge(NOW, "a", "out", 2);
        }
        commit(&mut d, NOW, &system(1), &f.encode());
        d.flush(NOW).unwrap();
        assert_eq!(
            world.stored().quality.len(),
            if id == 3 { 2 } else { 1 },
            "flush {id}"
        );
    }
}

#[test]
fn loss_times_and_last_collector_mark_agree_on_restart() {
    let mut c = small(LOGGED);
    c.max_series_per_scope = 1;
    compare(
        c,
        &[
            step(NOW, Frame::new(1, 1).gauge(NOW, "a", "full", 1), true),
            step(NOW + 1, Frame::new(1, 2).gauge(NOW, "a", "lost", 2), false),
            step(NOW + 2, Frame::new(1, 3).gauge(NOW, "a", "lost", 3), false),
        ],
    );
}

#[test]
fn restart_keeps_both_runs_request_ids_and_sparse_batch_windows() {
    let run = |restart: bool| {
        let world = World::default();
        let mut d = world.open(small(LOGGED), NOW).unwrap();
        let submit = |d: &mut StoreDriver, run, batch, request| {
            d.append_all(
                NOW,
                &system(1),
                &[&Frame::new(run, batch).delta(NOW, "a", "h", 1).encode()],
                request,
            )
        };
        for (run, batch) in [(1, 1), (1, 201), (2, 5), (1, 199)] {
            assert_eq!(submit(&mut d, run, batch, None), AppendOutcome::Committed);
        }
        let req = Some((99, NOW + HOUR));
        assert_eq!(submit(&mut d, 2, 6, req), AppendOutcome::Committed);
        if restart {
            drop(d);
            d = world.open(small(LOGGED), NOW).unwrap();
        }
        let answers = [
            submit(&mut d, 2, 7, req),
            submit(&mut d, 2, 5, None),
            submit(&mut d, 1, 199, None),
            submit(&mut d, 1, 1, None),
            submit(&mut d, 1, 200, None),
        ];
        d.flush(NOW).unwrap();
        assert_eq!(world.stored().total("h"), 6);
        answers
    };
    assert_eq!(run(true), run(false));
}

// The smaller ring used to accept this envelope and evict part of it.
// It must now refuse it whole, but it must still reopen the larger log.
fn at_capacity(small: StoreConfig, fits: StoreConfig, frames: Vec<Vec<u8>>) -> [Stored; 2] {
    let world = World::default();
    let refs: Vec<_> = frames.iter().map(Vec::as_slice).collect();
    let mut driver = world.open(small, NOW).unwrap();
    assert_eq!(
        driver.append_all(NOW, &system(1), &refs, None),
        AppendOutcome::Refused(StoreError::Limit)
    );
    assert_eq!(driver.engine().logged(), 0);
    drop(driver);
    let mut driver = world.open(fits, NOW).unwrap();
    assert_eq!(
        driver.append_all(NOW, &system(1), &refs, None),
        AppendOutcome::Committed
    );
    drop(driver);
    world.open(small, NOW).unwrap().flush(NOW).unwrap();
    let live = run(fits, &[(NOW, 1, frames, false)], false);
    assert_eq!(contents(&live), contents(&world));
    [live.stored(), world.stored()]
}

#[test]
fn repeated_event_in_a_full_envelope_counts_once_live_and_on_reopen() {
    let mut c = small(LOGGED);
    c.max_events_per_scope = 1025;
    let mut first = Frame::new(1, 1);
    for seq in 1..=1024 {
        first = first.event(seq, NOW, "a", "open");
    }
    let more = Frame::new(1, 2)
        .event(1025, NOW, "a", "open")
        .event(1026, NOW, "a", "open");
    let again = Frame::new(1, 3).event(1, NOW, "a", "open");
    let fits = StoreConfig {
        max_events_per_scope: 1026,
        ..c
    };
    for stored in at_capacity(c, fits, vec![first.encode(), more.encode(), again.encode()]) {
        assert_eq!(stored.events.len(), 1026);
        assert!(stored.events.values().all(|n| *n == 1));
    }
}

#[test]
fn untyped_end_after_recovery_closes_the_previous_lifetime() {
    for checkpoint in [true, false] {
        let world = World::default();
        let c = small(LOGGED);
        let mut d = world.open(c, NOW).unwrap();
        commit(
            &mut d,
            NOW,
            &system(1),
            &Frame::new(1, 1).total(NOW, "a", "r", 100, None).encode(),
        );
        if checkpoint {
            d.flush(NOW).unwrap();
        }
        drop(d);
        let mut d = world.open(c, NOW + 1).unwrap();
        commit(
            &mut d,
            NOW + 1,
            &system(1),
            &end(2, NOW + 1, "r", wire::SeriesKind::UntypedEndOfSeries).encode(),
        );
        commit(
            &mut d,
            NOW + 2,
            &system(1),
            &Frame::new(1, 3)
                .total(NOW + 2, "a", "r", 150, None)
                .encode(),
        );
        d.flush(NOW + 2).unwrap();
        let stored = world.stored();
        assert_eq!(stored.total("r"), 0);
        assert_eq!(
            stored
                .of("r")
                .flat_map(|chunk| chunk.ends.clone())
                .collect::<Vec<_>>(),
            [NOW + 1]
        );
    }
}

#[test]
fn a_join_keeps_its_original_time_when_the_envelope_fills_the_ring() {
    let mut c = small(LOGGED);
    c.max_series_per_scope = 1;
    c.window_ms = 2 * HOUR;
    c.max_points_per_series = 1025;
    // Put an exact occupant and one folded target in the same scope.
    let first = labeled(labeled(Frame::new(1, 1), NOW, "exact", 1), NOW, "extra", 2);
    let join = labeled(Frame::new(1, 2), NOW + 1, "extra", 3);
    let mut tail = Frame::new(1, 3);
    for i in 1..=1024 {
        tail = labeled(tail, NOW - i * 1000, "extra", 1);
    }
    let last = labeled(Frame::new(1, 4), NOW - 1025 * 1000, "extra", 1);
    let frames = vec![first.encode(), join.encode(), tail.encode(), last.encode()];
    let fits = StoreConfig {
        max_points_per_series: 1026,
        ..c
    };
    for stored in at_capacity(c, fits, frames) {
        assert_eq!(stored.total("h"), 1031);
        let counts: Vec<_> = stored
            .of("h")
            .flat_map(|chunk| chunk.times.iter().zip(&chunk.counts))
            .filter(|(ts, _)| **ts >= NOW)
            .map(|(ts, n)| (*ts, *n))
            .collect();
        assert!(counts.contains(&(NOW, 5)), "{counts:?}");
    }
}

#[test]
fn same_time_shed_mark_follows_a_reclaimed_prefix() {
    let world = World::default();
    let mut c = small(LOGGED);
    c.max_series = 1;
    c.max_series_per_scope = 1;
    let mut d = world.open(c, NOW).unwrap();
    let old = Frame::new(1, 1).gauge(NOW, "a/child", "g", 1).sample(
        NOW,
        "a/child",
        "g",
        &[],
        wire::SeriesKind::GaugeInt,
        None,
        wire::SampleValue::EndOfSeries,
    );
    commit(&mut d, NOW, &system(1), &old.encode());
    d.flush(NOW).unwrap();
    // The full child sheds a sample. Its flushed, ended occupant can
    // subsequently give its slot to a series in the parent scope.
    commit(
        &mut d,
        NOW,
        &system(1),
        &Frame::new(1, 2).gauge(NOW, "a/child", "other", 2).encode(),
    );
    commit(
        &mut d,
        NOW,
        &system(1),
        &Frame::new(1, 3).gauge(NOW, "a", "parent", 3).encode(),
    );
    d.flush(NOW).unwrap();
    let stored = world.stored();
    assert_eq!(stored.of("parent").count(), 1);
    assert_eq!(
        stored
            .quality
            .iter()
            .map(|(_, scope, q)| (scope.as_str(), *q))
            .collect::<Vec<_>>(),
        [("a", 4)]
    );
}

#[test]
fn delta_histograms_merge_with_the_ring_capacity_after_recovery() {
    let point = |batch, value| {
        step(
            NOW,
            Frame::new(1, batch).observations(NOW, "a", "latency", 1, value, 1),
            false,
        )
    };
    let script = [point(1, 0.5), point(2, 2.0)];
    let live = run(small(LOGGED), &script, false);
    let reopened = run(small(LOGGED), &script, true);
    assert_eq!(live.stored().total("latency"), 2);
    assert_eq!(reopened.stored().total("latency"), 2);
    assert_eq!(contents(&live), contents(&reopened));
}

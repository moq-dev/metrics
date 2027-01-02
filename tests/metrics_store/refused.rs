//! Independent reads of the same cut using a plan and a tenant credential.
use super::*;
use crate::host::AppendOutcome;

pub(super) fn check(
    d: &mut StoreDriver,
    tenant: &str,
    range: TimeRange,
    tiers: CompactConfig,
    now: u64,
    step: u64,
    bits: u8,
) -> u64 {
    let select = || selector(ScopeKind::Recursive, tenant);
    let scan = RawScan::new(
        ReadGrant::new(Grant::parse(tenant).unwrap(), PrincipalRole::Tenant).unwrap(),
        Some(select()),
        Some("load".into()),
        vec![],
        step,
        step,
        if step == SECOND {
            RawOperator::Raw
        } else {
            RawOperator::Increase
        },
    )
    .unwrap();
    let plan = plan_of(
        select(),
        metric("load", RateOp::Raw, AggregateOp::Sum),
        vec![],
        step,
    );
    let frame = d.query(plan, range, tiers, now).unwrap();
    let raw = d.scan_raw_series(scan, range, tiers, now).unwrap();
    let expected = if bits == 0 {
        BTreeMap::new()
    } else {
        BTreeMap::from([(tenant.to_owned(), bits)])
    };
    assert_eq!(
        Answer::of(&frame).quality,
        expected,
        "plan {tenant} at {now}"
    );
    assert_eq!(Answer::of(&raw).quality, expected, "scan {tenant} at {now}");
    assert_eq!(frame.meta().until, raw.meta().until);
    frame.meta().until
}

fn single() -> StoreConfig {
    let mut c = small(LOGGED);
    c.max_children_per_prefix = 1;
    c
}

#[test]
fn refused_only_cuts_across_tiers_and_recovery() {
    let tiers = CompactConfig {
        fanout: 2,
        ..tiers()
    };
    let span = TimeRange::closed(NOON, NOON + HOUR).unwrap();
    for pressure in [
        "tenant", "series", "symbols", "overflow", "event", "resident",
    ] {
        for replay in [false, true] {
            let world = World::default();
            let mut c = single();
            c.max_points_per_series = 4096;
            c.max_series_per_scope = 1;
            if pressure == "series" {
                c.max_series = 1;
                c.max_children_per_prefix = 2;
            }
            if pressure == "symbols" {
                c.max_series = 512;
                c.max_series_per_scope = 512;
                c.max_children_per_prefix = 2;
                c.max_ring_bytes = 32 << 20;
            }
            let mut d = world.open(c, NOON).unwrap();
            let long = |i| format!("m{i:0130}");
            let mut full = Frame::new(1, 1).gauge(NOON, "b", "live", 1);
            if pressure == "symbols" {
                // The 256-byte symbol class has 4096 / 16 slots.
                for i in 0..256 {
                    full = full.gauge(NOON, "b", &long(i), 1);
                }
            }
            if pressure == "overflow" {
                for i in 0..16 {
                    full = full.delta(NOON, "other", &format!("d{i}"), 1);
                }
            }
            commit(&mut d, NOON, &system(1), &full.encode());
            d.flush(NOON).unwrap();
            let who = if pressure == "resident" { "b" } else { "a" };
            let bits = if pressure == "event" { LAGGED } else { SHED };
            let now = NOON + 10 * MINUTE;
            let early = TimeRange::closed(NOON, NOON + SECOND).unwrap();
            let mut last = check(&mut d, who, early, tiers, now, SECOND, 0);
            for batch in 2..=3 {
                let mut f = Frame::new(1, batch);
                let scope = if pressure == "resident" { "b" } else { "a/new" };
                f = match pressure {
                    "event" => f.event(batch, NOON, scope, "lost"),
                    "overflow" => f.delta(NOON, scope, "seventeenth", 1),
                    _ if batch == 2 => f.gauge(NOON, scope, &long(256), 2),
                    _ => f.total(NOON, scope, &long(257), 3, Some(NOON - 1)),
                };
                commit(&mut d, now, &system(1), &f.encode());
                let cursor = check(&mut d, who, early, tiers, now, SECOND, bits);
                assert_eq!(cursor, last + 1, "{pressure}");
                last = cursor;
                assert_eq!(check(&mut d, who, early, tiers, now, SECOND, bits), cursor);
                if batch == 2 || !replay {
                    assert!(d.flush(now).unwrap());
                }
                check(&mut d, who, early, tiers, now, SECOND, bits);
            }
            drop(d);
            let mut d = world.open(c, now).unwrap();
            check(&mut d, who, early, tiers, now, SECOND, bits);
            check(&mut d, "c", early, tiers, now, SECOND, 0);
            if who != "b" {
                check(&mut d, "b", early, tiers, now, SECOND, 0);
            }
            for (hours, step) in [(2, SECOND), (5, MINUTE), (15, HOUR)] {
                let at = NOON + hours * HOUR;
                d.compact(Some(who), tiers, at).unwrap();
                check(&mut d, who, span, tiers, at, step, bits);
            }
        }
    }
}

#[test]
fn later_admission_and_expiry_leave_one_draft() {
    for admitted in [false, true] {
        for restored in [false, true] {
            let mut c = single();
            c.max_series_per_scope = 1;
            let world = World::default();
            let mut d = world.open(c, NOON).unwrap();
            let old = if admitted { "a" } else { "b" };
            commit(
                &mut d,
                NOON,
                &system(1),
                &Frame::new(1, 1).gauge(NOON, old, "old", 1).encode(),
            );
            d.flush(NOON).unwrap();
            let at = NOON + c.window_ms - 1;
            commit(
                &mut d,
                at,
                &system(1),
                &Frame::new(1, 2).gauge(at, "a", "lost", 2).encode(),
            );
            let next = if restored { "a" } else { "c" };
            commit(
                &mut d,
                at + 2,
                &system(1),
                &Frame::new(1, 3).gauge(at + 2, next, "load", 3).encode(),
            );
            let span = TimeRange::closed(at, at + SECOND).unwrap();
            check(&mut d, "a", span, tiers(), at + 2, SECOND, SHED);
            d.flush(at + 2).unwrap();
            check(&mut d, "a", span, tiers(), at + 2, SECOND, SHED);
            assert_eq!(
                world.list("a/", None).unwrap().len(),
                1 + usize::from(admitted)
            );
            assert_eq!(world.stored().of("load").count(), 1);
        }
    }
}

#[test]
fn every_publication_crash_keeps_both_frames_at_their_own_tenant() {
    let run = |fault| {
        let world = World::default();
        let mut d = world.open(single(), NOON).unwrap();
        commit(
            &mut d,
            NOON,
            &system(1),
            &Frame::new(1, 1).gauge(NOON, "b", "load", 1).encode(),
        );
        d.flush(NOON).unwrap();
        let gauge = Frame::new(1, 2).gauge(NOON, "a/x", "load", 2).encode();
        let event = Frame::new(1, 3).event(1, NOON, "c/x", "start").encode();
        assert_eq!(
            d.append_all(NOON, &system(1), &[&gauge, &event], None),
            AppendOutcome::Committed
        );
        let before = world.state().writes.len();
        world.arm(fault);
        let _ = d.flush(NOON);
        let count = world.state().writes.len() - before;
        assert_eq!(world.is_down(), fault.is_some());
        drop(d);
        world.arm(None);
        let mut d = world.open(single(), NOON).unwrap();
        for (name, bits) in [("a", SHED), ("c", LAGGED), ("b", 0), ("d", 0)] {
            check(
                &mut d,
                name,
                TimeRange::closed(NOON, NOON + 1).unwrap(),
                tiers(),
                NOON,
                SECOND,
                bits,
            );
        }
        count
    };
    for at in 1..=run(None) {
        for loss in LOSSES {
            run(Some(Fault {
                at: at as u64,
                loss,
                is_crash: true,
            }));
        }
    }
}

#[test]
fn one_slot_model_tracks_refusals_through_pruning_and_restart() {
    fuzz::cases("tenant refusal", 8, |rng| {
        let world = World::seeded(rng);
        let mut config = single();
        config.window_ms = 5000;
        config.flush_ms = 4000;
        let mut d = world.open(config, NOON).unwrap();
        let names = ["a", "b", "c", "d", "e", "silent"];
        let mut expected = BTreeMap::<&str, u8>::new();
        let mut at = NOON;
        let mut batch = 0;
        for _ in 0..8 {
            // Start with an empty ring, by restart or expiry of the flushed occupant.
            d.advance_clock(at);
            let owner = *rng.pick(&names[..5]);
            batch += 1;
            commit(
                &mut d,
                at,
                &system(1),
                &Frame::new(1, batch)
                    .gauge(at, owner, "load", batch as i64)
                    .encode(),
            );
            d.flush(at).unwrap();
            at += config.window_ms - 1;
            let mut last = owner;
            for _ in 0..4 {
                let target = *rng.pick(&names[..5]);
                if target == owner {
                    continue;
                }
                batch += 1;
                let (frame, bit) = if rng.one_in(2) {
                    (Frame::new(1, batch).gauge(at, target, "load", 1), SHED)
                } else {
                    (
                        Frame::new(1, batch).event(batch, at, target, "start"),
                        LAGGED,
                    )
                };
                let abort = rng.one_in(4);
                if abort {
                    world.arm(Some(Fault {
                        at: 1,
                        loss: Loss::Nothing,
                        is_crash: false,
                    }));
                }
                let result = d.append(at, &system(1), &frame.encode());
                if abort {
                    assert_eq!(result, AppendOutcome::Ambiguous);
                } else {
                    assert_eq!(result, AppendOutcome::Committed);
                    *expected.entry(target).or_default() |= bit;
                    last = target;
                }
            }
            let inspect = |d: &mut StoreDriver, now| {
                for name in names {
                    check(
                        d,
                        name,
                        TimeRange::closed(NOON, now + 1).unwrap(),
                        tiers(),
                        now,
                        SECOND,
                        *expected.get(name).unwrap_or(&0),
                    );
                }
            };
            inspect(&mut d, at);
            if rng.one_in(2) {
                // Expire the original tenant, then admit one with a pending mark.
                // A stretch of aborted writes did not advance the ring clock.
                at += 2;
                d.advance_clock(at);
                batch += 1;
                commit(
                    &mut d,
                    at,
                    &system(1),
                    &Frame::new(1, batch)
                        .gauge(at, last, "load", batch as i64)
                        .encode(),
                );
                inspect(&mut d, at);
            }
            if rng.one_in(2) {
                drop(d);
                d = world.open(config, at).unwrap();
            } else {
                d.flush(at).unwrap();
            }
            if rng.one_in(2) {
                for name in names {
                    d.compact(
                        Some(name),
                        CompactConfig {
                            fanout: 2,
                            ..tiers()
                        },
                        at,
                    )
                    .unwrap();
                }
            }
            inspect(&mut d, at);
            at += config.window_ms + 1;
        }
    });
}

#[test]
fn footer_pressure_flushes_all_names_even_after_a_failed_publication() {
    let world = World::default();
    let mut c = single();
    c.max_points_per_series = 4096;
    let mut d = world.open(c, NOON).unwrap();
    commit(
        &mut d,
        NOON,
        &system(1),
        &Frame::new(1, 1).gauge(NOON, "resident", "load", 1).encode(),
    );
    let source = system(1);
    // Names share the child text, but each group is charged its full path.
    // Each envelope fits the half-footer allowance on its own.
    let child = "x".repeat(4000);
    let mut id = 1;
    let mut count = 0;
    while !d.engine().needs_flush(NOON) {
        let frames: Vec<_> = (0..16)
            .map(|_| {
                id += 1;
                let mut f = Frame::new(1, id);
                for _ in 0..192 {
                    f = f.gauge(NOON, &format!("t{count}/{child}"), "load", 1);
                    count += 1;
                }
                f.encode()
            })
            .collect();
        let frames: Vec<_> = frames.iter().map(Vec::as_slice).collect();
        assert_eq!(
            d.append_all(NOON, &source, &frames, None),
            AppendOutcome::Committed
        );
        assert_eq!(d.engine().flushed(), 0);
        assert!(count <= 3 * 16 * 192);
    }
    assert_eq!(count, 3 * 16 * 192);
    let next = Frame::new(1, id + 1)
        .gauge(NOON, "resident", "load", 2)
        .encode();
    world.arm(Some(Fault {
        at: 2,
        loss: Loss::Nothing,
        is_crash: false,
    }));
    assert_eq!(
        d.append(NOON, &source, &next),
        AppendOutcome::Refused(StoreError::Backpressure)
    );
    assert!(d.engine().needs_flush(NOON));
    commit(&mut d, NOON, &source, &next);
    assert_eq!(d.engine().flushed(), 1);
    let state = world.state();
    assert_eq!(state.objects.len(), count + 2);
    for (key, bytes) in &state.objects {
        if !key.starts_with('t') {
            continue;
        }
        let index = metrics_block::Index::open(bytes, bytes.len() as u64).unwrap();
        let (scope, quality) = index.quality(0).unwrap();
        assert_eq!(index.text(scope), key.split('/').next());
        assert_eq!(quality.bits(), SHED);
    }
}

#[test]
fn a_mark_advances_a_sealed_unflushed_cut_without_a_phantom_point() {
    let world = World::default();
    let mut d = world.open(single(), NOON).unwrap();
    let span = TimeRange::closed(NOON, NOON + SECOND).unwrap();
    commit(
        &mut d,
        NOON,
        &system(1),
        &Frame::new(1, 1).gauge(NOON, "b", "load", 1).encode(),
    );
    let before = check(&mut d, "a", span, tiers(), NOON, SECOND, 0);
    commit(
        &mut d,
        NOON,
        &system(1),
        &Frame::new(1, 2).gauge(NOON, "a", "load", 2).encode(),
    );
    let cut = check(&mut d, "a", span, tiers(), NOON, SECOND, SHED);
    assert_eq!(cut, before + 1);
    let plan = plan_of(
        selector(ScopeKind::Recursive, "b"),
        metric("load", RateOp::Raw, AggregateOp::Sum),
        vec![],
        SECOND,
    );
    let id = d
        .subscribe(plan, TimeRange::live(NOON), tiers(), NOON)
        .unwrap();
    let history = d.next_frame(id, NOON).unwrap().unwrap();
    assert_eq!(history.meta().until, cut);
    assert_eq!(history.point_count(0), Some(1));
    commit(
        &mut d,
        NOON + 1,
        &system(1),
        &Frame::new(1, 3).gauge(NOON + 1, "b", "load", 3).encode(),
    );
    let tail = d.next_frame(id, NOON + SECOND).unwrap().unwrap();
    assert_eq!((tail.meta().after, tail.meta().until), (cut, cut + 1));
    assert_eq!(tail.point_count(0), Some(1));
    assert_eq!(tail.point_signed(0, 0), Some(3));
}

#[test]
fn a_repeated_refused_group_stores_one_name_and_all_its_times() {
    let world = World::default();
    let mut d = world.open(single(), NOON).unwrap();
    commit(
        &mut d,
        NOON,
        &system(1),
        &Frame::new(1, 1).gauge(NOON, "b", "load", 1).encode(),
    );
    d.flush(NOON).unwrap();
    let tenant = "t".repeat(4000);
    let mut frame = Frame::new(1, 2);
    for i in 0..1024 {
        frame = frame.gauge(NOON + i, &tenant, "load", 2);
    }
    commit(&mut d, NOON + 1024, &system(1), &frame.encode());
    let log = world.files_ending(".log").pop().unwrap();
    assert_eq!(
        world
            .read(&log)
            .unwrap()
            .windows(tenant.len())
            .filter(|w| *w == tenant.as_bytes())
            .count(),
        1
    );
    drop(d);
    let mut d = world.open(single(), NOON + 1024).unwrap();
    for i in [0, 1023] {
        check(
            &mut d,
            &tenant,
            TimeRange::closed(NOON + i, NOON + i + 1).unwrap(),
            tiers(),
            NOON + 1024,
            SECOND,
            SHED,
        );
    }
}

#[test]
fn allocation_failure_after_sync_keeps_both_refusals_on_replay() {
    let frames = [
        Frame::new(1, 1).gauge(NOON, "b", "load", 1).encode(),
        Frame::new(1, 2).gauge(NOON, "a", "load", 2).encode(),
        Frame::new(1, 3).event(1, NOON, "c", "lost").encode(),
    ];
    let envelopes = frames.map(|frame| {
        let mut env = Envelope::new(&system(1)).unwrap();
        env.push_frame(&frame).unwrap();
        env
    });
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        for after in 0.. {
            let mut engine = Engine::new(single(), 1, 2, NOON).unwrap();
            let mut log = Vec::new();
            for (i, env) in envelopes.iter().enumerate() {
                log.extend(engine.prepare(NOON, env).unwrap());
                if i < 2 {
                    engine.commit_append().unwrap();
                }
            }
            // The third record is durable. Publication merges into an
            // existing map and sealing must include both named marks.
            let (result, failures) = alloc::refuse(after, refusal, || {
                engine.commit_append()?;
                engine.seal(NOON)
            });
            if failures == 0 {
                assert!(result.unwrap());
                assert!(after > 0);
                break;
            }
            assert!(result.is_err() && engine.is_halted(), "{after}");
            drop(engine);
            let world = World::default();
            world
                .state()
                .files
                .insert("00000000000000000001.log".into(), log);
            let mut d = world.open(single(), NOON).unwrap();
            let span = TimeRange::closed(NOON, NOON + 1).unwrap();
            for (name, bits) in [("a", SHED), ("b", 0), ("c", LAGGED)] {
                check(&mut d, name, span, tiers(), NOON, SECOND, bits);
            }
        }
    }
}

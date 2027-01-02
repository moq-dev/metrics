#[path = "common/alloc.rs"]
mod alloc;
#[path = "metrics_store/append.rs"]
mod append;
#[path = "metrics_store/bench.rs"]
mod bench;
#[path = "common/fuzz.rs"]
mod fuzz;
#[path = "metrics_store/host.rs"]
mod host;
#[path = "metrics_store/pressure.rs"]
mod pressure;
#[path = "metrics_store/range.rs"]
mod range;
#[path = "metrics_store/ranged.rs"]
mod ranged;
#[path = "metrics_store/recovery.rs"]
mod recovery;
#[path = "metrics_store/upgrade.rs"]
mod upgrade;
#[path = "metrics_store/world.rs"]
mod world;
#[path = "../rattle/metrics_block/ffi/zstd.rs"]
mod zstd;

use host::{AppendOutcome, DriverError, StoreDriver};
use metrics_block::{Resolution, SeriesKind as StoredKind};
use metrics_store::*;
use metrics_wire as wire;
use std::collections::BTreeMap;
use world::*;

#[test]
fn deterministic_cases() {
    assert!(metrics_store::durability_case(b""));
    assert!(metrics_store::historical_case(b""));
    assert!(metrics_store::cold_case(b""));
    assert!(metrics_store::cache_case(b""));
    assert!(metrics_store::query_case(b""));
    assert!(metrics_store::lease_case(b""));
}

/// One batch of a sender, and when it sends it.
struct Sent {
    now_ms: u64,
    frame: Vec<u8>,
}

const START: u64 = NOW - 10;
const LONG_AGO: u64 = NOW - HOUR;

/// Live samples, history, and batches that have both, over more than one flush.
fn script() -> Vec<Sent> {
    let frames = [
        (
            0,
            Frame::new(1, 1)
                .total(NOW, "a/web", "requests", 5, Some(START))
                .delta(NOW, "b", "hits", 3)
                .event(1, NOW, "a", "deploy")
                .gauge(NOW, "a", "load", -4),
        ),
        (
            SECOND,
            Frame::new(1, 2)
                .total(NOW + SECOND, "a/web", "requests", 9, Some(START))
                .delta(NOW + SECOND, "b", "hits", 4),
        ),
        (
            2 * SECOND,
            Frame::new(1, 3)
                .total(LONG_AGO + 1000, "a", "spooled", 10, Some(LONG_AGO))
                .total(LONG_AGO + 2000, "a", "spooled", 30, Some(LONG_AGO))
                .total(NOW + 2 * SECOND, "a", "spooled", 50, Some(LONG_AGO))
                .delta(LONG_AGO, "b", "hits", 7)
                .event(2, LONG_AGO, "a", "deploy"),
        ),
        (
            70 * SECOND,
            Frame::new(1, 4)
                .total(NOW + 70 * SECOND, "a/web", "requests", 20, Some(START))
                .delta(NOW + 70 * SECOND, "b", "hits", 5),
        ),
        (
            71 * SECOND,
            Frame::new(1, 5).total(NOW + 71 * SECOND, "a", "spooled", 60, Some(LONG_AGO)),
        ),
        // Between what is counted already, so only the Delta sample is new.
        (
            72 * SECOND,
            Frame::new(1, 6)
                .total(LONG_AGO + 1500, "a", "spooled", 18, Some(LONG_AGO))
                .delta(LONG_AGO + 1, "b", "hits", 2),
        ),
    ];
    frames
        .into_iter()
        .map(|(after, frame)| Sent {
            now_ms: NOW + after,
            frame: frame.encode(),
        })
        .collect()
}

fn check_script(stored: &Stored, what: &str) {
    let expected = [
        (("a/web", "requests"), 20),
        (("a", "spooled"), 60),
        (("b", "hits"), 21),
    ];
    let expected: BTreeMap<_, _> = expected
        .map(|((scope, metric), total)| ((scope.to_owned(), metric.to_owned()), total))
        .into();
    assert_eq!(stored.totals(Resolution::Raw), expected, "{what}");
    assert_eq!(stored.events.len(), 2, "{what}");
    assert!(
        stored.events.values().all(|times| *times == 1),
        "{what}: an event is there twice"
    );
    assert_eq!(
        stored
            .of("load")
            .flat_map(|chunk| &chunk.signed)
            .collect::<Vec<_>>(),
        [&-4],
        "{what}"
    );
}

/// Sends the script to a store that fails once, and gives how many writes there were. A store that is gone is opened
/// again after `outage_ms`, which fails at its first write, then at its second, and so on until it gets through.
fn run_script(
    mode: DurabilityMode,
    seed: Option<u64>,
    fault: Option<Fault>,
    outage_ms: u64,
) -> u64 {
    let what = format!("{mode:?} seed={seed:?} {fault:?} outage={outage_ms}");
    let world = seed.map_or_else(World::default, |seed| {
        World::seeded(&mut fuzz::Rng::new(seed))
    });
    let config = small(mode);
    let mut late_ms = 0;
    let mut driver = Some(world.open(config, NOW).unwrap());
    let from = world.state().writes.len();
    world.arm(fault);
    let script = script();
    let mut at = 0;
    let mut tries = 0;
    let mut has_failed = false;
    while at <= script.len() {
        tries += 1;
        assert!(tries < 100, "{what}: stuck at {at}");
        let now_ms = script.get(at).map_or(NOW + 80 * SECOND, |sent| sent.now_ms) + late_ms;
        let is_done = match &mut driver {
            None => false,
            Some(driver) => match script.get(at) {
                Some(sent) => match driver.append(now_ms, &system(7), &sent.frame) {
                    AppendOutcome::Committed | AppendOutcome::Duplicate => true,
                    // The driver tells a refusal from what may still be there, and either way the batch may come again.
                    AppendOutcome::Refused(StoreError::Backpressure) | AppendOutcome::Ambiguous => {
                        false
                    }
                    AppendOutcome::Refused(error) => panic!("{what}: {error:?}"),
                },
                None => driver.flush(now_ms).is_ok(),
            },
        };
        // After a failure the store goes on, and is gone only once it wrote something else.
        let is_down = world.is_down() || (is_done && std::mem::take(&mut has_failed));
        if is_done {
            at += 1;
        } else {
            has_failed = true;
        }
        if !is_down {
            continue;
        }
        has_failed = false;
        drop(driver.take());
        late_ms = outage_ms;
        for step in 1.. {
            let loss = LOSSES[step as usize % 3];
            world.arm(Some(Fault {
                at: step,
                loss,
                is_crash: true,
            }));
            if let Ok(opened) = world.open(config, now_ms + late_ms) {
                driver = Some(opened);
                break;
            }
            assert!(step < 50, "{what}: never opens");
        }
        world.arm(None);
        // Only a flush keeps what a store without a log took, so its senders start over.
        if !mode.has_log() {
            at = 0;
        }
    }
    check_script(&world.stored(), &what);
    let writes = world.state().writes.len() - from;
    writes as u64
}

/// The sender only ever sends a batch again if it got no acknowledgment. Nothing may be lost or counted twice.
#[test]
fn a_failure_at_any_write_loses_nothing_and_counts_nothing_twice() {
    for mode in [LOGGED, DOUBLED] {
        // Include the original stream of hash words and the three streams compared
        // byte for byte with the former Rust journal during the migration.
        for seed in [None, Some(0), Some(1771), Some(93287)] {
            let writes = run_script(mode, seed, None, 0);
            assert!(writes > 10, "{writes}");
            std::thread::scope(|scope| {
                for loss in LOSSES {
                    for is_crash in [false, true] {
                        scope.spawn(move || {
                            for at in 1..=writes {
                                run_script(mode, seed, Some(Fault { at, loss, is_crash }), 0);
                                // By then everything in the log is history, and the live window has to start over.
                                if is_crash {
                                    run_script(
                                        mode,
                                        seed,
                                        Some(Fault { at, loss, is_crash }),
                                        2 * HOUR,
                                    );
                                }
                            }
                        });
                    }
                }
            });
        }
    }
}

#[test]
fn a_segment_opens_only_after_retirement_and_a_successful_reservation() {
    let mut engine = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
    alloc::sweep(
        "open segment",
        Journal::new,
        || (),
        |journal, ()| journal.append(&engine),
        |error| *error == StoreError::Allocation,
        |journal, _| (journal.active().map(str::to_owned), journal.repair()),
    );
    let mut journal = Journal::new();
    let mut envelope = Envelope::new(&system(7)).unwrap();
    envelope.push_frame(&script()[0].frame).unwrap();
    let record = engine.prepare(NOW, &envelope).unwrap();
    journal.append(&engine).unwrap();
    assert_eq!(journal.next(&mut engine, NOW), Err(StoreError::Invalid));
    journal.appended(record.len() as u64).unwrap();
    engine.commit_append().unwrap();
    let mut next = Envelope::new(&system(8)).unwrap();
    next.push_frame(&Frame::new(1, 1).delta(NOW, "a", "new", 1).encode())
        .unwrap();
    loop {
        let request = journal.next(&mut engine, NOW).unwrap();
        assert_eq!(journal.append(&engine), Err(StoreError::Invalid));
        match request {
            Persist::Compress => engine.supply(engine.page().unwrap().to_vec()).unwrap(),
            Persist::File | Persist::Publish { .. } | Persist::Checkpoint => {
                // A lost reply repeats the operation without advancing.
                assert_eq!(journal.next(&mut engine, NOW), Ok(request));
                journal.persisted(&mut engine, NOW).unwrap();
                if request == Persist::Checkpoint {
                    // Only the journal knows that retirement is outstanding.
                    let before = engine.ring_bytes();
                    engine.prepare(NOW, &next).unwrap();
                    assert_eq!(journal.append(&engine), Err(StoreError::Invalid));
                    engine.abort_append();
                    assert_eq!(engine.ring_bytes(), before);
                    assert_eq!(engine.logged(), 1);
                    assert_eq!(journal.repair(), None);
                }
            }
            Persist::Retire => {
                assert_eq!(journal.retiring(), Some("00000000000000000001.log"));
                journal.retired(true);
                break;
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(journal.next(&mut engine, NOW), Ok(Persist::Committed));
    let record = engine.prepare(NOW, &next).unwrap();
    journal.append(&engine).unwrap();
    assert_eq!(journal.active(), Some("00000000000000000002.log"));
    journal.appended(record.len() as u64).unwrap();
    engine.commit_append().unwrap();
    assert_eq!(engine.logged(), 2);
}

#[test]
fn recovery_checks_the_entire_listing_before_removing_staging_files() {
    let world = World::default();
    for name in ["checkpoint.tmp", "00000000000000000001.flush.tmp"] {
        world
            .state()
            .files
            .insert(name.into(), b"unfinished".to_vec());
    }
    for foreign in [
        "checkpoint.tmp.tmp",
        "00000000000000000001.log.tmp",
        "notes.tmp",
        "18446744073709551616.flush.tmp",
    ] {
        world.state().files.insert(foreign.into(), b"keep".to_vec());
        let before = world.state().files.clone();
        assert!(
            matches!(world.open(small(LOGGED), NOW), Err(DriverError::UnknownFile(name)) if name == foreign)
        );
        assert_eq!(world.state().files, before);
        assert!(world.state().writes.is_empty());
        world.state().files.remove(foreign);
    }
    world.open(small(LOGGED), NOW).unwrap();
    assert!(world.state().files.is_empty());
}

#[test]
fn a_refused_batch_leaves_nothing_on_disk() {
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    let tenant = source(3, Some("a"), PrincipalRole::Tenant, &[]);
    commit(
        &mut driver,
        NOW,
        &tenant,
        &Frame::new(1, 200).delta(NOW, "a", "hits", 1).encode(),
    );
    let writes = world.state().writes.len();
    let refused = [
        (
            NOW,
            Frame::new(1, 201)
                .delta(NOW, "a", "hits", 1)
                .delta(NOW, "b", "hits", 1),
            StoreError::Unauthorized,
        ),
        (
            NOW,
            Frame::new(1, 202).delta(NOW, "a", "moq.sessions", 1),
            StoreError::Unauthorized,
        ),
        (
            NOW,
            Frame::new(1, 204).total(LONG_AGO, "b", "requests", 9, Some(LONG_AGO)),
            StoreError::Unauthorized,
        ),
        (
            NOW,
            Frame::new(1, 1).delta(NOW, "a", "hits", 1),
            StoreError::Stale,
        ),
        (
            NOW + HOUR,
            Frame::new(1, 205).delta(NOW, "a", "hits", 1),
            StoreError::ClockJump,
        ),
    ];
    for (now_ms, frame, error) in refused {
        let frame = frame.encode();
        assert_eq!(
            driver.append(now_ms, &tenant, &frame),
            AppendOutcome::Refused(error)
        );
        assert_eq!(
            driver.ingest_historical(now_ms, &tenant, &frame),
            AppendOutcome::Refused(error)
        );
    }
    let anywhere = source(4, None, PrincipalRole::Tenant, &[]);
    let internal = Frame::new(1, 1)
        .total(LONG_AGO, ".self/store", "requests", 9, Some(LONG_AGO))
        .encode();
    assert_eq!(
        driver.ingest_historical(NOW, &anywhere, &internal),
        AppendOutcome::Refused(StoreError::Unauthorized)
    );
    assert!(matches!(
        driver.append(NOW, &tenant, b"no frame"),
        AppendOutcome::Refused(StoreError::Corrupt)
    ));
    assert_eq!(world.state().writes.len(), writes);
    // Once the clock is known to be right, the time counts.
    driver.advance_clock(NOW + HOUR);
    commit(
        &mut driver,
        NOW + HOUR,
        &tenant,
        &Frame::new(1, 206)
            .delta(NOW + HOUR, "a", "hits", 1)
            .encode(),
    );
}

#[test]
fn an_ambiguous_batch_counts_once_whether_or_not_its_record_is_there() {
    for loss in LOSSES {
        for is_crash in [false, true] {
            let world = World::default();
            let mut driver = world.open(small(LOGGED), NOW).unwrap();
            commit(
                &mut driver,
                NOW,
                &system(1),
                &Frame::new(1, 1).delta(NOW, "a", "hits", 1).encode(),
            );
            world.arm(Some(Fault {
                at: 1,
                loss,
                is_crash,
            }));
            let frame = Frame::new(1, 2).delta(NOW, "a", "hits", 10).encode();
            assert_eq!(
                driver.append(NOW, &system(1), &frame),
                AppendOutcome::Ambiguous
            );
            if is_crash {
                world.arm(None);
                drop(driver);
                driver = world.open(small(LOGGED), NOW).unwrap();
            }
            let expected = if is_crash && loss == Loss::Answer {
                AppendOutcome::Duplicate
            } else {
                AppendOutcome::Committed
            };
            assert_eq!(
                driver.append(NOW, &system(1), &frame),
                expected,
                "{loss:?} {is_crash}"
            );
            assert_eq!(
                driver.append(NOW, &system(1), &frame),
                AppendOutcome::Duplicate
            );
            driver.flush(NOW).unwrap();
            assert_eq!(world.stored().total("hits"), 11);
        }
    }
}

#[test]
fn a_flush_survives_a_restart_and_frees_the_log() {
    for mode in [LOGGED, DOUBLED] {
        let world = World::default();
        let mut driver = world.open(small(mode), NOW).unwrap();
        commit(
            &mut driver,
            NOW,
            &system(1),
            &Frame::new(1, 1)
                .total(NOW, "a", "requests", 100, Some(START))
                .encode(),
        );
        assert_eq!(
            world.files_ending(".log").len(),
            usize::from(mode.has_log())
        );
        assert!(driver.flush(NOW).unwrap());
        assert!(!driver.flush(NOW).unwrap(), "nothing is new");
        assert!(world.files_ending(".log").is_empty());
        assert_eq!(world.files_ending(".flush").len(), 1);
        assert!(world.state().files.contains_key("checkpoint"));
        let stored = world.stored();
        let chunk = stored.of("requests").next().unwrap();
        assert_eq!(
            (chunk.kind, chunk.latest),
            (
                StoredKind::CumulativeInt,
                Some((Some(START), NOW, Some(100)))
            )
        );
        assert_eq!(stored.cursors[&chunk.key].len(), 1);
        assert!(stored.imports[&chunk.key].is_empty());
        drop(driver);

        let mut driver = world.open(small(mode), NOW + SECOND).unwrap();
        assert_eq!(
            driver.append(
                NOW + SECOND,
                &system(1),
                &Frame::new(1, 1).delta(NOW, "a", "other", 1).encode()
            ),
            AppendOutcome::Duplicate
        );
        // The stream goes on from its baseline, so there is no spike of all 107.
        commit(
            &mut driver,
            NOW + SECOND,
            &system(1),
            &Frame::new(1, 2)
                .total(NOW + SECOND, "a", "requests", 107, Some(START))
                .encode(),
        );
        driver.flush(NOW + SECOND).unwrap();
        let stored = world.stored();
        assert_eq!(
            stored
                .of("requests")
                .map(|chunk| chunk.counts.clone())
                .collect::<Vec<_>>(),
            [[100], [7]]
        );
        assert_eq!(
            stored.of("requests").map(|chunk| chunk.resets).sum::<u64>(),
            0
        );
    }
}

/// The flush file and the checkpoint are both written after the seal, and the blocks between them.
#[test]
fn a_flush_that_fails_goes_on_with_the_same_blocks() {
    let clean = {
        let world = World::default();
        let mut driver = world.open(small(LOGGED), NOW).unwrap();
        commit(
            &mut driver,
            NOW,
            &system(1),
            &Frame::new(1, 1)
                .delta(NOW, "a", "hits", 1)
                .delta(NOW, "b", "hits", 2)
                .encode(),
        );
        let from = world.state().writes.len();
        driver.flush(NOW).unwrap();
        let state = world.state();
        state.writes[from..].to_vec()
    };
    assert_eq!(clean.len(), 5, "{clean:?}");
    for at in 1..=4 {
        for loss in LOSSES {
            let world = World::default();
            let mut driver = world.open(small(LOGGED), NOW).unwrap();
            commit(
                &mut driver,
                NOW,
                &system(1),
                &Frame::new(1, 1)
                    .delta(NOW, "a", "hits", 1)
                    .delta(NOW, "b", "hits", 2)
                    .encode(),
            );
            world.arm(Some(Fault {
                at,
                loss,
                is_crash: false,
            }));
            assert!(driver.flush(NOW).is_err());
            assert_eq!(
                world.files_ending(".log").len(),
                1,
                "the log goes only once the checkpoint is there"
            );
            let sealed: Vec<_> = (0..2)
                .map(|block| driver.engine().flush_key(block).unwrap().to_owned())
                .collect();
            // A batch that came now could be in no flush, so this has to be over first.
            commit(
                &mut driver,
                NOW + 1,
                &system(1),
                &Frame::new(1, 2).delta(NOW + 1, "a", "later", 1).encode(),
            );
            assert_eq!(driver.engine().flushed(), 1);
            let objects: Vec<_> = world.state().objects.keys().cloned().collect();
            let mut expected = sealed.clone();
            expected.sort();
            assert_eq!(objects, expected);
            driver.flush(NOW + 2).unwrap();
            let stored = world.stored();
            assert_eq!((stored.total("hits"), stored.total("later")), (3, 1));
            // The second flush starts right after the first.
            let mut spans: Vec<_> = stored
                .cursors
                .values()
                .map(|spans| (spans[0].1, spans[0].2))
                .collect();
            spans.sort();
            assert_eq!(spans, [(1, 2), (1, 2), (3, 3)]);
        }
    }
}

#[test]
fn an_outage_longer_than_the_window_does_not_reclassify_a_live_batch() {
    let world = World::default();
    let edge = source(5, Some("a"), PrincipalRole::Tenant, &[("node", "eu-1")]);
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    let frame = Frame::new(77, 1)
        .total(NOW, "a", "requests", 40, Some(START))
        .total(NOW + 50 * SECOND, "a", "requests", 45, Some(START))
        .delta(NOW, "a", "hits", 1)
        .delta(NOW + 50 * SECOND, "a", "hits", 2)
        .event(1, NOW, "a", "deploy")
        .event(2, NOW + 50 * SECOND, "a", "deploy");
    commit(&mut driver, NOW + 50 * SECOND, &edge, &frame.encode());
    drop(driver);
    // The first half is older than the window by now, and the second is not.
    let now_ms = NOW + 15 * MINUTE + 20 * SECOND;
    let mut driver = world.open(small(LOGGED), now_ms).unwrap();
    driver.flush(now_ms).unwrap();
    let stored = world.stored();
    assert_eq!(stored.total("requests"), 45);
    assert_eq!(stored.total("hits"), 3);
    assert_eq!(stored.events.len(), 2);
    for chunk in &stored.chunks {
        assert_eq!(chunk.labels, [("node".to_owned(), "eu-1".to_owned())]);
        assert_eq!(chunk.times, [NOW, NOW + 50 * SECOND]);
        assert!(stored.imports[&chunk.key].is_empty());
        assert_eq!(stored.cursors[&chunk.key].len(), 1);
    }
    assert_eq!(stored.chunks.len(), 2);
    assert_eq!(
        driver.append(
            now_ms,
            &edge,
            &Frame::new(77, 1).delta(now_ms, "a", "hits", 9).encode()
        ),
        AppendOutcome::Duplicate
    );
    // Fresh input is still checked against the authenticated grant.
    assert_eq!(
        driver.append(
            now_ms,
            &edge,
            &Frame::new(77, 2).delta(now_ms, "b", "hits", 9).encode()
        ),
        AppendOutcome::Refused(StoreError::Unauthorized)
    );
}

fn kinds(at_ms: u64, batch_id: u64, factor: u64) -> Vec<u8> {
    let real = |value: f64| wire::NonNegativeFinite::new(value).unwrap();
    let histogram = |count: u64| {
        let mut histogram = wire::ExpHistogram::new(
            wire::Scale::new(3).unwrap(),
            wire::BucketLimit::new(160).unwrap(),
        );
        for value in 0..count {
            histogram
                .observe(wire::Finite::new(1.0 + value as f64).unwrap(), 1)
                .unwrap();
        }
        wire::SampleValue::Histogram(histogram)
    };
    let float = |value: f64| wire::SampleValue::Counter(wire::CounterValue::Float(real(value)));
    let start = Some(NOW - 2 * HOUR);
    let window_ms = 1000;
    let labels: &[(&str, &str)] = &[("zone", "x")];
    use wire::SeriesKind::*;
    Frame::new(9, batch_id)
        .sample(
            at_ms,
            "a",
            "delta_int",
            labels,
            DeltaCounterInt { window_ms },
            None,
            integer(3 * factor),
        )
        .sample(
            at_ms,
            "a",
            "delta_float",
            labels,
            DeltaCounterFloat { window_ms },
            None,
            float(1.5 * factor as f64),
        )
        .sample(
            at_ms,
            "a",
            "delta_histogram",
            labels,
            DeltaHistogram { window_ms },
            None,
            histogram(2 * factor),
        )
        .sample(
            at_ms,
            "a",
            "total_int",
            labels,
            CumulativeCounterInt,
            start,
            integer(10 * factor),
        )
        .sample(
            at_ms,
            "a",
            "total_float",
            labels,
            CumulativeCounterFloat,
            start,
            float(2.5 * factor as f64),
        )
        .sample(
            at_ms,
            "a",
            "total_histogram",
            labels,
            CumulativeHistogram,
            start,
            histogram(4 * factor),
        )
        .sample(
            at_ms,
            "a",
            "gauge_int",
            labels,
            GaugeInt,
            None,
            wire::SampleValue::Gauge(wire::GaugeValue::Integer(-7)),
        )
        .sample(
            at_ms,
            "a",
            "gauge_float",
            labels,
            GaugeFloat,
            None,
            wire::SampleValue::Gauge(wire::GaugeValue::Float(wire::Finite::new(0.5).unwrap())),
        )
        .encode()
}

/// Both ways into storage write each kind the same way, so that compaction never adds a total to increases.
#[test]
fn every_kind_is_stored_live_and_as_history() {
    for history in [false, true] {
        let world = World::default();
        let mut driver = world.open(small(LOGGED), NOW).unwrap();
        let (first, second) = if history {
            (NOW - HOUR, NOW - HOUR + SECOND)
        } else {
            (NOW, NOW + SECOND)
        };
        commit(&mut driver, NOW, &system(1), &kinds(first, 1, 1));
        commit(&mut driver, NOW + SECOND, &system(1), &kinds(second, 2, 2));
        driver.flush(NOW + SECOND).unwrap();
        let stored = world.stored();
        let kinds: BTreeMap<_, _> = stored
            .chunks
            .iter()
            .map(|chunk| (chunk.metric.as_str(), chunk))
            .collect();
        assert_eq!(kinds.len(), 8);
        assert_eq!(stored.chunks.len(), 8, "{history}");
        for (metric, kind, counts, reals) in [
            ("delta_int", StoredKind::CounterInt, vec![3, 6], vec![]),
            (
                "delta_float",
                StoredKind::CounterFloat,
                vec![],
                vec![1.5, 3.0],
            ),
            ("delta_histogram", StoredKind::Histogram, vec![2, 4], vec![]),
            ("total_int", StoredKind::CumulativeInt, vec![10, 10], vec![]),
            (
                "total_float",
                StoredKind::CumulativeFloat,
                vec![],
                vec![2.5, 2.5],
            ),
            (
                "total_histogram",
                StoredKind::CumulativeHistogram,
                vec![4, 4],
                vec![],
            ),
            ("gauge_int", StoredKind::GaugeInt, vec![], vec![]),
            (
                "gauge_float",
                StoredKind::GaugeFloat,
                vec![],
                vec![0.5, 0.5],
            ),
        ] {
            let chunk = kinds[metric];
            assert_eq!(
                (chunk.kind, &chunk.counts, &chunk.reals),
                (kind, &counts, &reals),
                "{metric} {history}"
            );
            assert_eq!(chunk.times, [first, second]);
            assert_eq!(chunk.labels, [("zone".to_owned(), "x".to_owned())]);
            assert_eq!(
                chunk.latest.map(|latest| latest.1),
                metric.starts_with("total").then_some(second),
                "{metric}"
            );
        }
        assert_eq!(kinds["gauge_int"].signed, [-7, -7]);
        drop(driver);
        // Every kind of baseline comes back.
        let mut driver = world.open(small(LOGGED), NOW + 2 * SECOND).unwrap();
        commit(
            &mut driver,
            NOW + 2 * SECOND,
            &system(1),
            &self::kinds(NOW + 2 * SECOND, 3, 3),
        );
        driver.flush(NOW + 2 * SECOND).unwrap();
        let stored = world.stored();
        assert_eq!(stored.total("total_int"), 30);
        assert_eq!(stored.total("total_histogram"), 12);
        assert_eq!(
            stored
                .of("total_float")
                .flat_map(|chunk| &chunk.reals)
                .sum::<f64>(),
            7.5
        );
        assert_eq!(
            stored.chunks.iter().map(|chunk| chunk.resets).sum::<u64>(),
            0
        );
    }
}

#[test]
fn overflow_and_marks_stay_with_their_tenant() {
    let world = World::default();
    let mut config = small(LOGGED);
    config.max_series_per_scope = 2;
    let mut driver = world.open(config, NOW).unwrap();
    let mut frame = Frame::new(1, 1).delta(NOW, "quiet", "hits", 1);
    for series in 0..10u64 {
        let id = series.to_string();
        frame = frame.sample(
            NOW,
            "noisy",
            "hits",
            &[("id", &id)],
            wire::SeriesKind::DeltaCounterInt { window_ms: 1000 },
            None,
            integer(1),
        );
    }
    commit(&mut driver, NOW, &system(1), &frame.encode());
    driver.flush(NOW).unwrap();
    let stored = world.stored();
    let noisy: u64 = stored
        .of("hits")
        .filter(|chunk| chunk.scope == "noisy")
        .flat_map(|chunk| &chunk.counts)
        .sum();
    assert_eq!(noisy, 10, "what is over the limit is folded, not dropped");
    assert!(
        stored
            .of("hits")
            .any(|chunk| chunk.class != metrics_block::OverflowClass::Exact)
    );
    assert!(!stored.quality.is_empty());
    for (key, scope, bits) in &stored.quality {
        assert_ne!(*bits, 0);
        assert!(
            key.starts_with("noisy/") && scope == "noisy",
            "{key} {scope}"
        );
    }
    let quiet = stored
        .of("hits")
        .find(|chunk| chunk.scope == "quiet")
        .unwrap();
    assert!(quiet.key.starts_with("quiet/raw/"));
    assert_eq!(quiet.class, metrics_block::OverflowClass::Exact);

    assert_eq!(driver.delete_tenant("noisy", 1 << 20).unwrap(), 1);
    assert!(
        driver.delete_tenant("quiet/deeper", 1 << 20).is_err(),
        "a block has all scopes of its tenant"
    );
    let stored = world.stored();
    assert_eq!(stored.chunks.len(), 1);
    assert_eq!(
        driver.read_block(&stored.chunks[0].key).unwrap(),
        world.state().objects[&stored.chunks[0].key]
    );
}

/// The first snapshot counts in full. At that same time, a backfill must end at zero
/// and a later import must go on from the snapshot's value.
#[test]
fn history_on_either_side_of_a_counter_that_opened_at_its_first_snapshot() {
    let at = LONG_AGO;
    let first = (at, at, 4);
    let earlier = (at - SECOND, at - SECOND, 9);
    let later = (at + SECOND, at, 7);
    for live in [false, true] {
        for import in [
            &[later][..],
            &[earlier],
            &[earlier, later],
            &[earlier, first, later, later],
        ] {
            let world = World::default();
            let now = if live { at } else { NOW };
            let mut driver = world.open(small(LOGGED), now).unwrap();
            let mut totals = BTreeMap::new();
            let mut send = |driver: &mut StoreDriver, now, batch, points: &[(u64, u64, u64)]| {
                let mut frame = Frame::new(1, batch);
                for &(ts, start, total) in points {
                    // Each monotone lifetime contributes its largest sent total, in any order.
                    let high = totals.entry(start).or_insert(0);
                    *high = total.max(*high);
                    frame = frame.total(ts, "a", "requests", total, Some(start));
                }
                commit(driver, now, &system(1), &frame.encode());
            };
            send(&mut driver, now, 1, &[first]);
            if live {
                driver.flush(now).unwrap();
                drop(driver);
                driver = world.open(small(LOGGED), NOW).unwrap();
            }
            send(&mut driver, NOW, 2, import);
            driver.flush(NOW).unwrap();
            let stored = world.stored();
            assert_eq!(
                stored.total("requests"),
                totals.values().sum::<u64>(),
                "live={live} import={import:?}"
            );
            assert_eq!(
                stored.of("requests").map(|chunk| chunk.resets).sum::<u64>(),
                totals.len() as u64 - 1,
                "live={live} import={import:?}"
            );
            assert!(stored.quality.is_empty(), "{:?}", stored.quality);
        }
    }
}

/// An earlier sample can tell us the lifetime of a baseline with no start.
/// A drop under that same start marks a reset but adds nothing.
#[test]
fn a_backfill_establishes_the_start_of_a_baseline() {
    let start = LONG_AGO;
    for peak in [12, 10] {
        let world = World::default();
        let mut driver = world.open(small(LOGGED), NOW).unwrap();
        let mut baseline = Frame::new(1, 1).total(start + 20, "a", "requests", 10, None);
        if peak > 10 {
            baseline = baseline.total(start + 21, "a", "requests", peak, None);
        }
        let both = Frame::new(1, 2)
            .total(start + 10, "a", "requests", 7, Some(start))
            .total(start + 30, "a", "requests", 4, Some(start));
        for frame in [baseline, both] {
            commit(&mut driver, NOW, &system(1), &frame.encode());
        }
        driver.flush(NOW).unwrap();
        let stored = world.stored();
        assert_eq!(stored.total("requests"), peak);
        assert_eq!(
            stored.of("requests").map(|chunk| chunk.resets).sum::<u64>(),
            1
        );
    }
}

/// Two samples of a stream are in one import, and the one between them in another.
#[test]
fn a_backfill_between_two_snapshots_changes_no_total() {
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    let t0 = NOW - NOW % HOUR - 5 * HOUR;
    let ends = Frame::new(1, 1)
        .total(t0, "a", "requests", 0, Some(t0))
        .total(t0 + 10, "a", "requests", 100, Some(t0));
    let middle = Frame::new(1, 2)
        .total(t0 + 5, "a", "requests", 50, Some(t0))
        .delta(t0 + 5, "a", "hits", 1);
    for frame in [ends.encode(), middle.encode()] {
        assert_eq!(
            driver.ingest_historical(NOW, &system(1), &frame),
            AppendOutcome::Committed
        );
        assert_eq!(
            driver.ingest_historical(NOW, &system(1), &frame),
            AppendOutcome::Duplicate
        );
    }
    // The very same snapshots in another batch are no news either.
    let again = Frame::new(2, 1)
        .total(t0 + 5, "a", "requests", 50, Some(t0))
        .total(t0 + 10, "a", "requests", 100, Some(t0));
    assert_eq!(
        driver.ingest_historical(NOW, &system(2), &again.encode()),
        AppendOutcome::Committed
    );
    let stored = world.stored();
    assert_eq!(stored.total("requests"), 100);
    assert_eq!(stored.all_imports().len(), 2);
    driver
        .compact(Some("a"), CompactConfig::new(), NOW)
        .unwrap();
    let stored = world.stored();
    for tier in [Resolution::Raw, Resolution::OneMinute, Resolution::OneHour] {
        assert_eq!(
            stored.totals(tier)[&("a".to_owned(), "requests".to_owned())],
            100,
            "{tier:?}"
        );
        assert_eq!(
            stored.totals(tier)[&("a".to_owned(), "hits".to_owned())],
            1,
            "{tier:?}"
        );
    }
}

/// After a restart a counter goes on from what was counted, whatever its next snapshots leave out. Only a new start is a
/// reset, and that is marked.
#[test]
fn a_counter_that_starts_over_after_a_restart_is_marked_once() {
    for mode in [LOGGED, DOUBLED] {
        let world = World::default();
        let mut driver = world.open(small(mode), NOW).unwrap();
        let total = |batch, ts_ms, total, start_ms| {
            Frame::new(1, batch)
                .total(ts_ms, "a", "requests", total, start_ms)
                .encode()
        };
        let resets = |world: &World| {
            let stored = world.stored();
            let marks = stored.of("requests").map(|chunk| chunk.resets).sum::<u64>();
            (stored.total("requests"), marks)
        };
        commit(
            &mut driver,
            NOW,
            &system(1),
            &total(1, NOW, 10, Some(START)),
        );
        let at = NOW + SECOND;
        commit(&mut driver, at, &system(1), &total(2, at, 20, Some(START)));
        driver.flush(at).unwrap();
        drop(driver);

        let at = NOW + 2 * SECOND;
        let mut driver = world.open(small(mode), at).unwrap();
        // One from in between, and one that doesn't say when it started.
        let between = total(3, NOW + SECOND / 2, 15, Some(START));
        assert_eq!(
            driver.ingest_historical(at, &system(1), &between),
            AppendOutcome::Committed
        );
        let at = NOW + 3 * SECOND;
        commit(&mut driver, at, &system(1), &total(4, at, 20, None));
        driver.flush(at).unwrap();
        assert_eq!(resets(&world), (20, 0), "{mode:?}");

        let start_ms = NOW + 4 * SECOND;
        for (batch, count) in [(5, 3), (6, 4)] {
            let at = NOW + batch * SECOND;
            let frame = total(batch, at, count, Some(start_ms));
            commit(&mut driver, at, &system(1), &frame);
        }
        driver.flush(NOW + 6 * SECOND).unwrap();
        assert_eq!(resets(&world), (24, 1), "{mode:?}");
    }
}

/// An agent was cut off for an hour, sends what it kept, and then goes on live. A flush comes at any point.
#[test]
fn a_spool_goes_on_into_the_live_window() {
    for flush_every in [1, 7, 1000] {
        let world = World::default();
        let mut driver = world.open(small(LOGGED), NOW).unwrap();
        let first = NOW - HOUR;
        let mut now_ms = NOW;
        let total = |minute: u64| 1000 + minute * minute;
        for (batch, minute) in (0..=70u64).enumerate() {
            let at_ms = first + minute * MINUTE;
            now_ms = now_ms.max(at_ms);
            let frame = Frame::new(1, batch as u64 + 1)
                .total(at_ms, "a", "requests", total(minute), Some(first - HOUR))
                .encode();
            commit(&mut driver, now_ms, &system(1), &frame);
            if batch % flush_every == flush_every - 1 {
                driver.flush(now_ms).unwrap();
            }
            if minute == 30 {
                drop(driver);
                driver = world.open(small(LOGGED), now_ms).unwrap();
            }
        }
        driver.flush(now_ms).unwrap();
        let stored = world.stored();
        assert_eq!(
            stored.total("requests"),
            total(70),
            "flush every {flush_every}"
        );
        assert_eq!(
            stored.of("requests").map(|chunk| chunk.resets).sum::<u64>(),
            0
        );
        // The spool alone, and with it what came live, are told apart by where they came from.
        assert!(stored.imports.values().any(|imports| !imports.is_empty()));
        assert!(stored.cursors.values().any(|spans| !spans.is_empty()));
        // Compaction puts both together.
        driver
            .compact(Some("a"), CompactConfig::new(), now_ms + 3 * HOUR)
            .unwrap();
        let after = world.stored();
        for tier in [Resolution::Raw, Resolution::OneMinute, Resolution::OneHour] {
            assert_eq!(
                after.totals(tier).into_values().sum::<u64>(),
                total(70),
                "{tier:?}"
            );
        }
        assert_eq!(
            after.all_imports(),
            stored.all_imports(),
            "a merge keeps what its inputs came from"
        );
        if flush_every == 1 {
            let raw = |stored: &Stored| {
                stored
                    .of("requests")
                    .filter(|chunk| chunk.resolution == Resolution::Raw)
                    .map(|chunk| chunk.key.clone())
                    .collect::<Vec<_>>()
            };
            assert!(
                raw(&after).len() < raw(&stored).len(),
                "raw blocks were merged"
            );
            let mixed =
                |key: &String| !after.imports[key].is_empty() && !after.cursors[key].is_empty();
            assert!(
                raw(&after).iter().any(mixed),
                "history and a flush are in one block"
            );
        }
        let again = driver
            .compact(Some("a"), CompactConfig::new(), now_ms + 3 * HOUR)
            .unwrap();
        assert_eq!((again.written, again.stranded), (0, 0));
    }
}

/// Snapshots of streams that start over come in any order and any cut. The sum of all increases has to be the same.
#[test]
fn increases_do_not_depend_on_how_an_import_is_cut() {
    fuzz::cases("cut", 200, |rng| {
        let series = |id: u64| BlockHash {
            high: 0,
            low: id as u128,
        };
        let mut all = Vec::new();
        let mut expected = BTreeMap::new();
        for id in 0..3 {
            let (mut total, mut start_ms, mut sum) = (rng.below(50), 0, 0);
            for step in 1..=1 + rng.below(12) {
                let ts_ms = step * 100;
                if step > 1 {
                    let grown = rng.below(20);
                    if rng.one_in(4) {
                        (total, start_ms) = (grown, ts_ms - 50);
                    } else {
                        total += grown;
                    }
                    sum += grown;
                }
                all.push((id, ts_ms, total, start_ms));
            }
            expected.insert(id, sum);
        }
        rng.shuffle(&mut all);
        let mut table = SnapshotTable::new();
        let mut added = 0;
        while !all.is_empty() {
            let rest = all.split_off((1 + rng.below(6) as usize).min(all.len()));
            let batch = |all: &[(u64, u64, u64, u64)]| {
                all.iter()
                    .map(|&(id, ts_ms, total, start_ms)| {
                        Snapshot::counter(
                            series(id),
                            ts_ms,
                            CounterValue::Integer(total),
                            Some(start_ms),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            added += table.ingest_batch(batch(&all)).unwrap().added;
            let again = table.ingest_batch(batch(&all)).unwrap();
            assert_eq!((again.added, again.conflicts), (0, 0));
            all = rest;
        }
        let mut count = 0;
        for (id, sum) in expected {
            count += table.snapshot_count(series(id));
            let increases = (0..table.increase_count(series(id)))
                .map(|at| table.integer_increase(series(id), at).unwrap().1);
            assert_eq!(increases.sum::<u64>(), sum);
        }
        assert_eq!(count, added as usize);
    });
}

fn snapshots(series: u128, times: std::ops::Range<u64>) -> Vec<Snapshot> {
    times
        .map(|ts| {
            Snapshot::counter(
                BlockHash {
                    high: 0,
                    low: series,
                },
                ts,
                CounterValue::Integer(ts * 10),
                Some(0),
            )
        })
        .collect()
}

#[test]
fn snapshot_backfill_is_idempotent() {
    let series = BlockHash { high: 0, low: 1 };
    let mut table = SnapshotTable::new();
    let at = |ts, total| {
        vec![Snapshot::counter(
            series,
            ts,
            CounterValue::Integer(total),
            Some(0),
        )]
    };
    for (ts, total) in [(0, 0), (10, 100), (5, 50), (5, 50)] {
        table.ingest_batch(at(ts, total)).unwrap();
    }
    assert_eq!(
        (0..2)
            .map(|increase| table.integer_increase(series, increase).unwrap())
            .collect::<Vec<_>>(),
        [(5, 50), (10, 50)]
    );
    assert_eq!(table.increase_count(series), 2);
    // Another value for a time that has one is counted as a conflict, and the first stays.
    let outcome = table.ingest_batch(at(10, 99)).unwrap();
    assert_eq!((outcome.added, outcome.conflicts), (0, 1));
    assert_eq!(table.integer_increase(series, 1), Some((10, 50)));
}

#[test]
fn an_import_costs_nothing_for_other_series_and_changes_all_or_nothing() {
    let filled = |others: u128| {
        let mut table = SnapshotTable::new();
        for series in 0..others {
            table.ingest_batch(snapshots(series + 10, 0..50)).unwrap();
        }
        table.ingest_batch(snapshots(1, 0..5)).unwrap();
        table
    };
    let cost = |others| {
        let mut table = filled(others);
        let batch = snapshots(1, 5..10);
        let before = (alloc::allocations(), alloc::live());
        table.ingest_batch(batch).unwrap();
        (alloc::allocations() - before.0, alloc::live() - before.1)
    };
    assert_eq!(cost(1), cost(500));
    let view = |table: &SnapshotTable| {
        [1, 2, 10, 11, 12].map(|id| {
            let series = BlockHash { high: 0, low: id };
            (
                table.snapshot_count(series),
                (0..table.increase_count(series))
                    .map(|at| table.integer_increase(series, at))
                    .collect::<Vec<_>>(),
            )
        })
    };
    let batch = || {
        [
            snapshots(1, 3..8),
            snapshots(2, 0..4),
            snapshots(11, 60..64),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
    };
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        // The generated Rust copies the argument for the first one, which isn't the table's and can't fail.
        for after in 1.. {
            let _step =
                alloc::Step::new("SnapshotTable::ingest_batch", "refused allocation", after);
            let mut table = filled(3);
            let (before, incoming) = (view(&table), batch());
            let (result, refused) = alloc::refuse(after, refusal, || table.ingest_batch(incoming));
            if refused == 0 {
                assert!(after > 10, "{after}");
                break;
            }
            assert_eq!(result, Err(StoreError::Allocation));
            assert_eq!(view(&table), before);
            table.ingest_batch(batch()).unwrap();
            assert_eq!(
                [1, 2, 11].map(|low| table.snapshot_count(BlockHash { high: 0, low })),
                [8, 4, 54]
            );
        }
    }
}

/// Without memory in the middle of a change the engine halts, so nobody trusts what it has. The log then has it all.
#[test]
fn an_engine_without_memory_refuses_or_halts() {
    let batch = Frame::new(1, 2)
        .total(NOW - HOUR, "a", "spooled", 5, Some(NOW - 2 * HOUR))
        .total(NOW, "a", "requests", 9, Some(START))
        .event(1, NOW, "b", "deploy")
        .encode();
    let envelope = || {
        let mut envelope = Envelope::new(&system(1)).unwrap();
        envelope.push_frame(&batch).unwrap();
        envelope
    };
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        let mut done = false;
        for after in 0..10_000 {
            let mut engine = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
            let envelope = envelope();
            let (result, refused) = alloc::refuse(after, refusal, || {
                engine.admit(NOW, &envelope)?;
                let record = engine.prepare(NOW, &envelope)?;
                engine.commit_append()?;
                engine.seal(NOW)?;
                Ok::<_, StoreError>(record)
            });
            if refused == 0 {
                result.unwrap();
                done = true;
                break;
            }
            match result {
                // It could do without, as the ring can let one sample go. It says so where that matters.
                Ok(_) => assert!(!engine.is_halted()),
                Err(_) if engine.is_halted() => {
                    assert_eq!(engine.admit(NOW, &envelope), Err(StoreError::Ambiguous));
                    assert_eq!(engine.apply(NOW, &envelope), Err(StoreError::Ambiguous));
                    assert!(engine.seal(NOW).is_err() && engine.commit().is_err());
                }
                Err(_) => {
                    assert_eq!(
                        (engine.logged(), engine.flushed()),
                        (0, 0),
                        "a refusal changes nothing"
                    );
                    engine.admit(NOW, &envelope).unwrap();
                    engine.apply(NOW, &envelope).unwrap();
                }
            }
        }
        assert!(done);
    }
}

#[test]
fn a_repeated_request_is_told_apart_over_a_restart() {
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    let request = |driver: &mut StoreDriver, now_ms, digest: u128, batch: u64| {
        let frames = [
            Frame::new(1, batch).delta(now_ms, "a", "hits", 1).encode(),
            Frame::new(1, batch + 1)
                .delta(now_ms, "a", "hits", 1)
                .encode(),
        ];
        driver.append_all(
            now_ms,
            &system(1),
            &frames.each_ref().map(Vec::as_slice),
            Some((digest, NOW + 10 * MINUTE)),
        )
    };
    assert_eq!(request(&mut driver, NOW, 5, 1), AppendOutcome::Committed);
    // A retry through HTTP gets new batch ids, and only the digest tells it.
    assert_eq!(request(&mut driver, NOW, 5, 3), AppendOutcome::Duplicate);
    drop(driver);
    let mut driver = world.open(small(LOGGED), NOW + 1).unwrap();
    assert_eq!(
        request(&mut driver, NOW + 1, 5, 3),
        AppendOutcome::Duplicate
    );
    driver.flush(NOW + 1).unwrap();
    drop(driver);
    let mut driver = world.open(small(LOGGED), NOW + 2).unwrap();
    assert_eq!(
        request(&mut driver, NOW + 2, 5, 3),
        AppendOutcome::Duplicate
    );
    for digest in 6..9 {
        assert_eq!(
            request(&mut driver, NOW + 2, digest, digest as u64 * 2),
            AppendOutcome::Committed
        );
    }
    // Forgetting one to make room would let its repeat count.
    assert_eq!(
        request(&mut driver, NOW + 2, 9, 30),
        AppendOutcome::Refused(StoreError::Backpressure)
    );
    assert_eq!(
        request(&mut driver, NOW + 11 * MINUTE, 9, 30),
        AppendOutcome::Committed
    );
    driver.flush(NOW + 11 * MINUTE).unwrap();
    assert_eq!(world.stored().total("hits"), 10);
}

/// So many points of one series would push each other out of the ring before they are stored.
#[test]
fn a_busy_series_is_flushed_before_it_is_full() {
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    let mut sent = 0;
    for batch in 0..20u64 {
        let mut frame = Frame::new(1, batch + 1);
        for point in 0..200 {
            frame = frame.delta(NOW + batch * 200 + point, "a", "hits", 1);
            sent += 1;
        }
        commit(
            &mut driver,
            NOW + (batch + 1) * 200,
            &system(1),
            &frame.encode(),
        );
    }
    driver.flush(NOW + SECOND).unwrap();
    let stored = world.stored();
    assert_eq!(stored.total("hits"), sent);
    assert!(stored.quality.is_empty(), "{:?}", stored.quality);
}

#[test]
fn a_live_sample_near_the_window_boundary_survives_until_flush() {
    let world = World::default();
    let config = small(LOGGED);
    let mut driver = world.open(config, NOW).unwrap();
    let first = NOW - config.window_ms + 2;
    commit(
        &mut driver,
        NOW,
        &system(1),
        &Frame::new(1, 1).delta(first, "a", "hits", 1).encode(),
    );
    commit(
        &mut driver,
        NOW + 3,
        &system(1),
        &Frame::new(1, 2).delta(NOW + 3, "a", "hits", 1).encode(),
    );
    driver.flush(NOW + 3).unwrap();
    assert_eq!(world.stored().total("hits"), 2);
}

#[test]
fn damage_is_refused_and_never_cut_off() {
    let world = World::default();
    let (mut driver, startup) = alloc::peak(|| world.open(small(LOGGED), NOW).unwrap());
    commit(
        &mut driver,
        NOW,
        &system(1),
        &Frame::new(1, 1).delta(NOW, "a", "hits", 1).encode(),
    );
    driver.flush(NOW).unwrap();
    for batch in 2..5 {
        commit(
            &mut driver,
            NOW,
            &system(1),
            &Frame::new(1, batch).delta(NOW, "a", "hits", 1).encode(),
        );
    }
    drop(driver);
    let whole = world.state().files.clone();
    let mut names: Vec<_> = whole.keys().cloned().collect();
    names.retain(|name| !name.ends_with(".tmp"));
    assert_eq!(names.len(), 3, "{names:?}");
    // Opening an empty store accounts for the ring. Replaying these files cost
    // at most another 5,570 bytes for the MB04 fixture (890 bytes before
    // truncation, 788 at the peak). This still fits the 16 bytes/byte ceiling.
    let heap = fuzz::HeapLimit {
        per_byte: 16,
        fixed: startup as usize,
    };
    let recover = move |world: &World| {
        let bytes = world.state().files.values().map(Vec::len).sum();
        heap.check(bytes, || world.open(small(LOGGED), NOW))
    };
    std::thread::scope(|scope| {
        for bit in 0..8 {
            let (names, whole) = (&names, &whole);
            scope.spawn(move || {
                for (name, at) in names
                    .iter()
                    .flat_map(|name| (0..whole[name].len()).map(move |at| (name, at)))
                {
                    let world = World::default();
                    let mut files = whole.clone();
                    files.get_mut(name).unwrap()[at] ^= 1 << bit;
                    world.state().files = files.clone();
                    assert!(recover(&world).is_err(), "{name}: bit {bit} of {at}");
                    assert_eq!(world.state().files, files);
                }
            });
        }
    });
    // A log that ends anywhere in its last record was cut off by a crash.
    let log = names.iter().find(|name| name.ends_with(".log")).unwrap();
    let mut at = 0;
    let mut last = 0;
    while let Some(record) = record_at(&whole[log], at).unwrap() {
        (last, at) = (at, record.next);
    }
    let published = world.state().objects.clone();
    // Restore the entire published partition. Replaying a torn log on a
    // current store should not also measure migration of an old directory.
    let expired = world.state().expired.clone();
    for len in last..whole[log].len() {
        let world = World::default();
        let mut files = whole.clone();
        files.get_mut(log).unwrap().truncate(len);
        world.state().files = files;
        world.state().objects = published.clone();
        world.state().expired = expired.clone();
        let driver = recover(&world).unwrap();
        assert_eq!(
            (driver.engine().logged(), driver.engine().covered()),
            (3, 3)
        );
        assert!(!world.state().files.contains_key(log));
        assert_eq!(world.stored().total("hits"), 3);
    }
    // Nothing but a store's own files may be there, and a missing one is no fresh start.
    world.state().files = whole.clone();
    world.state().files.insert("notes".to_owned(), Vec::new());
    assert!(
        matches!(world.open(small(LOGGED), NOW), Err(DriverError::UnknownFile(name)) if name == "notes")
    );
    for name in names.iter().filter(|name| *name != "checkpoint") {
        world.state().files = whole.clone();
        world.state().files.remove(name);
        let lost_log = name.ends_with(".log");
        assert_eq!(world.open(small(LOGGED), NOW).is_ok(), lost_log, "{name}");
    }
}

#[test]
fn a_block_that_is_not_the_same_is_never_taken_for_it() {
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    commit(
        &mut driver,
        NOW,
        &system(1),
        &Frame::new(1, 1).delta(NOW, "a", "hits", 1).encode(),
    );
    world.arm(Some(Fault {
        at: 2,
        loss: Loss::Nothing,
        is_crash: false,
    }));
    assert!(driver.flush(NOW).is_err());
    let key = driver.engine().flush_key(0).unwrap().to_owned();
    world
        .state()
        .objects
        .insert(key.clone(), b"another".to_vec());
    assert!(matches!(
        driver.flush(NOW),
        Err(DriverError::Store(StoreError::Conflict))
    ));
    assert_eq!(world.files_ending(".log").len(), 1);
    assert!(driver.read_block(&key).is_err());
    world.state().objects.remove(&key);
    driver.flush(NOW).unwrap();
    // The cache is charged for the block and for the index that a reader decodes from it.
    let block = driver.read_block(&key).unwrap();
    let index = Index::open(&block, block.len() as u64).unwrap();
    assert_eq!(
        driver.cache_used_bytes(),
        (key.len() + block.len()) as u64 + index.decoded_heap_bytes()
    );
    assert!(index.decoded_heap_bytes() > 0);
}

/// The clock of a host that starts can be behind until it's set. What was taken before isn't from the future then.
#[test]
fn a_clock_that_goes_back_loses_nothing() {
    for back_ms in [2 * MINUTE, 2 * HOUR] {
        for has_flushed in [false, true] {
            let world = World::default();
            let mut driver = world.open(small(LOGGED), NOW).unwrap();
            commit(
                &mut driver,
                NOW,
                &system(1),
                &Frame::new(1, 1)
                    .delta(NOW, "a", "hits", 1)
                    .total(NOW, "a", "requests", 5, Some(START))
                    .encode(),
            );
            if has_flushed {
                driver.flush(NOW).unwrap();
            }
            commit(
                &mut driver,
                NOW + SECOND,
                &system(1),
                &Frame::new(1, 2)
                    .delta(NOW + SECOND, "a", "hits", 2)
                    .encode(),
            );
            drop(driver);
            let early = NOW - back_ms;
            let mut driver = world.open(small(LOGGED), early).unwrap();
            commit(
                &mut driver,
                early,
                &system(1),
                &Frame::new(1, 3)
                    .delta(NOW + 2 * SECOND, "a", "hits", 4)
                    .total(NOW + 2 * SECOND, "a", "requests", 9, Some(START))
                    .encode(),
            );
            // It still flushes in time, by how long it was on this clock.
            assert!(!driver.tick(early + 20 * SECOND).unwrap());
            assert!(driver.tick(early + MINUTE).unwrap());
            let stored = world.stored();
            assert_eq!(
                (stored.total("hits"), stored.total("requests")),
                (7, 9),
                "{back_ms} {has_flushed}"
            );
        }
    }
}

/// A checkpoint knows only so many streams, and the last totals of all that were live are in the blocks.
#[test]
fn streams_beyond_what_is_remembered_have_no_spike() {
    let few = StoreConfig {
        max_coverage_bytes: 5000,
        ..small(LOGGED)
    };
    let name = |stream: u64| format!("requests_{stream}");
    let totals = |at_ms: u64, batch: u64, total: u64| {
        (0..30)
            .fold(Frame::new(1, batch), |frame, stream| {
                frame.total(at_ms + stream, "a", &name(stream), total, Some(START))
            })
            .encode()
    };
    for first in [few, small(LOGGED)] {
        for after_ms in [SECOND, 2 * HOUR] {
            let world = World::default();
            let mut driver = world.open(first, NOW).unwrap();
            commit(&mut driver, NOW, &system(1), &totals(NOW, 1, 100));
            driver.flush(NOW).unwrap();
            drop(driver);
            let later = NOW + after_ms;
            let mut driver = world.open(few, later).unwrap();
            assert!(driver.engine().stream_count() < 10);
            commit(&mut driver, later, &system(1), &totals(later, 2, 103));
            commit(
                &mut driver,
                later + SECOND,
                &system(1),
                &totals(later + SECOND, 3, 105),
            );
            driver.flush(later + SECOND).unwrap();
            let stored = world.stored();
            for stream in 0..30 {
                let total = stored.total(&name(stream));
                // After such a time, what grew since can't be told from what had counted before, and never counts twice.
                assert!(
                    if after_ms == SECOND {
                        total == 105
                    } else {
                        (102..=105).contains(&total)
                    },
                    "{stream}: {total}"
                );
            }
        }
    }
}

/// One recovery flush covers the log even when the new window could not hold it.
#[test]
fn a_log_that_is_too_long_for_the_window_is_one_flush() {
    let world = World::default();
    let mut driver = world
        .open(
            StoreConfig {
                // Keep room for the long unsealed series in the 4 MiB test ring.
                max_push_tenants: 1,
                max_points_per_series: 20_000,
                ..small(LOGGED)
            },
            NOW,
        )
        .unwrap();
    for batch in 0..10 {
        let frame = (0..1000).fold(Frame::new(1, batch + 1), |frame, point| {
            frame.delta(NOW + batch * 1000 + point, "a", "hits", 1)
        });
        commit(&mut driver, NOW + batch * 1000, &system(1), &frame.encode());
    }
    assert_eq!(driver.engine().flushed(), 0);
    drop(driver);
    let mut driver = world.open(small(LOGGED), NOW + 10 * SECOND).unwrap();
    assert_eq!(driver.engine().flushed(), 1);
    driver.flush(NOW + 10 * SECOND).unwrap();
    assert_eq!(world.stored().total("hits"), 10_000);
}

#[test]
fn a_store_without_a_log_needs_a_second_collector() {
    let world = World::default();
    let config = small(DurabilityMode::HaMicroBlockOnly {
        ha_confirmed: false,
    });
    assert!(matches!(
        world.open(config, NOW),
        Err(DriverError::Store(StoreError::UnconfirmedHa))
    ));
}

fn histogram_batch(batch: u64, from_ms: u64, samples: u64) -> Vec<u8> {
    let real = |value: f64| wire::Finite::new(value).unwrap();
    let wide = || {
        let mut histogram = wire::ExpHistogram::new(
            wire::Scale::new(3).unwrap(),
            wire::BucketLimit::new(160).unwrap(),
        );
        for bucket in 0..150 {
            histogram
                .observe(real(1.0 + bucket as f64 / 10.0), 1)
                .unwrap();
        }
        wire::SampleValue::Histogram(histogram)
    };
    let kind = wire::SeriesKind::DeltaHistogram { window_ms: 1000 };
    let mut frame = Frame::new(1, batch);
    for at in 0..samples {
        frame = frame.sample(from_ms + at, "a", "latency", &[], kind, None, wide());
    }
    frame.encode()
}

fn tight_ring() -> StoreConfig {
    let mut config = small(LOGGED);
    // The least that a window of this shape takes, and a few histograms.
    config.max_ring_bytes = (0..64)
        .map(|step| step << 18)
        .find(|bytes| {
            let config = StoreConfig {
                max_ring_bytes: *bytes,
                ..config
            };
            Engine::new(config, 1, 2, NOW).is_ok()
        })
        .unwrap();
    config
}

/// The window charges a Delta histogram for its buckets. History has to come through even if no more of them fit.
#[test]
fn history_needs_no_room_in_the_window() {
    let world = World::default();
    let config = tight_ring();
    let mut driver = world.open(config, NOW).unwrap();
    let source = system(1);
    // Keep sending through the first pressure flush. The same live frame
    // used to be retried forever once the ring no longer had free bytes.
    let mut live = 0;
    for id in 1..=100 {
        commit(&mut driver, NOW, &source, &histogram_batch(id, NOW, 8));
        live += 8;
        if driver.engine().flushed() > 0 {
            break;
        }
    }
    assert!(driver.engine().flushed() > 0);
    let old = histogram_batch(1000, LONG_AGO, 500);
    commit(&mut driver, NOW, &source, &old);
    driver.flush(NOW).unwrap();
    let stored = world.stored();
    let counted = |is_old: bool| {
        let chunks = stored.of("latency");
        let counts = chunks.flat_map(|chunk| chunk.times.iter().zip(&chunk.counts));
        counts
            .filter(|(at, _)| (**at < NOW - HOUR / 2) == is_old)
            .map(|(_, count)| count)
            .sum::<u64>()
    };
    assert_eq!((counted(true), counted(false)), (500 * 150, live * 150));
}

/// A fifth point must grow this series past the available bytes while all
/// four slots are pinned. Another series might still fit.
#[test]
fn mixed_history_and_live_capacity_is_atomic() {
    let mut engine = Engine::new(recovery::bounded(512), 1, 2, NOW).unwrap();
    let source = system(1);
    let mut full = Envelope::new(&source).unwrap();
    let mut frame = Frame::new(1, 1);
    for at in 1..=4 {
        frame = frame.delta(NOW + at, "a", "live", at);
    }
    full.push_frame(&frame.encode()).unwrap();
    engine.apply(NOW, &full).unwrap();
    assert!(!engine.needs_flush(NOW));

    let mut mixed = Envelope::new(&source).unwrap();
    mixed
        .push_frame(
            &Frame::new(1, 2)
                .delta(LONG_AGO, "a", "history", 7)
                .delta(NOW + 5, "a", "live", 5)
                .encode(),
        )
        .unwrap();
    mixed.set_request(42, NOW + MINUTE);
    assert_eq!(engine.prepare(NOW, &mixed), Err(StoreError::Backpressure));
    assert!(engine.needs_flush(NOW));
    assert!(!engine.has_unread(), "refusal left history staged");
    assert_eq!(engine.logged(), 1);
    let mut blocks = append::blocks(&mut engine);
    assert_eq!(Stored::read(&blocks).total("history"), 0);

    // Neither the batch ID nor the request digest was consumed on refusal.
    engine.apply(NOW + SECOND, &mixed).unwrap();
    assert_eq!(
        engine.prepare(NOW + SECOND, &mixed),
        Err(StoreError::Duplicate)
    );
    blocks.extend(append::blocks(&mut engine));
    let stored = Stored::read(&blocks);
    assert_eq!(stored.total("history"), 7);
    assert_eq!(stored.total("live"), 15);
}

#[test]
fn mixed_summary_matches_the_published_blocks() {
    let mut config = small(LOGGED);
    config.max_series_per_scope = 1;
    let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
    let mut mixed = Envelope::new(&system(1)).unwrap();
    // The first frame establishes both the ordered series and the two event IDs.
    // The second frame must count only its own slice of the write trace.
    mixed
        .push_frame(
            &Frame::new(1, 1)
                .gauge(NOW, "a", "load", 9)
                .event(1, LONG_AGO, "a", "joined")
                .event(2, NOW, "a", "joined")
                .encode(),
        )
        .unwrap();
    mixed
        .push_frame(
            &Frame::new(1, 2)
                .delta(LONG_AGO, "a", "history", 7)
                .gauge(NOW - 1, "a", "load", 4)
                .gauge(NOW, "a", "other", 8)
                .event(1, LONG_AGO, "a", "joined")
                .event(2, NOW, "a", "joined")
                .event(3, LONG_AGO + 1, "a", "joined")
                .event(4, NOW + 1, "a", "joined")
                .event(5, NOW + HOUR, "a", "joined")
                .encode(),
        )
        .unwrap();
    engine.prepare(NOW, &mixed).unwrap();
    let summary = engine.commit_append().unwrap();
    let stored = Stored::read(&append::blocks(&mut engine));
    assert_eq!(stored.total("history"), 7);
    assert_eq!(stored.of("load").next().unwrap().signed, [9]);
    assert_eq!(stored.of("other").count(), 0);
    assert_eq!(
        stored.chunks.iter().map(|c| c.times.len()).sum::<usize>(),
        2
    );
    let mut events: Vec<_> = stored.events.keys().map(|event| event.5).collect();
    events.sort_unstable();
    assert_eq!(events, [1, 2, 3, 4]);
    assert!(stored.events.values().all(|n| *n == 1));
    assert_eq!(
        summary,
        CommitSummary {
            stored: 2,
            folded: 0,
            events_stored: 4,
            dropped_cardinality: 1,
            dropped_late: 1,
            dropped_future: 0,
            dropped_kind: 0,
            dropped_range: 0,
            dropped_bytes: 0,
            unmatched_ends: 0,
            dropped_events_duplicate: 2,
            dropped_events_limit: 1,
        }
    );
}

#[test]
fn history_counts_inputs_once_across_anchor_corrections_and_end_markers() {
    let mut engine = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
    let mut prior = Envelope::new(&system(1)).unwrap();
    prior
        .push_frame(
            &Frame::new(1, 1)
                .total(LONG_AGO + 10, "a", "requests", 10, None)
                .gauge(LONG_AGO, "a", "requests", 1)
                .encode(),
        )
        .unwrap();
    engine.apply(NOW, &prior).unwrap();
    let mut next = Envelope::new(&system(1)).unwrap();
    let mut frame = Frame::new(1, 2)
        .total(LONG_AGO, "a", "requests", 3, None)
        .total(LONG_AGO + 10, "a", "requests", 10, None)
        .total(LONG_AGO + 20, "a", "requests", 11, None);
    for name in ["requests", "unknown"] {
        frame = frame.sample(
            LONG_AGO + 30,
            "a",
            name,
            &[],
            wire::SeriesKind::UntypedEndOfSeries,
            None,
            wire::SampleValue::EndOfSeries,
        );
    }
    next.push_frame(&frame.encode()).unwrap();
    engine.prepare(NOW, &next).unwrap();
    let summary = engine.commit_append().unwrap();
    // Two new snapshots and one end. The correction at the old baseline is
    // derived, the repeated snapshot is covered, and the other end has no match.
    assert_eq!(
        (summary.stored, summary.dropped_late, summary.unmatched_ends),
        (3, 1, 1)
    );
    let stored = Stored::read(&append::blocks(&mut engine));
    assert_eq!(stored.total("requests"), 8);
    assert_eq!(
        stored
            .of("requests")
            .flat_map(|c| &c.ends)
            .copied()
            .collect::<Vec<_>>(),
        [LONG_AGO + 30; 2]
    );
    assert_eq!(stored.of("unknown").count(), 0);
}

#[test]
fn published_blocks_survive_a_missing_checkpoint() {
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    for minute in 0..5 {
        let now_ms = NOW + minute * MINUTE;
        commit(
            &mut driver,
            now_ms,
            &system(1),
            &Frame::new(1, minute + 1)
                .delta(now_ms, "a", "hits", 1)
                .delta(now_ms, "b", "hits", 2)
                .encode(),
        );
        driver.flush(now_ms).unwrap();
    }
    // A restart that finds a flush without its checkpoint puts the same blocks again, and the bucket has them.
    world.state().files.remove("checkpoint");
    drop(driver);
    assert!(world.open(small(LOGGED), NOW + HOUR).is_err());
    let stored = world.stored();
    assert_eq!(stored.total("hits"), 15);
    for chunk in &stored.chunks {
        assert!(chunk.key.starts_with(&format!("{}/raw/", chunk.scope)));
    }
}

#[test]
fn names_of_tenants_never_meet() {
    let long = "x".repeat(210);
    let names = [
        "a",
        "A",
        "a.b",
        "a%2Fb",
        "%root",
        "ü",
        "a\\/b",
        "raw",
        long.as_str(),
    ];
    let mut partitions: Vec<_> = names
        .iter()
        .map(|name| partition(Some(name)).unwrap())
        .collect();
    partitions.push(partition(None).unwrap());
    for name in &partitions {
        assert!(
            name.ends_with('/') && name.len() <= 201 && name.matches('/').count() == 1,
            "{name}"
        );
    }
    for name in ["", ".", "..", "/", "a/"] {
        assert!(
            partition(Some(name)).is_err_and(|error| error == StoreError::Invalid)
                || partition(Some(name)).unwrap().starts_with('%'),
            "{name}"
        );
    }
    assert_eq!(partition(Some("a/b")), Err(StoreError::Unsupported));
    let count = partitions.len();
    partitions.sort();
    partitions.dedup();
    assert_eq!(partitions.len(), count);
}

#[test]
fn conditional_create_distinguishes_conflict_missing_and_outage() {
    let world = World::default();
    let key = "a/raw/block.blk";
    assert!(matches!(world.get(key), Err(ObjectStoreError::NotFound)));
    assert!(world.put_if_absent(key, b"one").unwrap());
    assert!(!world.put_if_absent(key, b"two").unwrap());
    assert_eq!(world.get(key).unwrap(), b"one");
    world.state().reads_left = Some(0);
    assert!(matches!(world.get(key), Err(ObjectStoreError::Io(_))));
}

#[test]
fn native_zstd_round_trip_preserves_exact_raw_length() {
    let raw = b"metrics-store-zstd-page";
    let stored = zstd::compress(raw, 1).expect("zstd compression");
    let decoded = zstd::decompress(&stored, raw.len() as u32).expect("zstd decompression");
    assert_eq!(decoded, raw);
}

/// The length comes from a footer and the page from an object store, so neither may make a reader ask for memory.
#[test]
fn a_page_that_lies_about_its_length_costs_no_memory() {
    use zstd::{compress, decompress};
    const MOST: u32 = 64 << 20;
    let raw = b"metrics-store-zstd-page";
    let len = raw.len() as u32;
    let stored = compress(raw, 1).unwrap();
    let empty = compress(b"", 1).unwrap();
    // A frame that says how long it is, and is more than any page may be.
    let bomb = compress(&vec![0; MOST as usize + 1], 1).unwrap();
    let cases: [(&[u8], u32); 9] = [
        (&stored, 0),
        (&stored, len - 1),
        (&stored, len + 1),
        (&stored, MOST),
        (&stored, u32::MAX),
        (&bomb, MOST + 1),
        (&[], 0),
        (&[], len),
        (b"no frame", len),
    ];
    for (at, (page, raw_len)) in cases.into_iter().enumerate() {
        let (result, refused) =
            alloc::refuse(0, alloc::Refusal::Onward, || decompress(page, raw_len));
        assert_eq!((result, refused), (None, 0), "{at}");
    }
    assert_eq!(decompress(&stored[..stored.len() - 1], len), None);
    assert_eq!(decompress(&empty, 0), Some(Vec::new()));
}

#[test]
fn a_promotion_preserves_every_other_emitters_retry_history() {
    let full = || {
        let mut checkpoint = DedupCheckpoint::new(4, 1, 0).unwrap();
        for emitter in 1..=8 {
            checkpoint.commit(emitter, 1, 1, emitter).unwrap();
        }
        checkpoint
    };
    // The evicted table holds 1..=4. Promote a younger entry.
    alloc::sweep(
        "full promotion",
        full,
        || (),
        |state, ()| state.commit(2, 2, 2, 9),
        |error| *error == StoreError::Allocation,
        |state, _| state.encode().unwrap(),
    );
    let mut checkpoint = full();
    checkpoint.commit(2, 2, 2, 9).unwrap();
    let checkpoint = DedupCheckpoint::decode(&checkpoint.encode().unwrap(), 4, 1).unwrap();
    for emitter in 1..=8 {
        assert_eq!(
            checkpoint.knows(emitter, 1, 1),
            Known::Duplicate,
            "{emitter}"
        );
    }
    assert_eq!(checkpoint.knows(2, 2, 2), Known::Duplicate);
}

#[test]
fn bounded_run_watermarks_evict_to_stale_and_checkpoint_crc_fails_closed() {
    let mut checkpoint = DedupCheckpoint::new(2, 2, 0).unwrap();
    checkpoint.commit(1, 1, 200, 10).unwrap();
    assert_eq!(checkpoint.knows(1, 1, 200), Known::Duplicate);
    checkpoint.commit(2, 1, 4, 20).unwrap();
    checkpoint.commit(3, 1, 4, 30).unwrap();
    assert_eq!(checkpoint.emitter_count(), 2);
    assert_eq!(checkpoint.knows(1, 1, 1), Known::Stale);
    assert_eq!(checkpoint.knows(99, 1, 1), Known::New);
    checkpoint.commit(1, 1, 200, 40).unwrap();
    assert_eq!(checkpoint.knows(1, 1, 200), Known::Duplicate);
    let mut full = DedupCheckpoint::new(2, 2, 0).unwrap();
    full.commit(4, 1, 5, 50).unwrap();
    full.commit(5, 1, 1, 60).unwrap();
    full.commit(6, 1, 1, 70).unwrap();
    full.commit(7, 1, 1, 80).unwrap();
    assert_eq!(full.knows(4, 1, 5), Known::Duplicate);
    full.commit(4, 1, 6, 90).unwrap();
    assert_eq!(full.knows(4, 1, 5), Known::Duplicate);
    let encoded_full = full.encode().unwrap();
    let decoded_full = DedupCheckpoint::decode(&encoded_full, 2, 2).unwrap();
    assert_eq!(decoded_full.knows(4, 1, 5), Known::Duplicate);
    checkpoint.remember_request(77, 100).unwrap();
    assert!(checkpoint.request_known(77, 99));
    checkpoint.tick(100);
    assert!(!checkpoint.request_known(77, 99));
    let encoded = checkpoint.encode().unwrap();
    let restored = DedupCheckpoint::decode(&encoded, 2, 2).unwrap();
    assert_eq!(restored.knows(3, 1, 4), Known::Duplicate);
    let mut corrupt = encoded.clone();
    let last = corrupt.len() - 1;
    corrupt[last] ^= 1;
    assert!(matches!(
        alloc::bounded(corrupt.len(), 0, || DedupCheckpoint::decode(&corrupt, 2, 2)),
        Err(StoreError::Corrupt)
    ));
}

#[test]
fn hostile_checkpoints_are_bounded() {
    // Each entry sits in a list by key and one by age, whose slots take 112 bytes, or 224 with an emitter.
    // A request of 24 bytes costs the most: while its second list doubles, five slots are held for each.
    // Each of the six lists starts with four slots.
    const CHECKPOINT_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
        per_byte: (5 * 112usize).div_ceil(24),
        fixed: 4 * (2 * (224 + 112) + 2 * 112),
    };
    let config = StoreConfig::new(LOGGED);
    let limits = (config.max_emitters as usize, config.max_requests as usize);
    let mut checkpoint = DedupCheckpoint::new(limits.0, limits.1, 0).unwrap();
    checkpoint.commit(1, 1, 200, 10).unwrap();
    checkpoint.remember_request(77, 100).unwrap();
    let encoded = checkpoint.encode().unwrap();
    let record = record_at(&encoded, 0).unwrap().unwrap();
    let payload = &encoded[record.start..record.end];
    let read = |data: &[u8]| {
        // Repair the framing so damaged counts and truncated lists reach the reader.
        let bytes = reframe(data);
        let result = CHECKPOINT_HEAP.check(bytes.len(), || {
            DedupCheckpoint::decode(&bytes, limits.0, limits.1)
        });
        match &result {
            Ok(checkpoint) => assert_eq!(checkpoint.encode().unwrap(), bytes),
            Err(error) => assert_ne!(*error, StoreError::Allocation),
        }
        result.is_ok()
    };
    assert!(read(payload));
    // One entry past a doubling leaves the most slots spare.
    for (emitters, requests) in [(0, 1025), (513, 0), (513, 1025)] {
        let mut dense = DedupCheckpoint::new(limits.0, limits.1, 0).unwrap();
        for at in 1..=emitters {
            dense.commit(at, 1, 200, 10).unwrap();
        }
        for at in 1..=requests {
            dense.remember_request(at, 100).unwrap();
        }
        let bytes = dense.encode().unwrap();
        let record = record_at(&bytes, 0).unwrap().unwrap();
        assert!(read(&bytes[record.start..record.end]));
    }
    fuzz::cases("checkpoint", 3000, |rng| {
        read(&fuzz::mutate(rng, payload));
    });
}

fn reframe(payload: &[u8]) -> Vec<u8> {
    let len = payload.len() as u32;
    let mut bytes = len.to_le_bytes().to_vec();
    bytes.extend((!len).to_le_bytes());
    bytes.extend_from_slice(payload);
    bytes.extend(metrics_block::crc32c(payload).to_le_bytes());
    bytes
}

fn encoded_source(labels: u32) -> Vec<u8> {
    // Write ordered pairs directly so the fixture can exceed the encoder's label limit.
    let mut bytes = system(7);
    bytes[10..14].copy_from_slice(&labels.to_le_bytes());
    for at in 0..labels {
        let key = format!("k{at:04}");
        for text in [key.as_str(), "v"] {
            bytes.extend((text.len() as u32).to_le_bytes());
            bytes.extend_from_slice(text.as_bytes());
        }
    }
    bytes
}

#[test]
fn hostile_store_decoders_are_bounded() {
    const FLUSH_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
        per_byte: 8,
        fixed: 4096,
    };
    const RESTORE_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
        per_byte: 24,
        fixed: 4096,
    };
    const SOURCE_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
        per_byte: 18,
        fixed: 4096,
    };

    let config = small(LOGGED);
    let source_bytes = source(
        7,
        Some("tenant"),
        PrincipalRole::Tenant,
        &[
            ("node", "edge-0001"),
            ("region", "us-east-1"),
            ("zone", "us-east-1a"),
            ("rack", "r01"),
            ("role", "collector"),
            ("version", "2027.01"),
            ("build", "abcdef0123456789"),
            ("cluster", "metrics"),
        ],
    );
    let frame = Frame::new(1, 1)
        .total(NOW - SECOND, "tenant/a", "requests", 5, Some(NOW - SECOND))
        .delta(NOW, "tenant/a", "hits", 2)
        .shape(NOW, "tenant/a", "latency", 3)
        .encode();
    let mut envelope = Envelope::new(&source_bytes).unwrap();
    envelope.push_frame(&frame).unwrap();
    envelope.set_request(77, NOW + MINUTE);
    let dense_source = encoded_source(64);
    let hostile_source = encoded_source(1025);

    // Build one dense checkpoint and flush file. The decoder calls below start with a fresh, already allocated engine.
    let mut checkpoint_config = config;
    checkpoint_config.max_requests = 2048;
    let mut fixture = Engine::new(checkpoint_config, 1, 2, NOW).unwrap();
    for at in 0..1025u64 {
        let frame = if at == 0 {
            Frame::new(1, at + 1)
                .total(NOW - SECOND, "tenant/a", "requests", 5, Some(NOW - SECOND))
                .encode()
        } else {
            Frame::new(1, at + 1)
                .delta(NOW + at, "tenant/a", "hits", 2)
                .encode()
        };
        let mut one = Envelope::new(&source_bytes).unwrap();
        one.push_frame(&frame).unwrap();
        one.set_request(at as u128 + 1, NOW + MINUTE);
        fixture.admit(NOW + at, &one).unwrap();
        fixture.apply(NOW + at, &one).unwrap();
    }
    fixture.seal(NOW).unwrap();
    let checkpoint = fixture.flush_checkpoint().unwrap().to_vec();
    while let Some(page) = fixture.page() {
        fixture.supply(page.to_vec()).unwrap();
    }
    fixture.close().unwrap();

    let mut flush_fixture = Engine::new(config, 7, 8, NOW).unwrap();
    for at in 0..16u64 {
        let name = format!("metric-{at}");
        let histogram = format!("histogram-{at}");
        let frame = Frame::new(2, at + 1)
            .delta(NOW + at, "tenant/a", &name, 2)
            .shape(NOW + at, "tenant/a", &histogram, 3)
            .encode();
        let mut one = Envelope::new(&source_bytes).unwrap();
        one.push_frame(&frame).unwrap();
        flush_fixture.admit(NOW + at, &one).unwrap();
        flush_fixture.apply(NOW + at, &one).unwrap();
    }
    flush_fixture.seal(NOW).unwrap();
    while let Some(page) = flush_fixture.page() {
        flush_fixture.supply(page.to_vec()).unwrap();
    }
    flush_fixture.close().unwrap();
    let flush = flush_fixture.flush_file().unwrap().to_vec();

    let mut coverage_fixture = Engine::new(checkpoint_config, 9, 10, NOW).unwrap();
    let mut coverage_batch = wire::Batch::new(wire::RunId::new(3).unwrap(), 1);
    for at in 0..32 {
        let name = format!("counter-{at}");
        let sample = wire::MetricSample::new_typed(
            NOW,
            "tenant/a",
            &name,
            wire::Labels::empty(),
            wire::SeriesKind::CumulativeCounterInt,
            Some(NOW - SECOND),
            wire::SampleValue::Counter(wire::CounterValue::Integer(at + 1)),
        )
        .unwrap();
        coverage_batch.push_sample(sample).unwrap();
    }
    let mut histogram = wire::ExpHistogram::new(
        wire::Scale::new(3).unwrap(),
        wire::BucketLimit::new(160).unwrap(),
    );
    histogram
        .observe(wire::Finite::new(1.5).unwrap(), 3)
        .unwrap();
    let sample = wire::MetricSample::new_typed(
        NOW,
        "tenant/a",
        "cumulative-histogram",
        wire::Labels::empty(),
        wire::SeriesKind::CumulativeHistogram,
        Some(NOW - SECOND),
        wire::SampleValue::Histogram(histogram),
    )
    .unwrap();
    coverage_batch.push_sample(sample).unwrap();
    let mut coverage_envelope = Envelope::new(&source_bytes).unwrap();
    coverage_envelope
        .push_frame(&coverage_batch.encode().unwrap())
        .unwrap();
    coverage_envelope.set_request(88, NOW + MINUTE);
    coverage_fixture.admit(NOW, &coverage_envelope).unwrap();
    coverage_fixture.apply(NOW, &coverage_envelope).unwrap();
    coverage_fixture.seal(NOW).unwrap();
    let coverage_checkpoint = coverage_fixture.flush_checkpoint().unwrap().to_vec();

    let payload = |bytes: &[u8]| {
        let record = record_at(bytes, 0).unwrap().unwrap();
        bytes[record.start..record.end].to_vec()
    };
    let flush_payload = payload(&flush);
    let checkpoint_payload = payload(&checkpoint);
    let coverage_payload = payload(&coverage_checkpoint);

    let read_flush = |data: &[u8]| {
        let bytes = reframe(data);
        let result = FLUSH_HEAP.check(bytes.len(), || FlushFile::decode(&bytes));
        if let Err(error) = &result {
            assert_ne!(*error, StoreError::Allocation);
        }
        result.is_ok()
    };
    assert!(read_flush(&flush_payload));
    fuzz::cases("flush decoder", 3000, |rng| {
        read_flush(&fuzz::mutate(rng, &flush_payload));
    });

    let read_restore = |data: &[u8]| {
        let bytes = reframe(data);
        let mut engine = Engine::new(checkpoint_config, 3, 4, NOW).unwrap();
        let result = RESTORE_HEAP.check(bytes.len(), || engine.restore(&bytes));
        if let Err(error) = &result {
            assert_ne!(*error, StoreError::Allocation);
        }
        result.is_ok()
    };
    assert!(read_restore(&checkpoint_payload));
    assert!(read_restore(&coverage_payload));
    fuzz::cases("engine restore", 300, |rng| {
        read_restore(&fuzz::mutate(rng, &checkpoint_payload));
        read_restore(&fuzz::mutate(rng, &coverage_payload));
    });

    let mut marker_batch = wire::Batch::new(wire::RunId::new(9).unwrap(), 1);
    for at in 0..1024 {
        let sample = wire::MetricSample::new_typed(
            NOW + at as u64,
            "tenant/a",
            "ended",
            wire::Labels::empty(),
            wire::SeriesKind::DeltaHistogram { window_ms: 1 },
            None,
            wire::SampleValue::EndOfSeries,
        )
        .unwrap();
        marker_batch.push_sample(sample).unwrap();
    }
    let mut marker_envelope = Envelope::new(&source_bytes).unwrap();
    marker_envelope
        .push_frame(&marker_batch.encode().unwrap())
        .unwrap();
    let mut replay_envelope = Envelope::new(&source_bytes).unwrap();
    replay_envelope.push_frame(&frame).unwrap();
    replay_envelope.set_request(77, NOW + MINUTE);
    let mut replay_config = small(LOGGED);
    replay_config.max_series = 2048;
    replay_config.max_series_per_scope = 2048;
    replay_config.max_children_per_prefix = 2048;
    let record_payload = |envelope: &Envelope| {
        let mut engine = Engine::new(replay_config, 5, 6, NOW).unwrap();
        let encoded = engine.prepare(NOW, envelope).unwrap();
        engine.commit_append().unwrap();
        let record = record_at(&encoded, 0).unwrap().unwrap();
        encoded[record.start..record.end].to_vec()
    };
    let marker_payload = record_payload(&marker_envelope);
    let replay_payload = record_payload(&replay_envelope);
    let read_replay = |data: &[u8], now| recovery::read_checked(replay_config, now, data).is_ok();
    assert!(read_replay(&marker_payload, NOW));
    assert!(read_replay(&marker_payload, NOW + HOUR));
    assert!(read_replay(&replay_payload, NOW));
    fuzz::cases("engine replay", 300, |rng| {
        read_replay(&fuzz::mutate(rng, &marker_payload), NOW);
        read_replay(&fuzz::mutate(rng, &replay_payload), NOW);
    });

    let read_source = |data: &[u8]| {
        let result = SOURCE_HEAP.check(data.len(), || FrameSource::decode(data));
        if let Err(error) = &result {
            assert_ne!(*error, StoreError::Allocation);
        }
        result.map(|_| ())
    };
    assert_eq!(read_source(&source_bytes), Ok(()));
    assert_eq!(read_source(&dense_source), Ok(()));
    assert_eq!(read_source(&hostile_source), Err(StoreError::Limit));
    fuzz::cases("frame source decoder", 3000, |rng| {
        let _ = read_source(&fuzz::mutate(rng, &source_bytes));
        let _ = read_source(&fuzz::mutate(rng, &dense_source));
        let _ = read_source(&fuzz::mutate(rng, &hostile_source));
    });
}

#[test]
fn oom_injection_refuses_without_publishing_a_partial_object() {
    let mut store = MockStore::new().unwrap();
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        let (result, refused) = alloc::refuse(0, refusal, || {
            store.put_if_absent("tenant/a/raw/oom", b"bytes")
        });
        assert!(refused > 0);
        assert!(matches!(result, Err(StoreError::Allocation)));
        assert_eq!(store.len(), 0);
    }
}

#[test]
fn a_restart_only_charges_the_fresh_part_of_an_envelope() {
    // A batch stored by a larger ring cannot fit in the smaller ring after a restart.
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    let source = system(1);
    let duplicate = histogram_batch(1, NOW - 500, 500);
    let fresh = Frame::new(1, 2).delta(NOW, "a", "hits", 7).encode();
    commit(&mut driver, NOW, &source, &duplicate);
    driver.flush(NOW).unwrap();
    drop(driver);
    let config = tight_ring();
    let mut empty = World::default().open(config, NOW).unwrap();
    assert_eq!(
        empty.append(NOW, &source, &duplicate),
        AppendOutcome::Refused(StoreError::Limit)
    );
    let mut driver = world.open(config, NOW).unwrap();
    let frames = [duplicate.as_slice(), fresh.as_slice()];
    assert_eq!(
        driver.append_all(NOW, &source, &frames, None),
        AppendOutcome::Committed
    );
    assert_eq!(
        driver.append_all(NOW, &source, &frames, None),
        AppendOutcome::Duplicate
    );
    driver.flush(NOW).unwrap();
    let stored = world.stored();
    assert_eq!(stored.total("hits"), 7);
    assert_eq!(stored.total("latency"), 500 * 150);
}

#[test]
fn rotating_runs_cannot_revive_a_retry_in_the_same_envelope() {
    for replay in [false, true] {
        let world = World::default();
        let mut driver = world.open(small(LOGGED), NOW).unwrap();
        let source = system(1);
        let frame = |run| Frame::new(run, 1).delta(NOW, "a", "hits", 1).encode();
        let first = frame(1);
        commit(&mut driver, NOW, &source, &first);
        commit(&mut driver, NOW, &source, &frame(2));
        driver.flush(NOW).unwrap();
        drop(driver);
        let mut driver = world.open(small(LOGGED), NOW).unwrap();
        assert_eq!(
            driver.append_all(NOW, &source, &[&frame(3), &first], None),
            AppendOutcome::Committed
        );
        if replay {
            drop(driver);
            driver = world.open(small(LOGGED), NOW).unwrap();
        }
        driver.flush(NOW).unwrap();
        assert_eq!(world.stored().total("hits"), 3, "replay={replay}");
    }
}

/// After advancing, even an append and flush from an earlier host reading use the ring's cutoff.
#[test]
fn a_delayed_reading_cannot_reopen_the_live_window() {
    let world = World::default();
    let mut config = small(LOGGED);
    config.max_requests = 1;
    config.max_series_per_scope = 1;
    let mut driver = world.open(config, NOW).unwrap();
    let advanced = NOW + 2 * SECOND;
    let old = Frame::new(1, 1)
        .delta(NOW, "old", "first", 1)
        .delta(NOW, "old", "overflow", 1)
        .encode();
    assert_eq!(
        driver.append_all(NOW, &system(1), &[&old], Some((7, advanced))),
        AppendOutcome::Committed
    );
    driver.advance_clock(advanced);
    driver.advance_clock(NOW);
    // The digest has expired and its slot can be reused. Only the advanced cutoff puts hits in history.
    let between = NOW - config.window_ms + SECOND;
    let fresh = Frame::new(1, 2)
        .delta(between, "b", "hits", 7)
        .delta(NOW, "a", "first", 1)
        .encode();
    assert_eq!(
        driver.append_all(NOW, &system(1), &[&fresh], Some((7, advanced + SECOND))),
        AppendOutcome::Committed
    );
    driver.flush(NOW).unwrap();
    let files = world.files_ending(".flush");
    assert_eq!(files.len(), 1);
    let flush = FlushFile::decode(&world.state().files[&files[0]]).unwrap();
    assert_eq!(flush.sealed_ms(), advanced);
    let stored = world.stored();
    assert_eq!(stored.total("hits"), 7);
    assert_eq!(stored.of("hits").next().unwrap().times, [between]);
    assert!(stored.quality.iter().any(|(_, scope, _)| scope == "old"));
    assert!(!stored.quality.iter().any(|(_, scope, _)| scope == "a"));

    // The previous drop predates the mark, but a new one at the flush millisecond still counts.
    let next = Frame::new(1, 3)
        .delta(advanced, "old", "first", 1)
        .delta(advanced, "a", "overflow", 1)
        .encode();
    commit(&mut driver, NOW, &system(1), &next);
    driver.flush(NOW).unwrap();
    let after = world.stored();
    assert_eq!(after.total("hits"), 7);
    assert!(after.quality.iter().any(|(_, scope, _)| scope == "a"));
    assert_eq!(
        after
            .quality
            .iter()
            .filter(|(_, scope, _)| scope == "old")
            .count(),
        stored
            .quality
            .iter()
            .filter(|(_, scope, _)| scope == "old")
            .count()
    );
}

#[test]
fn a_mark_at_the_flush_clock_counts_even_after_restart() {
    let world = World::default();
    let mut config = small(LOGGED);
    config.max_series_per_scope = 1;
    let mut driver = world.open(config, NOW).unwrap();
    let later = NOW + HOUR;
    driver.advance_clock(later);
    commit(
        &mut driver,
        later,
        &system(1),
        &Frame::new(1, 1).delta(later, "a", "x", 1).encode(),
    );
    driver.flush(later).unwrap();
    drop(driver);
    let mut driver = world.open(config, NOW).unwrap();
    commit(
        &mut driver,
        later,
        &system(1),
        &Frame::new(1, 2).delta(later, "a", "x", 1).encode(),
    );
    driver.flush(later).unwrap();
    // Overflow after the second flush in the very same millisecond.
    commit(
        &mut driver,
        later,
        &system(1),
        &Frame::new(1, 3).delta(later, "a", "y", 1).encode(),
    );
    driver.flush(later).unwrap();
    assert!(
        world
            .stored()
            .quality
            .iter()
            .any(|(_, scope, bits)| scope == "a" && *bits != 0)
    );
}

#[test]
fn only_a_zero_filled_partial_header_can_end_the_last_segment() {
    let mut engine = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
    let mut envelope = Envelope::new(&system(1)).unwrap();
    envelope
        .push_frame(&Frame::new(1, 1).delta(NOW, "a", "x", 1).encode())
        .unwrap();
    let record = engine.prepare(NOW, &envelope).unwrap();
    for cut in 0..8 {
        let mut log = record.clone();
        log.extend_from_slice(&record[..cut]);
        log.resize(record.len() * 2, 0);
        assert_eq!(scan_segment(&log, true), Ok(record.len()));
        assert_eq!(scan_segment(&log, false), Err(StoreError::Corrupt));
        *log.last_mut().unwrap() = 1;
        assert_eq!(scan_segment(&log, true), Err(StoreError::Corrupt));
    }
    let mut bad = record.clone();
    bad[4] ^= 1;
    bad[5..].fill(0);
    assert_eq!(scan_segment(&bad, true), Err(StoreError::Corrupt));
    // Even on the very last record, do not excuse damage to a complete checksum.
    let mut bad = record;
    *bad.last_mut().unwrap() ^= 1;
    assert_eq!(scan_segment(&bad, true), Err(StoreError::Corrupt));
}

#[test]
fn indexed_requests_keep_wire_order_and_expire_in_deadline_order() {
    const N: usize = 10_000;
    let mut checkpoint = DedupCheckpoint::new(1, N, 17).unwrap();
    let mut rng = fuzz::Rng::new(13);
    let mut requests = Vec::new();
    for serial in 0..N {
        let digest = ((rng.next() as u128) << 64) | serial as u128;
        let expires = rng.below(1000) + 1;
        assert!(checkpoint.has_request_room(0));
        checkpoint.tick(0);
        checkpoint.remember_request(digest, expires).unwrap();
        requests.push((digest, expires));
    }
    assert_eq!(
        checkpoint.remember_request(0, 1),
        Err(StoreError::Backpressure)
    );
    for (digest, expires) in requests.iter_mut().step_by(3) {
        checkpoint.remember_request(*digest, 2000).unwrap();
        checkpoint.remember_request(*digest, 1).unwrap();
        *expires = 2000;
    }
    assert!(!checkpoint.has_request_room(0));
    assert!(checkpoint.has_request_room(1000));
    let bytes = checkpoint.encode().unwrap();
    let mut checkpoint = DedupCheckpoint::decode(&bytes, 1, N).unwrap();
    assert_eq!(checkpoint.encode().unwrap(), bytes);
    let ((), refused) = alloc::refuse(0, alloc::Refusal::Onward, || {
        for (digest, expires) in &requests {
            assert!(checkpoint.request_known(*digest, expires - 1));
            assert!(!checkpoint.request_known(*digest, *expires));
        }
        checkpoint.tick(1000);
    });
    assert_eq!(refused, 0);
    requests.retain(|(_, expires)| *expires > 1000);
    checkpoint.remember_request(0, 1111).unwrap();
    requests.push((0, 1111));
    let bytes = checkpoint.encode().unwrap();
    // Version-one payload: watermark, two empty emitter lists, then requests in insertion order.
    let mut payload = 17u64.to_le_bytes().to_vec();
    payload.extend(0u64.to_le_bytes());
    payload.extend((requests.len() as u32).to_le_bytes());
    for (digest, expires) in requests {
        payload.extend(digest.to_le_bytes());
        payload.extend(expires.to_le_bytes());
    }
    assert_eq!(&bytes[8..bytes.len() - 4], payload);
}

#[test]
fn refused_index_growth_cannot_forget_an_acknowledgement() {
    for emitters in [false, true] {
        alloc::sweep(
            "durable indexes",
            || {
                let mut state = DedupCheckpoint::new(1, 1, 17).unwrap();
                state.commit(1, 1, 1, 2).unwrap();
                state
            },
            || (),
            |state, ()| {
                if emitters {
                    state.commit(2, 2, 1, 1)
                } else {
                    state.remember_request(1, 1)
                }
            },
            |error| *error == StoreError::Allocation,
            |state, _| state.encode().unwrap(),
        );
    }
}

#[test]
fn cache_matches_a_byte_bounded_lru_under_replacement_and_churn() {
    let mut cache = BlockCache::new(128).unwrap();
    let mut model = Vec::<(String, Vec<u8>)>::new();
    let charge = |entry: &(String, Vec<u8>)| entry.0.capacity() + entry.1.len();
    let mut rng = fuzz::Rng::new(7);
    for _ in 0..2000 {
        let mut key = String::new();
        key.push_str(&rng.below(48).to_string());
        let old = model.iter().position(|entry| entry.0 == key);
        if rng.one_in(3) {
            let expected = old.map(|at| {
                let entry = model.remove(at);
                let bytes = entry.1.clone();
                model.push(entry);
                bytes
            });
            assert_eq!(cache.get(&key), expected.ok_or(StoreError::NotFound));
        } else {
            let bytes = vec![rng.next() as u8; 1 + rng.below(16) as usize];
            if let Some(at) = old {
                model.remove(at);
            }
            while model.iter().map(charge).sum::<usize>() + key.capacity() + bytes.len() > 128 {
                model.remove(0);
            }
            assert!(cache.insert(&key, &bytes, 0).unwrap());
            model.push((key, bytes));
        }
        assert_eq!(cache.len(), model.len());
        assert_eq!(
            cache.used_bytes(),
            model.iter().map(charge).sum::<usize>() as u64
        );
        assert!(cache.used_bytes() <= 128);
    }
    assert!(!cache.insert("oversize", b"x", 128).unwrap());
    assert!(cache.insert("all-room", b"x", 119).unwrap());
    assert_eq!((cache.len(), cache.used_bytes()), (1, 128));
    let mut cache = BlockCache::new(u64::MAX).unwrap();
    cache.insert("old-name", b"x", u64::MAX - 9).unwrap();
    cache.insert("new-name", b"y", 0).unwrap();
    assert_eq!((cache.len(), cache.used_bytes()), (1, 9));
    assert_eq!(cache.get("old-name"), Err(StoreError::NotFound));
}

#[test]
fn cached_directories_survive_hits_without_allocating_and_oom_preserves_lru() {
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    commit(
        &mut driver,
        NOW,
        &system(1),
        &Frame::new(1, 1).delta(NOW, "a", "hits", 5).encode(),
    );
    driver.flush(NOW).unwrap();
    let block = world.state().objects.values().next().unwrap().clone();
    let index = metrics_block::Index::open(&block, block.len() as u64).unwrap();
    let charge = 8 + block.len() as u64 + index.decoded_heap_bytes();
    let mut cache = BlockCache::new(charge).unwrap();
    assert!(cache.insert_block("cached-a", &block).unwrap());
    assert_eq!(cache.used_bytes(), charge);
    let ((), refused) = alloc::refuse(0, alloc::Refusal::Onward, || {
        assert!(cache.has_block("cached-a"));
        for page in 0..index.page_count() {
            assert_eq!(
                cache.page("cached-a", page).unwrap().raw_len,
                index.page(page).unwrap().raw_len
            );
            assert_eq!(cache.stored("cached-a", page).unwrap(), {
                let (start, len) = index.extent(page).unwrap();
                &block[start as usize..start as usize + len as usize]
            });
        }
    });
    assert_eq!(refused, 0);
    for key in ["cached-a", "cached-c"] {
        alloc::sweep(
            "block replacement",
            || {
                let mut cache = BlockCache::new(charge).unwrap();
                cache.insert("cached-a", b"cached-a", 0).unwrap();
                cache.insert("cached-b", b"cached-b", 0).unwrap();
                cache
            },
            || (),
            |cache, ()| cache.insert_block(key, &block),
            |error| *error == StoreError::Allocation,
            |cache, _| {
                (
                    cache.used_bytes(),
                    cache.get("cached-a"),
                    cache.get("cached-b"),
                    cache.get("cached-c"),
                )
            },
        );
    }
}

#[test]
fn listings_and_deletions_keep_whole_path_segments_and_exclusive_cursors() {
    let mut mock = MockStore::new().unwrap();
    let world = World::default();
    for key in ["tenant/a/a", "tenant/a/z", "tenant/ab/y"] {
        mock.put_if_absent(key, b"one").unwrap();
        world.put_if_absent(key, b"one").unwrap();
    }
    for prefix in ["tenant/a", "tenant/a/"] {
        for after in ["tenant/a/a", "tenant/a/m"] {
            assert_eq!(mock.list(prefix, Some(after)).unwrap(), ["tenant/a/z"]);
            assert_eq!(world.list(prefix, Some(after)).unwrap(), ["tenant/a/z"]);
        }
    }
    assert!(mock.delete_prefix("").is_err() && world.delete_prefix("").is_err());
    assert_eq!(mock.delete_prefix("tenant/a").unwrap(), 2);
    assert_eq!(world.delete_prefix("tenant/a").unwrap(), 2);
    assert_eq!(mock.list("", None).unwrap(), ["tenant/ab/y"]);
    assert_eq!(world.list("", None).unwrap(), ["tenant/ab/y"]);
    assert!(world.put_if_absent("tenant/a/a", b"again").unwrap());
    assert_eq!(world.delete_prefix("tenant/a").unwrap(), 1);
}

#[test]
fn cache_overwrite_refusal_preserves_bytes_budget_and_recency() {
    // Each entry takes an eight-byte key and four retained bytes.
    let make = || {
        let mut cache = BlockCache::new(24).unwrap();
        for key in ["cached-a", "cached-b"] {
            assert!(cache.insert(key, b"kept", 0).unwrap());
        }
        cache
    };
    let mut cache = make();
    assert!(!cache.insert("cached-a", b"large", 12).unwrap());
    assert!(!cache.insert(&"x".repeat(24), b"x", 0).unwrap());
    assert_eq!(cache.used_bytes(), 24);
    alloc::sweep(
        "overwrite",
        make,
        || (),
        |cache, ()| cache.insert("cached-a", b"changed", 0),
        |error| *error == StoreError::Allocation,
        |cache, _| {
            (
                cache.used_bytes(),
                cache.get("cached-a"),
                cache.get("cached-b"),
            )
        },
    );
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        let mut cache = make();
        let (result, _) = alloc::refuse(0, refusal, || cache.insert("cached-a", b"changed", 0));
        assert_eq!(result, Err(StoreError::Allocation));
        assert!(cache.insert("cached-c", b"next", 0).unwrap());
        assert_eq!(cache.get("cached-a"), Err(StoreError::NotFound));
        assert_eq!(cache.get("cached-b").unwrap(), b"kept");
    }
}

#[test]
fn conflicting_history_marks_only_the_affected_scope() {
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    let then = NOW - HOUR;
    let frame = Frame::new(1, 1)
        .total(then, "a/bad", "hits", 10, None)
        .total(then, "a/bad", "hits", 11, None)
        .total(then, "a/good", "hits", 20, None)
        .total(then, "a/good", "hits", 20, None)
        .total(then, "b", "hits", 30, None)
        .encode();
    commit(&mut driver, NOW, &system(1), &frame);
    driver.flush(NOW).unwrap();
    let stored = world.stored();
    assert_eq!(stored.chunks.len(), 3);
    let marks: Vec<_> = stored
        .quality
        .iter()
        .map(|(_, scope, bits)| (scope.as_str(), *bits))
        .collect();
    assert_eq!(marks, [("a/bad", 8)]);
}

fn read_hits(selector: Option<ScopeSelector>, predicates: Vec<LabelPredicate>) -> RawScan {
    RawScan::new(
        Grant::root(),
        selector,
        Some("hits".into()),
        predicates,
        1,
        1,
        RawOperator::Increase,
    )
    .unwrap()
}

fn query_work(series: u64) -> [u64; 3] {
    let world = World::default();
    let mut config = small(LOGGED);
    config.max_ring_bytes = 64 << 20;
    config.max_series = 512;
    config.max_series_per_scope = 512;
    config.page_items = 4;
    let mut driver = world.open(config, NOW).unwrap();
    let mut batch = Frame::new(1, 1);
    for i in 0..series {
        batch = batch
            .sample(
                NOW,
                "a/hot",
                "hits",
                &[("id", &i.to_string())],
                wire::SeriesKind::DeltaCounterInt { window_ms: SECOND },
                None,
                integer(i + 1),
            )
            .event(i + 1, NOW, "a/hot", "start");
    }
    if series > 0 {
        commit(&mut driver, NOW, &system(1), &batch.encode());
    }
    let read = |driver: &mut StoreDriver, range, expected| {
        let scan = read_hits(
            Some(ScopeSelector::new(ScopeKind::Exact, "a/hot").unwrap()),
            vec![LabelPredicate {
                key: "id".into(),
                op: PredicateOp::Equal("0".into()),
            }],
        );
        let before = alloc::allocations();
        let frame = driver
            .scan_raw_series(scan, range, CompactConfig::new(), NOW)
            .unwrap();
        let work = alloc::allocations() - before;
        assert_eq!(frame.series_count(), expected);
        if expected == 1 {
            assert_eq!(frame.point_integer(0, 0), Some(1));
        }
        assert_eq!((frame.event_count(), frame.quality_count()), (0, 0));
        work
    };
    let historical = read(
        &mut driver,
        TimeRange::closed(NOW - MINUTE, NOW).unwrap(),
        0,
    );
    let matching = u32::from(series > 0);
    let hot = read(&mut driver, TimeRange::live(NOW), matching);
    driver.flush(NOW).unwrap();
    let cached = read(&mut driver, TimeRange::live(NOW), matching);
    [historical, hot, cached]
}

#[test]
fn historical_and_selective_query_work() {
    let empty = query_work(0);
    let many = query_work(256);
    eprintln!(
        "allocations [historical, ring, cached] empty={empty:?} 256 series and events={many:?}"
    );
    assert_eq!(empty[0], many[0]);
}

/// A writer independent of the store, with a distinct value and id on every chunk.
fn random_raw_block(rng: &mut fuzz::Rng) -> (String, Vec<u8>) {
    use b::OverflowClass::{Exact, OverflowCatchAll, OverflowDetail};
    use metrics_block as b;
    let end = NOW + 100;
    let mut builder = b::BlockBuilder::new(
        b::Meta {
            resolution: b::Resolution::Raw,
            written: Some(b::WriteSpan { first: 1, last: 1 }),
            codec: b::Codec::Raw,
            range: b::TimeRange::closed(NOW, end).unwrap(),
            cursor_spans: vec![b::CursorSpan {
                ring_epoch: 1,
                min_cursor: 1,
                max_cursor: 128,
            }],
            import_batch_hashes: vec![],
            replaces: vec![],
        },
        1 + rng.below(6) as u32,
    );
    builder
        .push_quality(
            Some(b::Scope::parse("a/x").unwrap()),
            b::DataQuality::from_bits(4).unwrap(),
        )
        .unwrap();
    for id in 1..=128 {
        let class = *rng.pick(&[Exact, Exact, Exact, OverflowDetail, OverflowCatchAll]);
        let scope = *rng.pick(&["a", "a/x", "a/x/y", "a/x/y/z", "a/xx"]);
        let mut labels = vec![b::Label {
            key: "id".into(),
            value: id.to_string(),
            is_folded: false,
        }];
        if class != OverflowCatchAll && !rng.one_in(6) {
            labels.push(b::Label {
                key: "zone".into(),
                value: rng.below(3).to_string(),
                is_folded: rng.one_in(7),
            });
        }
        let (kind, starts, values) = if rng.one_in(4) {
            (
                b::SeriesKind::GaugeInt,
                vec![],
                b::Values::Signed(vec![id as i64]),
            )
        } else {
            (
                b::SeriesKind::CounterInt,
                vec![None],
                b::Values::Integers(vec![id]),
            )
        };
        builder
            .push_series(b::Series {
                scope: Some(b::Scope::parse(scope).unwrap()),
                class,
                metric: if rng.one_in(4) { "ignored" } else { "hits" }.into(),
                labels,
                chunk: b::Chunk::new(
                    kind,
                    vec![NOW + rng.below(100)],
                    starts,
                    vec![],
                    values,
                    vec![],
                    None,
                )
                .unwrap(),
            })
            .unwrap();
    }
    let block = builder.build().unwrap().seal().unwrap();
    let key = format!(
        "a/raw/{NOW:019}-{end:019}-{:032x}{:032x}.blk",
        block.hash.high, block.hash.low
    );
    (key, block.bytes)
}

#[test]
fn raw_blocks_read_through_the_driver_with_and_without_cache() {
    let (key, bytes) = random_raw_block(&mut fuzz::Rng::new(42));
    let world = World::default();
    world.state().objects.insert(key, bytes);
    let mut answers = Vec::new();
    for budget in [1, 1 << 20] {
        let mut driver =
            StoreDriver::open_with_backend_seed(world.clone(), small(LOGGED), budget, NOW, 3, 4)
                .unwrap();
        let frame = driver
            .scan_raw_series(
                read_hits(None, vec![]),
                TimeRange::live(NOW),
                CompactConfig::new(),
                NOW,
            )
            .unwrap();
        assert!((driver.cache_used_bytes() > 0) == (budget > 1));
        assert!(frame.series_count() > 0);
        answers.push(
            (0..frame.series_count())
                .map(|i| frame.point_integer(i, 0).unwrap())
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(answers[0], answers[1]);
}

#[test]
fn postings_match_a_full_scan_including_quality_and_requested_pages() {
    use ScopeKind::{Direct, Exact, Overflow, Recursive};
    use metrics_block as b;
    let mut pages = (0, 0);
    fuzz::cases("store postings", 12, |rng| {
        let mut engine = Engine::new(small(LOGGED), 3, 4, NOW).unwrap();
        let (key, bytes) = random_raw_block(rng);
        let index = b::Index::open(&bytes, bytes.len() as u64).unwrap();
        for kind in [Exact, Direct, Recursive, Overflow] {
            let zone = rng.below(4).to_string();
            let from = NOW + rng.below(25);
            let end = NOW + 75 + rng.below(25);
            let mut expected = BTreeMap::new();
            let mut quality = BTreeMap::from([("a/x".to_owned(), 4u8)]);
            let mut requested = std::collections::BTreeSet::new();
            let mut mismatch = false;
            // No postings or reader predicates in the oracle. Inspect every header,
            // including those on pages from which the query will read no values.
            for at in 0..index.chunk_count() {
                let info = index.chunk_info(at).unwrap();
                let scope = index.text(info.scope).unwrap();
                if index.text(info.metric) != Some("hits") || !(from..end).contains(&info.first_ms)
                {
                    continue;
                }
                let overflow = info.class != b::OverflowClass::Exact;
                let selected = match kind {
                    Exact => !overflow && scope == "a/x",
                    Direct => {
                        if overflow {
                            scope == "a/x"
                        } else {
                            scope == "a/x/y"
                        }
                    }
                    Recursive => matches!(scope, "a/x" | "a/x/y" | "a/x/y/z"),
                    Overflow => overflow && scope == "a/x",
                };
                let beside = overflow
                    && (matches!(scope, "a" | "a/x") || (kind == Direct && scope == "a/x/y"));
                if !selected && !beside {
                    continue;
                }
                let label = index.chunk_label(at, 1);
                let unknown = label.is_some_and(|v| v.is_folded)
                    || info.class == b::OverflowClass::OverflowCatchAll;
                if !unknown && label.and_then(|v| index.text(v.value)) != Some(&zone) {
                    continue;
                }
                let gauge = info.kind == b::SeriesKind::GaugeInt;
                let mark = if !selected || unknown {
                    if gauge {
                        continue;
                    }
                    2
                } else if gauge {
                    mismatch = true;
                    16
                } else {
                    let value = index
                        .text(index.chunk_label(at, 0).unwrap().value)
                        .unwrap()
                        .parse::<u64>()
                        .unwrap();
                    expected.insert(value, (scope.to_owned(), info.first_ms));
                    requested.insert(index.place(at).unwrap().0);
                    if !overflow {
                        continue;
                    }
                    1
                };
                *quality.entry(scope.to_owned()).or_default() |= mark;
            }
            let scan = read_hits(
                Some(ScopeSelector::new(kind, "a/x").unwrap()),
                vec![LabelPredicate {
                    key: "zone".into(),
                    op: PredicateOp::Equal(zone),
                }],
            );
            let id = engine
                .open_scan(
                    scan,
                    TimeRange::closed(from, end).unwrap(),
                    CompactConfig::new(),
                    NOW,
                )
                .unwrap();
            engine.offer(id, &key).unwrap();
            engine.offered(id).unwrap();
            engine.add_block(id, &bytes).unwrap();
            let plan = engine.plan_reads(id);
            if expected.is_empty() && mismatch {
                assert_eq!(plan, Err(QueryError::TypeMismatch));
                continue;
            }
            assert_eq!(plan, Ok(true));
            let mut supplied = vec![];
            while let Some(page) = engine.wants_page(id) {
                supplied.push(page.at);
                engine
                    .supply_page(id, index.stored(page.at, &bytes).unwrap())
                    .unwrap();
            }
            assert_eq!(supplied, requested.into_iter().collect::<Vec<_>>());
            pages.0 += supplied.len();
            pages.1 += index.page_count();
            let frame = engine.take_history(id).unwrap();
            let found: BTreeMap<_, _> = (0..frame.series_count())
                .map(|i| {
                    assert_eq!(frame.point_count(i), Some(1));
                    (
                        frame.point_integer(i, 0).unwrap(),
                        (
                            frame.series_scope(i).unwrap().to_owned(),
                            frame.point(i, 0).unwrap().ts_ms,
                        ),
                    )
                })
                .collect();
            let marks: BTreeMap<_, _> = (0..frame.quality_count())
                .map(|i| {
                    (
                        frame.quality_scope(i).unwrap().to_owned(),
                        frame.quality_at(i).unwrap().bits(),
                    )
                })
                .collect();
            assert_eq!(found, expected, "{kind:?}");
            assert_eq!(marks, quality, "{kind:?}");
        }
    });
    eprintln!("supplied {} of {} pages", pages.0, pages.1);
}

#[test]
fn filtered_ring_keeps_scope_loss_from_unselected_histograms() {
    let world = World::default();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    for batch in 1..=2 {
        let mut histogram = wire::ExpHistogram::new(
            wire::Scale::new(3).unwrap(),
            wire::BucketLimit::new(160).unwrap(),
        );
        // Both samples fit separately. Settling one instant overflows the sum.
        histogram
            .observe(wire::Finite::new(1.0e308).unwrap(), 1)
            .unwrap();
        let frame = Frame::new(1, batch)
            .sample(
                NOW,
                "a",
                "duration",
                &[],
                wire::SeriesKind::DeltaHistogram { window_ms: SECOND },
                None,
                wire::SampleValue::Histogram(histogram),
            )
            .delta(NOW, "a", "hits", 1)
            .encode();
        commit(&mut driver, NOW, &system(1), &frame);
    }
    let read = |driver: &mut StoreDriver| {
        let frame = driver
            .scan_raw_series(
                read_hits(None, vec![]),
                TimeRange::live(NOW),
                CompactConfig::new(),
                NOW,
            )
            .unwrap();
        assert_eq!(frame.series_count(), 1);
        assert_eq!(frame.point_integer(0, 0), Some(2));
        (
            frame.quality_scope(0).map(str::to_owned),
            frame.quality_at(0).map(|q| q.bits()),
        )
    };
    let hot = read(&mut driver);
    driver.flush(NOW).unwrap();
    let stored = read(&mut driver);
    assert_eq!(stored, (Some("a".into()), Some(8)));
    assert_eq!(hot, stored);
}

#[test]
fn complete_series_share_a_cut_and_query_limits() {
    assert_eq!(batch_case(408, 6), Ok(true));
    assert_eq!(batch_case(407, 6), Err(QueryError::Limit));
    assert_eq!(batch_case(408, 5), Err(QueryError::Limit));
    let before = alloc::allocations();
    assert_eq!(batch_case(408, 6), Ok(true));
    let count = alloc::allocations() - before;
    for after in 0..count {
        let _step = alloc::Step::new("batch_case", "refused allocation", after);
        alloc::leaks_nothing(|| {
            let (result, refused) =
                alloc::refuse(after, alloc::Refusal::Once, || batch_case(408, 6));
            assert!(refused > 0);
            assert!(result.is_err(), "{after} {result:?}");
        });
    }
}

fn isolated_retry(emitters: bool) {
    for checkpoint in [false, true] {
        let world = World::default();
        let mut config = small(LOGGED);
        if emitters {
            config.max_emitters = 2;
        } else {
            config.max_requests = 2;
        }
        let mut d = world.open(config, NOW).unwrap();
        let send = |d: &mut StoreDriver, now: u64, tenant: &str, n: u64| {
            let id = if tenant == "b" {
                100
            } else if emitters {
                n
            } else {
                1
            };
            let prefix = if n == 2 { "a/api" } else { tenant };
            let frame = Frame::new(1, n)
                .delta(NOW + n, &format!("{tenant}/api"), tenant, n)
                .encode();
            d.append_all(
                now,
                &source(id, Some(prefix), PrincipalRole::Tenant, &[]),
                &[&frame],
                Some((n as u128, NOW + 15 * MINUTE)),
            )
        };
        for n in [1, 2] {
            assert_eq!(send(&mut d, NOW, "a", n), AppendOutcome::Committed);
        }
        if checkpoint {
            d.flush(NOW).unwrap();
        }
        drop(d);
        let mut d = world.open(config, NOW + 1).unwrap();
        let busy = AppendOutcome::Refused(StoreError::Backpressure);
        assert_eq!(send(&mut d, NOW + 1, "a", 3), busy);
        assert_eq!(send(&mut d, NOW + 1, "b", 4), AppendOutcome::Committed);
        assert_eq!(send(&mut d, NOW + 1, "a", 1), AppendOutcome::Duplicate);
        d.flush(NOW + 1).unwrap();
        drop(d);
        let mut d = world.open(config, NOW + 2).unwrap();
        assert_eq!(send(&mut d, NOW + 2, "a", 3), busy);
        assert_eq!(send(&mut d, NOW + 2, "b", 4), AppendOutcome::Duplicate);
        let expiry = NOW
            + if emitters {
                config.window_ms + MINUTE + 1
            } else {
                15 * MINUTE
            };
        d.advance_clock(expiry);
        assert_eq!(send(&mut d, expiry, "a", 3), AppendOutcome::Committed);
        assert_eq!(send(&mut d, expiry, "a", 3), AppendOutcome::Duplicate);
        d.flush(expiry).unwrap();
        assert_eq!(world.stored().total("a"), 6);
        assert_eq!(world.stored().total("b"), 4);
    }
}

#[test]
fn request_slots_survive_replay_and_expire_per_tenant() {
    isolated_retry(false);
}

#[test]
fn emitter_slots_survive_replay_and_expire_per_tenant() {
    isolated_retry(true);
}

#[test]
fn a_full_policy_can_rotate_then_only_the_oldest_idle_owner_retires() {
    let world = World::default();
    let mut config = small(LOGGED);
    config.max_push_tenants = 10;
    let mut d = world.open(config, NOW).unwrap();
    let send = |d: &mut StoreDriver, now, id: u64| {
        let scope = format!("t{id}");
        let frame = Frame::new(1, 1).delta(LONG_AGO, &scope, "hits", 1).encode();
        d.append_all(
            now,
            &source(id, Some(&scope), PrincipalRole::Tenant, &[]),
            &[&frame],
            Some((id as u128, now + 15 * MINUTE)),
        )
    };
    // One complete incoming policy gets a share before any outgoing digest expires.
    for id in 1..=20 {
        assert_eq!(send(&mut d, NOW + id, id), AppendOutcome::Committed);
    }
    let full = AppendOutcome::Refused(StoreError::Backpressure);
    assert_eq!(send(&mut d, NOW + 21, 21), full);
    d.flush(NOW + 21).unwrap();
    let later = NOW + config.window_ms + MINUTE + 100;
    d.advance_clock(later);
    assert_eq!(send(&mut d, later, 21), AppendOutcome::Committed);
    // Sender 2 is also idle, but its watermark still protects this historical Delta.
    assert_eq!(send(&mut d, later, 2), AppendOutcome::Duplicate);
    drop(d);
    let mut larger = config;
    larger.window_ms = HOUR;
    let mut d = world.open(larger, later).unwrap();
    assert_eq!(send(&mut d, later, 2), AppendOutcome::Duplicate);
    assert_eq!(send(&mut d, later, 21), AppendOutcome::Duplicate);
    // Log replay retires exactly owner 1, even with a longer protection window.
    // Its name cannot re-enter until one of the 20 retained slots expires.
    assert_eq!(send(&mut d, later, 1), full);
    assert_eq!(world.stored().total("hits"), 21);
}

#[test]
fn replay_of_an_expired_sender_replacement_uses_the_original_write_decision() {
    let world = World::default();
    let mut config = small(LOGGED);
    config.max_emitters = 1;
    let mut d = world.open(config, NOW).unwrap();
    let send = |d: &mut StoreDriver, now, id: u64| {
        let frame = Frame::new(1, 1).delta(now, "a", "hits", 1).encode();
        d.append_all(
            now,
            &source(id, Some("a"), PrincipalRole::Tenant, &[]),
            &[&frame],
            Some((id as u128, now + 15 * MINUTE)),
        )
    };
    assert_eq!(send(&mut d, NOW, 1), AppendOutcome::Committed);
    d.flush(NOW).unwrap();
    let later = NOW + config.window_ms + MINUTE + 1;
    d.advance_clock(later);
    assert_eq!(send(&mut d, later, 2), AppendOutcome::Committed);
    drop(d);
    config.window_ms = HOUR;
    let mut d = world.open(config, later).unwrap();
    assert_eq!(send(&mut d, later, 2), AppendOutcome::Duplicate);
    assert_eq!(world.stored().total("hits"), 2);
}

#[test]
fn lowering_push_capacity_preserves_checkpoint_and_unsealed_log_retries() {
    for checkpoint_at in [0, 3, 6] {
        let world = World::default();
        let mut config = small(LOGGED);
        config.max_push_tenants = 6;
        let send = |d: &mut StoreDriver, now: u64, tenant: u64, batch: u64| {
            let name = format!("owner{tenant}");
            let frame = Frame::new(1, batch)
                .delta(LONG_AGO, &name, "hits", 1)
                .encode();
            d.append_all(
                now,
                &source(tenant, Some(&name), PrincipalRole::Tenant, &[]),
                &[&frame],
                Some(((tenant * 10 + batch) as u128, now + 15 * MINUTE)),
            )
        };
        let mut d = world.open(config, NOW).unwrap();
        for tenant in 1..=6 {
            assert_eq!(send(&mut d, NOW, tenant, 1), AppendOutcome::Committed);
            if tenant == checkpoint_at {
                d.flush(NOW).unwrap();
            }
        }
        drop(d);
        config.max_push_tenants = 1;
        let mut d = world.open(config, NOW + 1).unwrap();
        for tenant in 1..=6 {
            assert_eq!(send(&mut d, NOW + 1, tenant, 1), AppendOutcome::Duplicate);
        }
        let busy = AppendOutcome::Refused(StoreError::Backpressure);
        assert_eq!(send(&mut d, NOW + 1, 1, 2), busy);
        assert_eq!(send(&mut d, NOW + 1, 7, 1), busy);
        d.flush(NOW + 1).unwrap();
        drop(d);
        let mut d = world.open(config, NOW + 2).unwrap();
        let still_protected = NOW + 15 * MINUTE;
        d.advance_clock(still_protected);
        for tenant in 1..=6 {
            assert_eq!(
                send(&mut d, still_protected, tenant, 1),
                AppendOutcome::Duplicate
            );
        }
        assert_eq!(send(&mut d, still_protected, 7, 1), busy);
        let later = NOW + config.window_ms + MINUTE + 1;
        d.advance_clock(later);
        assert_eq!(send(&mut d, later, 7, 1), AppendOutcome::Committed);
        assert_eq!(send(&mut d, later, 7, 1), AppendOutcome::Duplicate);
        d.flush(later).unwrap();
        assert_eq!(world.stored().total("hits"), 7);
    }
}

#[test]
fn parallel_compaction_matches_sequential_bytes_and_rejects_corruption() {
    let world = World::default();
    let config = small(LOGGED);
    let mut d = world.open(config, NOW).unwrap();
    for b in 0..4u64 {
        let ts = NOW + b * 5_000;
        let frame = Frame::new(1, b + 1)
            .delta(ts, "a/svc", "hits", 10 + b)
            .gauge(ts, "a/svc", "load", (b as i64) * 3 - 5)
            .event(b + 1, ts, "a/z-events", "deploy")
            .encode();
        assert_eq!(
            d.append_all(
                ts,
                &source(1, Some("a"), PrincipalRole::Tenant, &[]),
                &[&frame],
                None
            ),
            AppendOutcome::Committed
        );
        d.flush(ts).unwrap();
    }
    let keys = world.list("a/", None).unwrap();
    assert_eq!(keys.len(), 4);
    let mut objects = BTreeMap::new();
    for key in &keys {
        objects.insert(key.clone(), world.get(key).unwrap());
    }

    let run = |parallel: bool| -> (String, Vec<u8>) {
        let mut cfg = CompactConfig::new();
        cfg.fanout = 2;
        cfg.page_items = 2;
        let mut compactor = Compactor::new(Some("a"), cfg).unwrap();
        compactor.set_parallel(parallel);
        for (key, bytes) in &objects {
            let tail_len = bytes.len().min(65536);
            compactor
                .add_tail(
                    key,
                    &bytes[bytes.len() - tail_len..],
                    bytes.len() as u64,
                    u64::MAX,
                )
                .unwrap();
        }
        let mut job = Rewrite::new();
        let now = Some(NOW + 2 * MINUTE);
        let mut verified = false;
        loop {
            match job.next(&mut compactor, now).unwrap() {
                Action::Plan => {
                    verified = false;
                }
                Action::Read => {
                    if parallel && !verified {
                        verified = true;
                        let mut tasks = Vec::new();
                        for i in 0..compactor.primary_count() {
                            let at = compactor.primary_at(i).unwrap();
                            let key = compactor.key(at).unwrap();
                            tasks.push(compactor.verify_task(at, objects[key].clone()).unwrap());
                        }
                        let results: Vec<_> = std::thread::scope(|s| {
                            let handles: Vec<_> = tasks
                                .into_iter()
                                .map(|t| s.spawn(move || t.verify().unwrap()))
                                .collect();
                            handles.into_iter().map(|h| h.join().unwrap()).collect()
                        });
                        for v in results {
                            job.accept_verified(&mut compactor, v).unwrap();
                        }
                    }
                    if parallel {
                        let series = compactor.take_series(16).unwrap();
                        if !series.is_empty() {
                            let done: Vec<_> = std::thread::scope(|s| {
                                let handles: Vec<_> = series
                                    .into_iter()
                                    .map(|t| s.spawn(move || t.run().unwrap()))
                                    .collect();
                                handles.into_iter().map(|h| h.join().unwrap()).collect()
                            });
                            for batch in done {
                                compactor.supply_series(batch).unwrap();
                            }
                            continue;
                        }
                        let wants = compactor.prefetch_wants(16).unwrap();
                        let mut decode_tasks = Vec::new();
                        for (at, block, page) in wants {
                            if let Some(stored) = job.primary_stored(at, page).unwrap() {
                                decode_tasks.push((block, page.at, page.raw_len, stored.to_vec()));
                            }
                        }
                        if !decode_tasks.is_empty() {
                            let decoded: Vec<_> = std::thread::scope(|s| {
                                let handles: Vec<_> = decode_tasks
                                    .into_iter()
                                    .map(|(block, page, raw_len, stored)| {
                                        s.spawn(move || {
                                            let raw = zstd::decompress(&stored, raw_len).unwrap();
                                            let chunks = parse_chunks(&raw).unwrap();
                                            (block, page, raw.len(), chunks)
                                        })
                                    })
                                    .collect();
                                handles.into_iter().map(|h| h.join().unwrap()).collect()
                            });
                            for (block, page, raw_len, chunks) in decoded {
                                compactor
                                    .supply_parsed(block, page, raw_len, chunks)
                                    .unwrap();
                            }
                            continue;
                        }
                    }
                    let (at, page) = compactor.wants().unwrap();
                    let key = compactor.key(at).unwrap().to_string();
                    if let Some(range) = job.request(&compactor).unwrap() {
                        let reply = world.range(&key, range).unwrap();
                        job.accept(&mut compactor, reply).unwrap();
                    }
                    let stored = job.stored(&compactor).unwrap();
                    let raw = zstd::decompress(stored, page.raw_len).unwrap();
                    compactor.read(&raw).unwrap();
                }
                Action::Compress => {
                    if parallel {
                        let pending = compactor.take_pending(16).unwrap();
                        if !pending.is_empty() {
                            let sealed: Vec<_> = std::thread::scope(|s| {
                                let handles: Vec<_> = pending
                                    .into_iter()
                                    .map(|p| {
                                        s.spawn(move || {
                                            let items = p.items();
                                            let raw = p.into_raw().unwrap();
                                            let raw_len = raw.len();
                                            let stored = zstd::compress(&raw, 3).unwrap();
                                            SealedPage::new(items, raw_len, stored).unwrap()
                                        })
                                    })
                                    .collect();
                                handles.into_iter().map(|h| h.join().unwrap()).collect()
                            });
                            for s in sealed {
                                compactor.supply_sealed(s).unwrap();
                            }
                            continue;
                        }
                    }
                    let stored = zstd::compress(compactor.page().unwrap(), 3).unwrap();
                    compactor.supply(stored).unwrap();
                }
                Action::Publish => {
                    return (
                        compactor.output_key().unwrap().to_string(),
                        compactor.output_bytes().unwrap().to_vec(),
                    );
                }
                Action::Done => panic!("expected rollup output"),
            }
        }
    };

    let (seq_key, seq_bytes) = run(false);
    let (par_key, par_bytes) = run(true);
    assert_eq!(par_key, seq_key);
    assert_eq!(par_bytes, seq_bytes);
    metrics_block::verify(&par_bytes).unwrap();

    // Mutated block bytes must be rejected by VerifyTask::verify just like check_block.
    let mut compactor = Compactor::new(Some("a"), CompactConfig::new()).unwrap();
    let first_key = &keys[0];
    let good = &objects[first_key];
    compactor
        .add_tail(first_key, good, good.len() as u64, u64::MAX)
        .unwrap();
    let mut bad = good.clone();
    bad[6] ^= 0x55;
    assert_eq!(
        compactor.verify_task(0, bad).unwrap().verify().err(),
        Some(StoreError::Corrupt)
    );
    assert_eq!(
        compactor
            .verify_task(0, good[..good.len() - 1].to_vec())
            .err(),
        Some(StoreError::Corrupt)
    );
}

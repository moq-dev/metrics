//! Bytes written by 3908f828 and 6a00c183, plus the HTTP request before ownership
//! (14bd9621). No current encoder is used to build the old state.
use super::*;

// Sender 1, run and batch 1, digest 10. The total in a/requests goes
// 10 -> 3 -> 12 at LONG_AGO + 20, 30, 40 with no explicit starts.
const LEGACY: &str = "http-v3";
const HTTP: &str = "http-v4";
const FLUSH: &str = "checkpoint-v3";
// The same flush after v3 started using its reserved write ordinal.
const ORDERED: &str = "ordered-checkpoint-v3";
// After the flush, internal sender 4 writes the same pattern to internal/jobs.
// Owners b and c then write deltas of 2 and 3. Digest = sender * 10.
const MIXED: &str = "mixed-v3-v4";
// Under max_push_tenants = 1, owner d replaces the two oldest expired owners.
const RETIRE: &str = "retire-v4";

fn fixture(name: &str) -> Vec<u8> {
    let (_, hex) = include_str!("fixtures/upgrade.hex")
        .lines()
        .map(|line| line.split_once(' ').unwrap())
        .find(|(key, _)| *key == name)
        .unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect()
}

fn checkpoint(name: &str) -> World {
    let bytes = fixture(name);
    let world = World::default();
    let flush = FlushFile::decode(&bytes).unwrap();
    assert_eq!(flush.checkpoint()[8], 3);
    {
        let mut disk = world.state();
        disk.files
            .insert("00000000000000000001.flush".into(), bytes);
        disk.files
            .insert("checkpoint".into(), flush.checkpoint().to_vec());
        for i in 0..flush.block_count() {
            disk.objects.insert(
                flush.key(i).unwrap().into(),
                flush.block(i).unwrap().to_vec(),
            );
        }
    }
    world
}

fn segment(world: &World, first: u64, data: Vec<u8>) {
    world.state().files.insert(format!("{first:020}.log"), data);
}

// Check the request and batch independently under a different grant.
fn retries(d: &mut StoreDriver, id: u64, scope: &str, batch: u64, digest: u128) {
    let src = source(id, Some(scope), PrincipalRole::Tenant, &[]);
    for (n, key) in [(batch, 999), (99, digest)] {
        let frame = Frame::new(1, n).delta(NOW, scope, "extra", 1).encode();
        assert_eq!(
            d.append_all(NOW, &src, &[&frame], Some((key, NOW + MINUTE))),
            AppendOutcome::Duplicate
        );
    }
}

fn continue_counter(
    d: &mut StoreDriver,
    id: u64,
    scope: &str,
    metric: &str,
    batch: u64,
    digest: Option<u128>,
) {
    let at = LONG_AGO;
    let frame = if batch == 2 {
        Frame::new(1, batch).total(at + 10, scope, metric, 7, Some(at))
    } else {
        Frame::new(1, batch).total(at + 50, scope, metric, 15, Some(at + 25))
    };
    let request = digest.map(|key| (key, NOW + MINUTE));
    assert_eq!(
        d.append_all(NOW, &system(id), &[&frame.encode()], request),
        AppendOutcome::Committed
    );
}

#[test]
fn upgrade_keeps_counters_and_retries_after_a_change_of_owner() {
    for (flush, log, crash, next) in [
        (None, Some(LEGACY), false, NOW + 2),
        (None, Some(HTTP), false, NOW + 2),
        (Some(FLUSH), None, false, NOW + 1),
        (Some(ORDERED), None, false, NOW + 2),
        (Some(FLUSH), Some(MIXED), false, NOW + 3),
        (Some(ORDERED), Some(MIXED), true, NOW + 4),
    ] {
        let world = flush.map_or_else(World::default, checkpoint);
        if let Some(name) = log {
            segment(&world, if flush.is_some() { 2 } else { 1 }, fixture(name));
        }
        let mixed = log == Some(MIXED);
        let mut config = small(LOGGED);
        config.max_push_tenants = 1;
        if crash {
            // Crash after writing the new recovery flush but before replacing
            // the old checkpoint or retiring the mixed log.
            world.arm(Some(Fault {
                at: 1,
                loss: Loss::Answer,
                is_crash: true,
            }));
            assert!(world.open(config, NOW).is_err());
            assert!(world.is_down());
            world.arm(None);
            assert_eq!(world.state().files["checkpoint"][8], 3);
            assert_eq!(world.files_ending(".flush").len(), 2);
        }
        let mut d = world.open(config, NOW).unwrap();
        assert_eq!(d.engine().compact_before(), Ok(next));
        assert_eq!(world.stored().total("requests"), 12);
        retries(&mut d, 1, "b", 1, 10);
        if mixed {
            assert_eq!(world.stored().total("jobs"), 12);
            assert_eq!(world.stored().total("hits"), 5);
            retries(&mut d, 2, "c", 1, 20);
            retries(&mut d, 3, "a", 1, 30);
            let frame = Frame::new(1, 2).delta(NOW, "a", "extra", 1).encode();
            assert_eq!(
                d.append_all(NOW, &system(1), &[&frame], Some((11, NOW + MINUTE))),
                AppendOutcome::Refused(StoreError::Backpressure)
            );
            drop(d);
            config.max_push_tenants = 3;
            d = world.open(config, NOW).unwrap();
            continue_counter(&mut d, 4, "internal", "jobs", 2, None);
        }
        // An unrestricted HTTP owner is the empty string. Internal writes
        // have no owner. Both now write v5, even over a v3 checkpoint.
        continue_counter(&mut d, 1, "a", "requests", 2, Some(11));
        drop(d);
        let logs = world.files_ending(".log");
        assert_eq!(logs.len(), 1);
        let bytes = world.state().files[&logs[0]].clone();
        let mut offset = 0;
        for _ in 0..if mixed { 2 } else { 1 } {
            let record = record_at(&bytes, offset).unwrap().unwrap();
            assert_eq!(bytes[record.start + 20], 5);
            offset = record.next;
        }
        assert_eq!(offset, bytes.len());

        let mut d = world.open(config, NOW).unwrap();
        assert_eq!(world.state().files["checkpoint"][8], 4);
        retries(&mut d, 1, "a", 1, 10);
        retries(&mut d, 1, "a", 2, 11);
        continue_counter(&mut d, 1, "a", "requests", 3, Some(12));
        if mixed {
            assert_eq!(d.engine().knows_batch(4, 1, 2), Known::Duplicate);
            continue_counter(&mut d, 4, "internal", "jobs", 3, None);
        }
        d.flush(NOW).unwrap();
        drop(d);
        let mut d = world.open(config, NOW).unwrap();
        retries(&mut d, 1, "a", 1, 10);
        retries(&mut d, 1, "a", 3, 12);
        assert_eq!(world.stored().total("requests"), 25);
        if mixed {
            assert_eq!(world.stored().total("jobs"), 25);
        }
        assert_eq!(world.stored().total("extra"), 0);
    }
}

#[test]
fn v4_retirements_survive_a_larger_policy_and_longer_protection() {
    let world = checkpoint(FLUSH);
    segment(&world, 2, fixture(MIXED));
    segment(&world, 5, fixture(RETIRE));
    let mut config = small(LOGGED);
    config.window_ms = HOUR;
    for _ in 0..2 {
        let d = world.open(config, NOW + 16 * MINUTE + 1).unwrap();
        for id in 1..=5 {
            assert_eq!(
                d.engine().knows_batch(id, 1, 1),
                if id <= 2 {
                    Known::New
                } else {
                    Known::Duplicate
                }
            );
        }
        assert_eq!(world.stored().total("hits"), 10);
    }
}

#[test]
fn future_versions_stop_recovery_before_writes_even_if_covered() {
    for world in [World::default(), checkpoint(FLUSH)] {
        let bytes = fixture(HTTP);
        let mut payload = bytes[8..bytes.len() - 4].to_vec();
        payload[20] = 6;
        segment(&world, 1, reframe(&payload));
        assert!(matches!(
            world.open(small(LOGGED), NOW),
            Err(DriverError::Store(StoreError::Unsupported))
        ));
        assert!(world.state().writes.is_empty());
    }
    let world = checkpoint(FLUSH);
    let bytes = world.state().files["checkpoint"].clone();
    let mut payload = bytes[8..bytes.len() - 4].to_vec();
    payload[0] = 5;
    let future = reframe(&payload);
    assert_eq!(checkpoint_sequence(&future), Err(StoreError::Unsupported));
    let mut e = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
    assert_eq!(e.restore(&future), Err(StoreError::Unsupported));
    world.state().files.insert("checkpoint".into(), future);
    assert!(matches!(
        world.open(small(LOGGED), NOW),
        Err(DriverError::Store(StoreError::Unsupported))
    ));
    assert!(world.state().writes.is_empty());
}

#[test]
fn a_retained_flush_cannot_hide_a_future_checkpoint() {
    let world = checkpoint(FLUSH);
    let mut d = world.open(small(LOGGED), NOW).unwrap();
    commit(
        &mut d,
        NOW,
        &system(5),
        &Frame::new(1, 1).delta(NOW, "a", "hits", 1).encode(),
    );
    d.flush(NOW).unwrap();
    drop(d);
    // A second, readable checkpoint must not hide an unsupported version
    // in a retained flush that may still supply baselines.
    let bytes = fixture(FLUSH);
    let mut body = bytes[8..bytes.len() - 4].to_vec();
    let checkpoint = FlushFile::decode(&bytes).unwrap();
    let cp = checkpoint.checkpoint();
    let mut payload = cp[8..cp.len() - 4].to_vec();
    payload[0] = 5;
    // Sequence and sealed time, then a length-prefixed framed checkpoint.
    body[20..20 + cp.len()].copy_from_slice(&reframe(&payload));
    let future = reframe(&body);
    world
        .state()
        .files
        .insert("00000000000000000001.flush".into(), future);
    world.state().writes.clear();
    assert!(matches!(
        world.open(small(LOGGED), NOW),
        Err(DriverError::Store(StoreError::Unsupported))
    ));
    assert!(world.state().writes.is_empty());
}

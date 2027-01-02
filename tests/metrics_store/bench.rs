//! Measure the resolved encoder separately from decode, and a full startup
//! through the same host (including any publication requested during open).
use super::*;
use std::time::Instant;

#[test]
#[ignore = "optimized builds only"]
fn ingest_and_reopen() {
    let mut config = small(LOGGED);
    config.max_points_per_series = 4096;
    config.max_series = 256;
    config.max_series_per_scope = 256;
    config.max_events_per_scope = 4096;
    config.max_ring_bytes = 64 << 20;
    let mut input = Vec::new();
    for i in 0..128 {
        let mut e = Envelope::new(&system(1)).unwrap();
        for j in 0..2 {
            let batch = i * 2 + j + 1;
            let mut f = Frame::new(1, batch).event(batch, NOW, "a", "open");
            for k in 0..128 {
                let at = NOW + batch;
                let name = format!("s{}", k);
                f = if k % 4 == 0 {
                    f.total(at, "a", &name, at - NOW, Some(NOW - 1000))
                } else {
                    f.delta(at, "a", &name, k + 1)
                };
            }
            e.push_frame(&f.encode()).unwrap();
        }
        input.push(e);
    }
    let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
    let mut records = Vec::with_capacity(input.len());
    let start = Instant::now();
    for e in &input {
        records.push(engine.prepare(NOW, e).unwrap());
        engine.commit_append().unwrap();
    }
    let elapsed = start.elapsed();
    let bytes = records.concat().len();
    // A single hot series reaches the usual 4096-1024 point flush threshold.
    let world = World::default();
    let mut driver = world.open(config, NOW).unwrap();
    for id in 1.. {
        let mut f = Frame::new(1, id);
        for i in 0..128 {
            f = f.delta(NOW + id * 128 + i, "a", "hits", i);
        }
        commit(&mut driver, NOW, &system(1), &f.encode());
        if driver.engine().needs_flush(NOW) {
            break;
        }
    }
    drop(driver);
    let log = world.state().files.values().map(Vec::len).sum::<usize>();
    let start = Instant::now();
    let mut driver = world.open(config, NOW).unwrap();
    let opened = start.elapsed();
    driver.flush(NOW).unwrap();
    let flushed = start.elapsed();
    assert_eq!(world.stored().total("hits"), 25 * 127 * 64);
    println!(
        "ingest_ns={} bytes={} log={} open_us={} durable_us={}",
        elapsed.as_nanos() / 32768,
        bytes,
        log,
        opened.as_micros(),
        flushed.as_micros()
    );
}

/// Drop one future point per write to isolate retry state from series and pages.
/// The allocator counts vector capacity, both sides of realloc and framing scratch.
#[test]
#[ignore = "optimized builds only"]
fn retry_heap() {
    for owners in [10, 20] {
        measure_retry_heap(owners);
    }
}

fn measure_retry_heap(owners: u64) {
    let sources: Vec<_> = (0..owners)
        .map(|i| {
            let name = format!("tenant-{i:02}");
            let src = source(i + 1, Some(&name), PrincipalRole::Tenant, &[]);
            (format!("{name}/api"), src)
        })
        .collect();
    let mut engine = Engine::new(StoreConfig::new(LOGGED), 11, 22, NOW).unwrap();
    let before = alloc::live();
    for batch in 1..=65536 {
        for (i, (scope, src)) in sources.iter().enumerate() {
            let mut request = Envelope::new(src).unwrap();
            let frame = Frame::new(1, batch)
                .delta(NOW + HOUR, scope, "hits", 1)
                .encode();
            request.push_frame(&frame).unwrap();
            let digest = (owners as u128 * batch as u128 + i as u128)
                .wrapping_mul(0xb27540f3a7be47c686e7336484cb31c9);
            request.set_request(digest, NOW + 15 * MINUTE);
            match engine.prepare(NOW, &request) {
                Err(StoreError::Backpressure) => {
                    assert!(engine.seal(NOW).unwrap());
                    engine.close().unwrap();
                    engine.commit().unwrap();
                    engine.prepare(NOW, &request).unwrap();
                }
                other => {
                    other.unwrap();
                }
            }
            assert_eq!(engine.commit_append().unwrap().dropped_future, 1);
        }
        if [9000, 16384, 65536].contains(&batch) {
            let live = alloc::live() - before;
            let (checkpoint, extra) = alloc::peak(|| {
                assert!(engine.seal(NOW).unwrap());
                let size = engine.flush_checkpoint().unwrap().len();
                engine.close().unwrap();
                size
            });
            engine.commit().unwrap();
            println!(
                "owners={owners} each={batch} live={live} peak={} checkpoint={checkpoint}",
                live + extra
            );
        }
    }
}

/// Measure both the ring's charge and the live allocation over an idle process.
#[test]
#[ignore = "optimized builds only"]
fn idle_ring() {
    for tenants in [1, 10, 32, 64, 128, 256] {
        let mut config = StoreConfig::new(LOGGED);
        config.max_push_tenants = tenants;
        let before = alloc::live();
        let engine = Engine::new(config, 11, 22, NOW).unwrap();
        println!(
            "tenants={tenants} ring={} live={}",
            engine.ring_bytes(),
            alloc::live() - before
        );
    }
}

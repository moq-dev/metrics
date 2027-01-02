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

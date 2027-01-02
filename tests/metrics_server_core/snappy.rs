use super::{alloc, core, fuzz};

fn unhex(s: &str) -> Vec<u8> {
    let s = s.trim();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

// Google's libsnappy 1.2.2 snappy_compress on the Prometheus 3.x capture.
fn golden() -> Vec<u8> {
    unhex(include_str!("prw2.snappy.hex"))
}

#[test]
fn raw_blocks() {
    use core::DecodeError::{Allocation, Invalid, Limit};
    let block = golden();
    let plain = unhex(include_str!("../metrics_prom/prw2_first.hex"));
    let n = plain.len();
    assert_eq!(
        alloc::bounded(block.len(), n, || core::decode(&block, n)),
        Ok(plain)
    );
    for end in 0..block.len() {
        assert_eq!(
            alloc::bounded(end, n, || core::decode(&block[..end], n)),
            Err(Invalid)
        );
    }
    for bomb in [&block[..], &[0xff, 0xff, 0xff, 0xff, 15]] {
        assert_eq!(
            alloc::bounded(bomb.len(), 0, || core::decode(bomb, n - 1)),
            Err(Limit)
        );
    }
    for invalid in [
        &[1, 2, 0, 0][..],
        &[1, 2, 1, 0],
        &[0, 0, 0],
        &[1, 0, 0, 0, 0],
        &[128, 128, 128, 128, 16],
    ] {
        assert_eq!(core::decode(invalid, n), Err(Invalid));
    }
    // Offset one, both overlapping and disjoint copies, all three copy widths.
    assert_eq!(
        core::decode(&[13, 0, b'a', 1, 1, 14, 2, 0, 15, 8, 0, 0, 0], 13),
        Ok(vec![b'a'; 13])
    );
    alloc::sweep(
        "snappy",
        || (),
        || (),
        |_, ()| core::decode(&block, n),
        |e| *e == Allocation,
        |_, result| result,
    );
}

#[test]
fn dense_block_at_the_route_ceiling() {
    // One byte then the maximum 64-byte overlapping copies. Check live
    // memory and every allocation including those freed on errors.
    let limit = 8 << 20;
    let mut data = fuzz::varint(limit as u64);
    data.extend([0, 42]);
    for _ in 1..limit / 64 {
        data.extend([254, 1, 0]);
    }
    data.extend([250, 1, 0]);
    let decoded = alloc::bounded(data.len(), limit, || core::decode(&data, limit)).unwrap();
    assert_eq!(decoded.len(), limit);
    assert!(decoded.iter().all(|&b| b == 42));
    assert_eq!(
        alloc::bounded(data.len(), 0, || core::decode(&data, limit - 1)),
        Err(core::DecodeError::Limit)
    );
}

pub fn parity(parity: &mut fuzz::Parity) {
    let block = golden();
    let mut check = |data: &[u8]| {
        let answer = alloc::bounded(data.len(), 8192, || core::decode(data, 8192));
        let text = match answer {
            Ok(bytes) => bytes.iter().map(|b| format!("{b:02x}")).collect(),
            Err(e) => format!("{e:?}"),
        };
        parity.add("snappy", data, &text);
    };
    check(&block);
    let mut rng = fuzz::Rng::new(1);
    for _ in 0..fuzz::iterations(100) {
        check(&fuzz::mutate(&mut rng, &block));
    }
}

#[test]
#[ignore = "run optimized under quest gate"]
fn throughput() {
    use std::hint::black_box;
    use std::time::Instant;
    let block = golden();
    let expected = unhex(include_str!("../metrics_prom/prw2_first.hex"));
    assert_eq!(core::decode(&block, 8 << 20).unwrap(), expected);
    let iterations = 100_000;
    for pair in 0..5 {
        for copy in [pair % 2 == 0, pair % 2 != 0] {
            let start = Instant::now();
            for _ in 0..iterations {
                let result = if copy {
                    black_box(&expected).clone()
                } else {
                    core::decode(black_box(&block), 8 << 20).unwrap()
                };
                black_box(result);
            }
            let scale = iterations as f64 / start.elapsed().as_secs_f64() / 1e6;
            println!(
                "{} {:.1} in {:.1} out MB/s",
                if copy { "copy" } else { "decode" },
                scale * if copy { expected.len() } else { block.len() } as f64,
                scale * expected.len() as f64
            );
        }
    }
}

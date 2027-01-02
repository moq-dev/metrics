//! Deterministic hostile inputs for every crate suite, and the corpus that wasm32 has to answer like Rust.
//!
//! `METRICS_FUZZ_SCALE` multiplies each loop's default, while `METRICS_FUZZ_ITERS` sets one loop absolutely for a
//! focused sweep. A failure names its case, and `METRICS_FUZZ_SEED` runs only that one.
#![allow(dead_code)]

use crate::alloc::{self, Step, leaks_nothing};

/// A decoder's heap allowance. Measure only the read, after mutation and before recording the answer.
/// `per_byte` is what the densest valid items hold for each of their bytes, and `fixed` what the first ones do. A list
/// that grows holds three slots for each item, as the old half lives until the new one has its items. One that has
/// grown holds two, and the least is four. The slots are those of 64-bit targets. Each suite reads its densest inputs,
/// at lengths that leave the most slots spare.
///
/// Text that many items share is no part of this, since a few bytes can name it again. The codecs' own budgets bound that.
#[derive(Clone, Copy)]
pub struct HeapLimit {
    pub per_byte: usize,
    pub fixed: usize,
}

impl HeapLimit {
    #[track_caller]
    pub fn check<T>(self, input_len: usize, read: impl FnOnce() -> T) -> T {
        let limit = input_len
            .checked_mul(self.per_byte)
            .unwrap()
            .checked_add(self.fixed)
            .unwrap();
        alloc::bounded(input_len, limit, read)
    }
}

fn setting(name: &str) -> Option<u64> {
    let value = std::env::var(name).ok()?;
    Some(
        value
            .parse()
            .unwrap_or_else(|_| panic!("{name} has to be a number, not {value:?}")),
    )
}

/// How many cases to run, scaling this loop's own default unless an absolute override is set.
pub fn iterations(default: u64) -> u64 {
    let count = match setting("METRICS_FUZZ_ITERS") {
        Some(count) => count,
        None => {
            let scale = setting("METRICS_FUZZ_SCALE").unwrap_or(1);
            assert!(scale > 0, "METRICS_FUZZ_SCALE has to be above 0");
            default
                .checked_mul(scale)
                .expect("METRICS_FUZZ_SCALE is too large")
        }
    };
    assert!(count > 0, "METRICS_FUZZ_ITERS has to be above 0");
    count
}

/// Runs a contiguous seeded sweep, or one explicitly requested seed.
pub fn seed_range(start: u64, default: u64) -> std::ops::Range<u64> {
    match setting("METRICS_FUZZ_SEED") {
        Some(seed) => seed..seed + 1,
        None => start..start + iterations(default),
    }
}

/// Whether a loop is running its complete default sweep rather than a focused seed.
pub fn is_full(default: u64) -> bool {
    setting("METRICS_FUZZ_SEED").is_none() && iterations(default) >= default
}

/// Runs a case for each seed. None may leak.
pub fn cases(name: &'static str, default: u64, mut case: impl FnMut(&mut Rng)) {
    let seeds = match setting("METRICS_FUZZ_SEED") {
        Some(seed) => seed..seed + 1,
        None => 0..iterations(default),
    };
    for seed in seeds {
        let _step = Step::new(name, "METRICS_FUZZ_SEED", seed);
        leaks_nothing(|| case(&mut Rng::new(seed)));
    }
}

/// Marsaglia's xorshift64*.
pub struct Rng(u64);

impl Rng {
    /// Any seed is fine, and near ones give unrelated draws.
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    /// The generator with exactly this state, for draws that another language repeats.
    pub fn from_state(state: u64) -> Self {
        assert!(state != 0, "xorshift never leaves 0");
        Rng(state)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }

    pub fn one_in(&mut self, chances: u64) -> bool {
        self.below(chances) == 0
    }

    /// Any width, so that every length of a varint comes up.
    pub fn wide(&mut self) -> u64 {
        let shift = self.below(64);
        self.next() >> shift
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for at in (1..items.len()).rev() {
            items.swap(at, self.below(at as u64 + 1) as usize);
        }
    }
}

/// LEB128, apart from the crates' own writer.
pub fn varint(mut value: u64) -> Vec<u8> {
    let mut bytes = vec![];
    while value > 127 {
        bytes.push(value as u8 | 128);
        value >>= 7;
    }
    bytes.push(value as u8);
    bytes
}

/// An encoding on either side of a length or range limit, or one that no reader should take.
pub fn boundary_varint(rng: &mut Rng) -> Vec<u8> {
    match rng.below(8) {
        0 => vec![0x80, 0],                   // Longer than it has to be.
        1 => vec![0xff; 10],                  // Too long to be a `u64`.
        2 => [&[0xff; 9][..], &[2]].concat(), // One bit too many.
        3 => vec![0x80],                      // The next byte becomes its end.
        4 => varint(u64::MAX - rng.below(2)),
        5 => varint(u64::from(u32::MAX) + rng.below(2)),
        _ => varint((1u64 << (7 * (1 + rng.below(9)))) - rng.below(2)),
    }
}

/// A copy with one to three faults, of the kinds that break parsers.
pub fn mutate(rng: &mut Rng, golden: &[u8]) -> Vec<u8> {
    let mut bytes = golden.to_vec();
    for _ in 0..1 + rng.below(3) {
        damage(rng, &mut bytes);
    }
    bytes
}

/// The same for text. Broken UTF-8 becomes U+FFFD, since a `str` can't have any.
pub fn mutate_text(rng: &mut Rng, golden: &str) -> String {
    String::from_utf8_lossy(&mutate(rng, golden.as_bytes())).into_owned()
}

fn damage(rng: &mut Rng, bytes: &mut Vec<u8>) {
    let kind = if bytes.is_empty() { 0 } else { rng.below(9) };
    if kind == 0 {
        bytes.extend((0..1 + rng.below(16)).map(|_| rng.next() as u8));
        return;
    }
    let at = rng.below(bytes.len() as u64) as usize;
    let few = at..bytes.len().min(at + 1 + rng.below(8) as usize);
    // What would be the varint here, if there is one.
    let more = bytes[at..].iter().take(9).take_while(|it| **it > 127);
    let number = at..bytes.len().min(at + 1 + more.count());
    match kind {
        1 => bytes.truncate(at),
        2 => bytes[at] ^= 1 << rng.below(8),
        3 => few.for_each(|at| bytes[at] ^= 1 << rng.below(8)),
        4 => bytes[at] = rng.next() as u8,
        5 => {
            // A length or count that claims far more, or slightly more, than there is.
            let value = bytes[number.clone()]
                .iter()
                .rev()
                .fold(0u64, |value, byte| value << 7 | u64::from(byte & 127));
            let value = match rng.below(3) {
                0 => value.wrapping_add(1),
                1 => value.wrapping_sub(1),
                _ => value.max(1).saturating_mul(1 << (1 + rng.below(40))),
            };
            bytes.splice(number, varint(value));
        }
        6 => drop(bytes.splice(number, boundary_varint(rng))),
        7 => drop(bytes.drain(few)),
        _ => {
            let again = bytes[few.clone()].to_vec();
            bytes.splice(few.start..few.start, again);
        }
    }
}

/// Inputs with Rust's answers. `parity.mjs` puts the same questions to wasm32.
///
/// This goes through a file and not through a shared digest, so it grows with `METRICS_FUZZ_ITERS`, has one mutator,
/// and shows the input that the targets disagree on. `just test-crate` runs Rust first.
pub struct Parity(Vec<u8>);

impl Parity {
    pub fn new() -> Self {
        Parity(vec![])
    }

    pub fn add(&mut self, question: &str, input: &[u8], answer: &str) {
        for part in [question.as_bytes(), input, answer.as_bytes()] {
            self.0.extend((part.len() as u32).to_le_bytes());
            self.0.extend(part);
        }
    }

    /// Writes the corpus into the crate's build directory, which has this test at `rs/test`.
    pub fn write(self) {
        let test = std::env::current_exe().expect("the path of this test");
        let out = test.ancestors().nth(2).expect("a build directory");
        std::fs::write(out.join("parity.bin"), self.0).expect("room for the corpus");
    }
}

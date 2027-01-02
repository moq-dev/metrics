//! Two collectors that take the same batches, each with its own disk, objects and faults.
//!
//! A process may go at any write, also while it recovers, or between two of them. Its peer goes on, and it catches up
//! with what came meanwhile. Each has to answer like the list of exactly those batches that it still owes.

use super::*;
use crate::host::AppendOutcome;

/// How many cases the gate runs of each mode.
const CASES: u64 = 24;

/// One batch of the senders, and all that it says but its totals.
struct Batch {
    frame: Vec<u8>,
    all: Vec<Sent>,
    total: Option<Total>,
}

/// What a counter had reached. It heals: whatever was lost of it comes with the next one, unless it started over.
#[derive(Clone, Copy)]
struct Total {
    scope: &'static str,
    ts_ms: u64,
    start_ms: u64,
    total: u64,
}

/// The same draws for both collectors, so that each could stand in for the other.
#[derive(Default)]
struct Senders {
    batches: Vec<Batch>,
    /// When each counter started, and what it has.
    totals: BTreeMap<&'static str, (u64, u64)>,
}

impl Senders {
    /// A batch whose event has its number, so that a block tells by itself which batches it has.
    fn send(&mut self, rng: &mut Rng, now_ms: u64) {
        let number = self.batches.len() as u64 + 1;
        let mut frame = Frame::new(1, number);
        let mut all = Vec::new();
        for _ in 0..rng.below(5) {
            let late_ms = match rng.below(12) {
                0..=7 => rng.below(2 * SECOND),
                8..=10 => rng.below(15 * MINUTE),
                // Samples this old go straight to history instead of entering the live ring.
                _ => 16 * MINUTE + rng.below(3 * HOUR),
            };
            let (ts_ms, scope) = (now_ms - late_ms, *rng.pick(&SCOPES));
            let count = 1 + rng.below(9);
            if rng.one_in(4) {
                frame = frame.shape(ts_ms, scope, "shape", count);
                all.push(delta(ts_ms, scope, "shape", count));
            } else {
                frame = frame.delta(ts_ms, scope, "requests", count);
                all.push(delta(ts_ms, scope, "requests", count));
            }
        }
        let scope = *rng.pick(&SCOPES);
        frame = frame.event(number, now_ms, scope, "start");
        all.push(event(now_ms, scope, 1, number));
        let total = rng.one_in(2).then(|| {
            let scope = *rng.pick(&["a", "b/x"]);
            let (start_ms, total) = self.totals.entry(scope).or_insert((START - DAY, 0));
            if rng.one_in(6) {
                (*start_ms, *total) = (now_ms, 0);
            }
            *total += rng.below(5);
            Total {
                scope,
                ts_ms: now_ms,
                start_ms: *start_ms,
                total: *total,
            }
        });
        if let Some(at) = total {
            frame = frame.total(at.ts_ms, at.scope, "bytes", at.total, Some(at.start_ms));
        }
        self.batches.push(Batch {
            frame: frame.encode(),
            all,
            total,
        });
    }
}

/// What came up in all cases, as a test of cases that never do shows nothing. Each is counted for either collector.
#[derive(Debug, Default)]
struct Hit {
    failures: u64,
    failed_reads: u64,
    failed_lists: u64,
    failed_files: u64,
    failed_queries: u64,
    crashes: u64,
    /// Starts that failed.
    recoveries: u64,
    /// Batches whose record was there although nobody had heard of it.
    duplicates: u64,
    leaps: u64,
    followed: u64,
    lost: u64,
    /// Answers while the other one was gone.
    alone: u64,
    /// Batches that it has and the other one lost.
    covered: u64,
}

impl Hit {
    /// Everything that a mode can come to.
    fn all(&self, mode: DurabilityMode) -> Vec<u64> {
        let mut all = vec![
            self.failures,
            self.failed_reads,
            self.failed_lists,
            self.failed_files,
            self.failed_queries,
            self.crashes,
            self.recoveries,
            self.leaps,
            self.followed,
            self.alone,
        ];
        if mode.has_log() {
            all.push(self.duplicates);
        } else {
            all.extend([self.lost, self.covered]);
        }
        all
    }

    fn add(&mut self, other: &Self) {
        self.failures += other.failures;
        self.failed_reads += other.failed_reads;
        self.failed_lists += other.failed_lists;
        self.failed_files += other.failed_files;
        self.failed_queries += other.failed_queries;
        self.crashes += other.crashes;
        self.recoveries += other.recoveries;
        self.duplicates += other.duplicates;
        self.leaps += other.leaps;
        self.followed += other.followed;
        self.lost += other.lost;
        self.alone += other.alone;
        self.covered += other.covered;
    }
}

struct Collector {
    hit: Hit,
    mode: DurabilityMode,
    world: World,
    /// Nothing while the process is gone.
    driver: Option<StoreDriver>,
    down_for: u64,
    /// The next batch that it has to take.
    next: usize,
    /// Whether that may be in the log already.
    is_in_doubt: bool,
    /// Whether it took samples that may be about to leave the window, as they waited for it or came back with the log.
    is_late: bool,
    /// The batches that it acknowledged and didn't lose, and when it did.
    kept: Vec<(usize, u64)>,
    /// How many of them are in blocks for sure.
    sealed: usize,
    lost: BTreeSet<usize>,
    /// All that those say, as a reader has it.
    all: Vec<Sent>,
    totals: BTreeMap<&'static str, (u64, u64)>,
    followers: Vec<Follower>,
}

impl Collector {
    fn new(rng: &mut Rng, mode: DurabilityMode) -> Self {
        let world = World::seeded(rng);
        world.state().check_fresh_expiry = true;
        let driver = world.open(small(mode), START).unwrap();
        Self {
            hit: Hit::default(),
            mode,
            world,
            driver: Some(driver),
            down_for: 0,
            next: 0,
            is_in_doubt: false,
            is_late: false,
            kept: Vec::new(),
            sealed: 0,
            lost: BTreeSet::new(),
            all: Vec::new(),
            totals: BTreeMap::new(),
            followers: Vec::new(),
        }
    }

    fn arm(&self, rng: &mut Rng) {
        self.world.arm(Some(Fault {
            at: 1 + rng.below(4),
            loss: *rng.pick(&LOSSES),
            is_crash: rng.one_in(2),
        }));
    }

    /// Runs a step of the host until it works or the process is gone. Nothing but an injected fault may fail it.
    fn retry<T>(
        &mut self,
        mut step: impl FnMut(&mut StoreDriver) -> Result<T, DriverError>,
    ) -> Option<T> {
        loop {
            let failures = self.world.state().failures;
            let result = step(self.driver.as_mut()?);
            match result {
                Ok(done) => {
                    // What is cleaned up after a flush may fail without failing it, and the process can be gone by then.
                    if self.world.is_down() {
                        self.crash();
                    }
                    return Some(done);
                }
                Err(error) => assert!(self.failed_since(failures), "{error}"),
            }
        }
    }

    /// Whether a fault came up, after which the process may be gone.
    fn failed_since(&mut self, failures: u64) -> bool {
        let has_failed = self.world.state().failures > failures;
        self.hit.failures += u64::from(has_failed);
        if self.world.is_down() {
            self.crash();
        }
        has_failed
    }

    fn crash(&mut self) {
        self.hit.crashes += 1;
        self.driver = None;
        for follower in std::mem::take(&mut self.followers) {
            follower.check_behind(&self.all);
        }
    }

    /// Stores everything that it has.
    fn seal(&mut self, now_ms: u64) {
        while self.retry(|driver| driver.flush(now_ms)) == Some(true) {}
        if self.driver.is_some() {
            self.sealed = self.kept.len();
            self.is_late = false;
        }
    }

    /// Lets the next batch in, unless the process goes.
    fn take(&mut self, batch: &Batch, was_ms: u64, now_ms: u64) {
        while let Some(driver) = &mut self.driver {
            let failures = self.world.state().failures;
            match driver.append(now_ms, &system(1), &batch.frame) {
                outcome @ (AppendOutcome::Committed | AppendOutcome::Duplicate) => {
                    if outcome == AppendOutcome::Duplicate {
                        assert!(self.is_in_doubt, "batch {} never came", self.next);
                        self.hit.duplicates += 1;
                    }
                    self.keep(batch, self.next, now_ms);
                    self.next += 1;
                    self.is_in_doubt = false;
                    if self.world.is_down() {
                        self.crash();
                    }
                    return;
                }
                AppendOutcome::Refused(StoreError::ClockJump) => {
                    self.hit.leaps += 1;
                    self.seal(was_ms);
                    if let Some(driver) = &mut self.driver {
                        driver.advance_clock(now_ms);
                    }
                }
                outcome => {
                    self.is_in_doubt |= outcome == AppendOutcome::Ambiguous;
                    assert!(
                        matches!(
                            outcome,
                            AppendOutcome::Ambiguous
                                | AppendOutcome::Refused(StoreError::Backpressure)
                        ),
                        "{outcome:?}"
                    );
                    assert!(self.failed_since(failures), "{outcome:?} without a fault");
                }
            }
        }
    }

    fn keep(&mut self, batch: &Batch, at: usize, now_ms: u64) {
        self.kept.push((at, now_ms));
        let first = self.all.len();
        self.all.extend(batch.all.iter().cloned());
        if let Some(at) = batch.total {
            let before = self.totals.insert(at.scope, (at.start_ms, at.total));
            let counted = before.map_or(
                0,
                |(start_ms, total)| {
                    if start_ms == at.start_ms { total } else { 0 }
                },
            );
            self.all
                .push(delta(at.ts_ms, at.scope, "bytes", at.total - counted));
        }
        let window_ms = small(self.mode).window_ms;
        for at in first..self.all.len() {
            if self.all[at].ts_ms() + window_ms < now_ms {
                for follower in &mut self.followers {
                    follower.missed.insert(at);
                }
            }
        }
    }

    /// Starts again and again until no fault stops it, and finds out what it lost.
    fn open(&mut self, rng: &mut Rng, senders: &Senders, now_ms: u64) {
        assert!(self.driver.is_none());
        for tries in 0.. {
            assert!(tries < 100, "it never opens");
            self.world.arm(None);
            if rng.one_in(2) {
                self.arm(rng);
            }
            let failures = self.world.state().failures;
            // Recover on either side of the previous wall time. Advance to the
            // sender's time on the usual next tick, independently on each peer.
            let back = self.next as u64 * SECOND % MINUTE;
            if tries == 0 {
                // Listing, checkpoint (including its absence), then flushes and log segments.
                let reads = 2
                    + self.world.files_ending(".flush").len()
                    + self.world.files_ending(".log").len();
                let at = rng.below(reads as u64);
                let writes = self.world.state().writes.len();
                self.world.state().reads_left = Some(at);
                assert!(matches!(
                    self.world.open(small(self.mode), now_ms - back),
                    Err(DriverError::Io(error)) if error.kind() == std::io::ErrorKind::Other
                ));
                assert_eq!(self.world.state().writes.len(), writes);
                assert!(self.world.state().reads_left.is_none());
                self.hit.failed_lists += u64::from(at == 0);
                self.hit.failed_files += u64::from(at != 0);
                continue;
            }
            match self.world.open(small(self.mode), now_ms - back) {
                // A log that it couldn't remove waits for the next flush, unless that was its end.
                Ok(driver) if !self.world.is_down() => {
                    self.driver = Some(driver);
                    break;
                }
                Ok(_) => (),
                Err(error) => assert!(self.world.state().failures > failures, "{error}"),
            }
            self.hit.recoveries += 1;
        }
        assert_eq!(self.world.files_ending(".tmp"), [""; 0]);
        self.is_late = true;
        if self.mode.has_log() {
            return;
        }
        // Blocks tell it, not the store: a flush has all batches up to one or none of them.
        let events = self.world.stored().events;
        let is_stored = |at: usize| events.keys().any(|event| event.5 == at as u64 + 1);
        let risked = &self.kept[self.sealed..];
        let stored = risked.iter().take_while(|(at, _)| is_stored(*at)).count();
        let lost = self.kept.split_off(self.sealed + stored);
        for (at, _) in &lost {
            assert!(!is_stored(*at), "batch {at} is stored, but not one before");
        }
        if let (Some(first), Some(last)) = (lost.first(), lost.last()) {
            let flush_ms = small(self.mode).flush_ms;
            assert!(last.1 - first.1 < flush_ms, "more than a flush was lost");
        }
        self.hit.lost += lost.len() as u64;
        self.lost.extend(lost.into_iter().map(|(at, _)| at));
        self.sealed = self.kept.len();
        self.all.clear();
        self.totals.clear();
        for (at, taken_ms) in std::mem::take(&mut self.kept) {
            self.keep(&senders.batches[at], at, taken_ms);
        }
    }

    /// Disable write faults before asking for an answer.
    fn readable(&mut self, now_ms: u64) -> Option<&mut StoreDriver> {
        if self.is_in_doubt {
            return None;
        }
        self.world.arm(None);
        let driver = self.driver.as_mut()?;
        driver.advance_clock(now_ms);
        Some(driver)
    }

    /// Asks for everything that it owes, or for a part of that.
    fn check(&mut self, rng: Option<&mut Rng>, now_ms: u64) -> bool {
        let hour = now_ms - now_ms % HOUR;
        let mut asks = Vec::new();
        for ask in [
            What::Increase("requests", HOUR),
            What::Increase("bytes", HOUR),
            What::Increase("shape", HOUR),
            What::EventCount,
            What::Events,
        ] {
            for prefix in ["a", "b"] {
                asks.push(Question {
                    scope: ScopeKind::Recursive,
                    prefix,
                    ask,
                    every_ms: HOUR,
                    // Only raw blocks have events.
                    start_ms: if ask == What::Events {
                        hour - HOUR
                    } else {
                        START - DAY
                    },
                    end_ms: Some(hour + HOUR),
                    code: None,
                });
            }
        }
        if let Some(rng) = rng {
            asks = vec![asks.swap_remove(rng.below(asks.len() as u64) as usize)];
        }
        let world = self.world.clone();
        let mut failed = self.hit.failed_queries;
        let Some(driver) = self.readable(now_ms) else {
            return false;
        };
        let frames: Vec<_> = asks
            .iter()
            .map(|ask| {
                let readers = driver.engine().reader_count();
                let leases = driver.engine().lease_count();
                world.state().reads_left = Some(failed % 3);
                let result = driver.query(ask.plan(), ask.range(), tiers(), now_ms);
                if world.state().reads_left.take().is_some() {
                    return result.unwrap();
                }
                assert!(matches!(
                    result,
                    Err(DriverError::Object(ObjectStoreError::Io(_)))
                ));
                assert_eq!(driver.engine().reader_count(), readers);
                assert_eq!(driver.engine().lease_count(), leases);
                failed += 1;
                driver
                    .query(ask.plan(), ask.range(), tiers(), now_ms)
                    .unwrap()
            })
            .collect();
        self.hit.failed_queries = failed;
        for (ask, frame) in asks.iter().zip(&frames) {
            let width_ms = width_of(frame.meta().resolution);
            let answer = Answer::of(frame);
            assert_eq!(
                answer.by(width_ms),
                ask.answer(&self.all).by(width_ms),
                "{ask:?} at {now_ms}"
            );
            assert!(
                answer.quality.is_empty(),
                "{:?} {ask:?} next={} kept={} lost={:?} hit={:?} now=+{}",
                answer.quality,
                self.next,
                self.kept.len(),
                self.lost,
                self.hit,
                now_ms - START
            );
        }
        true
    }

    /// Reads the blocks without the store. Whatever raw blocks still have to keep is in one of them, and only once.
    fn check_blocks(&self, now_ms: u64) {
        let stored = self.world.stored();
        let keep_ms = now_ms - tiers().raw_ms;
        let mut expected = BTreeMap::new();
        for sent in &self.all {
            if let Sent::Count((scope, name, _), ts_ms, count) = sent {
                let (sum, times) = expected
                    .entry((scope.clone(), name.clone(), *ts_ms))
                    .or_insert((0, 0));
                (*sum, *times) = (*sum + count, *times + 1);
            }
        }
        let mut found = BTreeMap::new();
        for chunk in &stored.chunks {
            if chunk.resolution == metrics_block::Resolution::Raw {
                for (ts_ms, count) in chunk.times.iter().zip(&chunk.counts) {
                    let (sum, times) = found
                        .entry((chunk.scope.clone(), chunk.metric.clone(), *ts_ms))
                        .or_insert((0, 0));
                    (*sum, *times) = (*sum + count, *times + 1);
                }
            }
        }
        // Batches may share a time, and a block may join those. But an increase of nothing adds up however often it is
        // there, so how often counts too.
        for (id, (sum, times)) in &found {
            let (sent, most) = expected.get(id).copied().unwrap_or_default();
            assert!(*sum <= sent, "{id:?} is stored {sum}, not {sent}");
            assert!(*times <= most, "{id:?} is stored {times} times, not {most}");
        }
        for (id, (sent, _)) in expected {
            let sum = found.get(&id).map(|(sum, _)| *sum);
            assert!(
                id.2 < keep_ms || sum == Some(sent),
                "{id:?} is stored {sum:?}, not {sent}"
            );
        }
        assert!(
            stored.events.values().all(|times| *times == 1),
            "an event is there twice"
        );
        let numbers: BTreeSet<_> = stored.events.keys().map(|event| event.5).collect();
        for sent in &self.all {
            if let Sent::Event((_, _, _, seq), ts_ms, _) = sent {
                assert!(
                    *ts_ms < keep_ms || numbers.contains(seq),
                    "no block has event {seq}"
                );
            }
        }
    }

    /// The senders give every event a unique sequence number. Read the remaining
    /// raw files independently to classify a sent event as expired. Check both
    /// sides of a backward restart without consulting the store's expiry file.
    fn rewind(&mut self, now_ms: u64) -> usize {
        let present: BTreeSet<_> = self
            .world
            .stored()
            .events
            .keys()
            .map(|entry| entry.5)
            .collect();
        let mut expired = 0;
        let mut current = false;
        for sent in &self.all {
            let Sent::Event((scope, _, _, seq), ts, _) = sent else {
                continue;
            };
            let missing = !present.contains(seq);
            if !missing && (current || *ts < now_ms - tiers().raw_ms) {
                continue;
            }
            let ask = Question {
                scope: ScopeKind::Recursive,
                prefix: if scope.starts_with('a') { "a" } else { "b" },
                ask: What::Events,
                every_ms: SECOND,
                start_ms: *ts,
                end_ms: Some(ts + 1),
                code: None,
            };
            let earlier = *ts + 1;
            let mut reopened = self.world.open(small(self.mode), earlier).unwrap();
            let answer = reopened.query(ask.plan(), ask.range(), tiers(), earlier);
            if missing {
                assert_eq!(
                    refusal(answer),
                    QueryError::ResolutionUnavailable,
                    "{ask:?}"
                );
                expired += 1;
            } else {
                assert_eq!(
                    Answer::of(&answer.unwrap()),
                    ask.answer(&self.all),
                    "{ask:?}"
                );
                current = true;
            }
        }
        expired
    }

    fn follow(&mut self, rng: &mut Rng, now_ms: u64) {
        let question = Question {
            scope: ScopeKind::Recursive,
            prefix: *rng.pick(&["a", "b"]),
            ask: *rng.pick(&[
                What::Increase("requests", HOUR),
                What::Increase("bytes", HOUR),
                What::EventCount,
            ]),
            every_ms: HOUR,
            start_ms: START - DAY,
            end_ms: None,
            code: None,
        };
        if self.followers.len() == 3 {
            return;
        }
        if let Some(driver) = self.readable(now_ms) {
            let id = driver
                .subscribe(question.plan(), question.range(), tiers(), now_ms)
                .unwrap();
            self.followers.push(Follower::new(id, question));
            self.poll(now_ms);
        }
    }

    fn poll(&mut self, now_ms: u64) {
        let Some(driver) = &mut self.driver else {
            return;
        };
        driver.advance_clock(now_ms);
        for follower in &mut self.followers {
            while let Some(frame) = follower.next(driver, now_ms) {
                self.hit.followed += u64::from(frame.meta().sequence > 0);
            }
        }
    }

    fn compact(&mut self, now_ms: u64) {
        self.seal(now_ms);
        for tenant in ["a", "b"] {
            // Fail successive reads during compaction, independently of the write that may crash.
            // The next attempt must plan from the surviving objects and leave all answers intact.
            self.world.state().reads_left = Some(self.hit.failed_reads % 3);
            self.retry(|driver| driver.compact(Some(tenant), tiers(), now_ms));
            self.hit.failed_reads += u64::from(self.world.state().reads_left.take().is_none());
        }
    }
}

/// Both may fail at once, or one after the other. Whatever one lost of what it took since its last flush, the other one
/// has, unless it lost that as well.
fn two_collectors_owe_what_they_acknowledged(name: &'static str, mode: DurabilityMode) {
    let mut hits = [Hit::default(), Hit::default()];
    let mut both_lost = 0;
    let mut expired = 0;
    fuzz::cases(name, CASES, |rng| {
        let mut senders = Senders::default();
        let mut pair = [Collector::new(rng, mode), Collector::new(rng, mode)];
        let mut now_ms = START;
        for _ in 0..60 {
            let wait_ms = match rng.below(20) {
                0 => 16 * MINUTE + rng.below(2 * HOUR),
                1..=3 => rng.below(4 * MINUTE),
                _ => rng.below(5 * SECOND),
            };
            let was_ms = now_ms;
            // No counter has two snapshots at one time.
            now_ms += 2 + wait_ms;
            senders.send(rng, now_ms);
            for collector in &mut pair {
                if collector.driver.is_none() {
                    if collector.down_for > 0 {
                        collector.down_for -= 1;
                        continue;
                    }
                    collector.open(rng, &senders, now_ms);
                }
                // A host calls `tick` often, so nothing leaves the window before it is stored.
                let tick_ms = now_ms.min(was_ms + 30 * SECOND);
                if collector.retry(|driver| driver.tick(tick_ms)) == Some(true) {
                    collector.sealed = collector.kept.len();
                }
                if rng.one_in(2) {
                    collector.arm(rng);
                }
                if !rng.one_in(4) {
                    collector.is_late |= senders.batches.len() - collector.next > 1;
                    while collector.driver.is_some() && collector.next < senders.batches.len() {
                        collector.take(&senders.batches[collector.next], was_ms, now_ms);
                    }
                }
                // What waited may be as old as that by now.
                if collector.is_late {
                    collector.seal(now_ms);
                }
                match rng.below(16) {
                    0 | 1 => collector.seal(now_ms),
                    2 => collector.compact(now_ms),
                    3 if collector.driver.is_some() => collector.crash(),
                    4 | 5 => collector.follow(rng, now_ms),
                    6 | 7 => {
                        collector.check(Some(rng), now_ms);
                    }
                    _ => collector.poll(now_ms),
                }
                if collector.driver.is_none() {
                    collector.down_for = rng.below(6);
                }
            }
            if rng.one_in(30) {
                for collector in &mut pair {
                    if collector.driver.is_some() {
                        collector.crash();
                        collector.down_for = rng.below(6);
                    }
                }
            }
            for (one, other) in [(0, 1), (1, 0)] {
                if pair[other].driver.is_none() {
                    let has_answered = pair[one].check(Some(rng), now_ms);
                    pair[one].hit.alone += u64::from(has_answered);
                }
            }
        }
        for collector in &mut pair {
            if collector.driver.is_none() {
                collector.open(rng, &senders, now_ms);
            }
            collector.world.arm(None);
            while collector.next < senders.batches.len() {
                collector.take(&senders.batches[collector.next], now_ms, now_ms);
            }
            // A live frame ends before what may still be on its way.
            collector.poll(now_ms + 2 * SECOND);
            for follower in &collector.followers {
                follower.check(&collector.all);
            }
            assert!(collector.check(None, now_ms));
            collector.compact(now_ms);
            assert!(collector.check(None, now_ms));
            collector.check_blocks(now_ms);
            expired += collector.rewind(now_ms);
            // All generations of every block at once.
            collector.world.show_deleted();
            assert!(collector.check(None, now_ms));
            assert_eq!(
                collector.kept.len() + collector.lost.len(),
                senders.batches.len()
            );
            assert!(!mode.has_log() || collector.lost.is_empty());
        }
        let [a, b] = &mut pair;
        a.hit.covered += b.lost.difference(&a.lost).count() as u64;
        b.hit.covered += a.lost.difference(&b.lost).count() as u64;
        both_lost += a.lost.intersection(&b.lost).count();
        for (sum, collector) in hits.iter_mut().zip(&pair) {
            sum.add(&collector.hit);
        }
    });
    eprintln!("{hits:?} both_lost={both_lost}");
    // A few cases or a single one can't reach everything.
    if std::env::var("METRICS_FUZZ_SEED").is_err() && fuzz::iterations(CASES) >= CASES {
        assert!(expired > 0, "no backward restart crossed an expiry");
        for hit in &hits {
            assert!(hit.all(mode).iter().all(|count| *count >= 5), "{hits:?}");
        }
        assert!(mode.has_log() || both_lost > 0, "they never lost the same");
    }
}

#[test]
fn two_collectors_with_logs_lose_nothing() {
    two_collectors_owe_what_they_acknowledged("a_logged_pair", LOGGED);
}

#[test]
fn two_collectors_without_logs_lose_at_most_a_flush() {
    two_collectors_owe_what_they_acknowledged("a_doubled_pair", DOUBLED);
}

/// Bypass the host's early tick. Both expiry and byte pressure must meet
/// unflushed entries, even when the clock advances between writes.
#[test]
fn tight_windows_store_every_acknowledgement_once() {
    fuzz::cases("pinned windows", 8, |rng| {
        for events in [false, true] {
            let mut c = crate::recovery::bounded(512);
            c.window_ms = 100;
            c.flush_ms = 50;
            let mut engine = Engine::new(c, rng.next(), rng.next(), NOW).unwrap();
            let mut now = NOW;
            let mut all = BTreeMap::new();
            let mut expected = Vec::new();
            for id in 1..=24 {
                // The first step crosses the TTL, then issue a burst long
                // enough that the host must flush irrespective of age.
                now += if id == 2 || rng.one_in(7) { 101 } else { 1 };
                engine.advance_clock(now);
                let count = 1 + rng.below(500);
                let f = Frame::new(1, id);
                let f = if events {
                    f.event(id, now, "a", "start")
                } else {
                    f.delta(now, "a", "requests", count)
                };
                let mut e = Envelope::new(&system(1)).unwrap();
                e.push_frame(&f.encode()).unwrap();
                match engine.prepare(now, &e) {
                    Ok(_) => (),
                    Err(StoreError::Backpressure) => {
                        assert!(engine.needs_flush(now));
                        all.extend(crate::append::blocks(&mut engine));
                        engine.prepare(now, &e).unwrap();
                    }
                    Err(error) => panic!("batch {id}: {error:?}"),
                }
                engine.commit_append().unwrap();
                assert_eq!(engine.lost_now(), 0);
                assert!(engine.ring_bytes() <= c.max_ring_bytes);
                expected.push(if events { id } else { count });
            }
            assert!(engine.flushed() > 0);
            all.extend(crate::append::blocks(&mut engine));
            let stored = Stored::read(&all);
            let mut got: Vec<_> = if events {
                assert!(stored.events.values().all(|n| *n == 1));
                stored.events.keys().map(|id| id.5).collect()
            } else {
                stored
                    .of("requests")
                    .flat_map(|chunk| chunk.counts.iter().copied())
                    .collect()
            };
            got.sort_unstable();
            expected.sort_unstable();
            assert_eq!(got, expected);
        }
    });
}

#[test]
fn a_reader_can_start_while_the_flush_sink_is_down() {
    for at in [1, 2, 3, 4] {
        for loss in [Loss::Nothing, Loss::Answer] {
            let world = World::default();
            let mut d = world.open(small(LOGGED), NOW).unwrap();
            let past = NOW - HOUR;
            let f = Frame::new(1, 1)
                .delta(NOW, "a", "requests", 7)
                .delta(past, "a", "requests", 5)
                .delta(NOW, "b", "requests", 11);
            commit(&mut d, NOW, &system(1), &f.encode());
            world.arm(Some(Fault {
                at,
                loss,
                is_crash: false,
            }));
            assert!(d.flush(NOW).is_err());
            assert!(!d.engine().is_halted());
            assert!(d.engine().needs_flush(NOW));
            let writes = world.state().writes.len();
            world.arm(Some(Fault {
                at: 1,
                loss: Loss::Nothing,
                is_crash: false,
            }));
            let question = Question {
                scope: ScopeKind::Recursive,
                prefix: "a",
                ask: What::Increase("requests", SECOND),
                every_ms: SECOND,
                start_ms: past,
                end_ms: Some(NOW + SECOND),
                code: None,
            };
            let answer = d
                .query(question.plan(), question.range(), tiers(), NOW)
                .unwrap();
            let expected = [
                delta(past, "a", "requests", 5),
                delta(NOW, "a", "requests", 7),
            ];
            assert_eq!(Answer::of(&answer), question.answer(&expected));
            assert_eq!(world.state().writes.len(), writes);
            world.arm(None);
            d.flush(NOW).unwrap();
            assert_eq!(world.stored().total("requests"), 23);
        }
    }
}

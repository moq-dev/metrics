//! Independent flat reference ledger. Search every reachable small state
//! modulo ticket renaming, then run the same transitions at larger sizes.
use super::{Parity, Rng, alloc};
use metrics_server_core::Admission;
use std::collections::{HashSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Queued,
    Running,
    Held(usize),
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Add(u8),
    Next,
    Finish(usize, usize),
    Release(usize),
}

#[derive(Default)]
struct Model {
    jobs: Vec<(u64, u8, Phase)>,
    last: u64,
    turn: Option<u8>,
}

impl Model {
    fn usage(&self, who: Option<u8>) -> (usize, usize, usize) {
        let (mut count, mut running, mut retained) = (0, 0, 0);
        for &(_, tenant, phase) in &self.jobs {
            if who.is_some_and(|name| tenant != name) {
                continue;
            }
            count += 1;
            match phase {
                Phase::Running => running += 1,
                Phase::Held(n) => retained += n,
                Phase::Queued => {}
            }
        }
        (count, running, retained)
    }

    fn step(&mut self, real: &mut Admission, readers: usize, capacity: usize, step: Step) {
        let (count, active, bytes) = self.usage(None);
        let budget = 2 * (readers + 1);
        let ceiling = readers.max(2) - 1;
        match step {
            Step::Add(t) => {
                let (own, _, held) = self.usage(Some(t));
                let allowed = count < capacity
                    && own < capacity - usize::from(readers > 1)
                    && held + 4 <= budget;
                let got = real.submit(&t.to_string()).unwrap();
                if allowed {
                    self.last += 1;
                    self.jobs.push((self.last, t, Phase::Queued));
                    assert_eq!(got, self.last);
                } else {
                    assert_eq!(got, 0);
                }
            }
            Step::Next => {
                let chosen = self
                    .jobs
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, t, p))| {
                        let (_, busy, held) = self.usage(Some(*t));
                        *p == Phase::Queued
                            && active < readers
                            && busy < ceiling
                            && bytes + 2 * (active + 1) <= budget
                            && held + 2 * (busy + 2) <= budget
                    })
                    .min_by_key(|(_, (id, t, _))| (Some(*t) <= self.turn, *t, *id))
                    .map(|(i, _)| i);
                let expected = chosen.map_or(0, |i| {
                    self.turn = Some(self.jobs[i].1);
                    self.jobs[i].2 = Phase::Running;
                    self.jobs[i].0
                });
                assert_eq!(real.dispatch(), expected);
            }
            Step::Finish(i, n) => {
                let (id, _, phase) = &mut self.jobs[i];
                let allowed = *phase == Phase::Running && n <= 2;
                assert_eq!(real.finish(*id, n), allowed);
                if allowed {
                    *phase = Phase::Held(n);
                }
            }
            Step::Release(i) => {
                let (id, _, _) = self.jobs.remove(i);
                assert!(real.release(id));
                assert!(!real.release(id));
                assert!(!real.finish(id, 0));
            }
        }
        assert_eq!(real.outstanding(), self.jobs.len());
        assert_eq!(real.usage(None), self.usage(None));
        for t in 0..5 {
            let (count, running, retained) = self.usage(Some(t));
            assert_eq!(real.usage(Some(&t.to_string())), (count, running, retained));
            assert!(
                count <= capacity - usize::from(readers > 1)
                    && running <= ceiling
                    && retained + running * 2 <= budget - 2
            );
        }
    }
}

#[test]
fn all_queue_and_delivery_exits() {
    let mut seen = HashSet::new();
    let mut work = VecDeque::from([vec![]]);
    while let Some(path) = work.pop_front() {
        let mut model = Model::default();
        let mut real = Admission::new(2, 6, 2, 3, 3);
        for step in &path {
            model.step(&mut real, 2, 3, *step);
        }
        let key = (
            model.turn,
            model
                .jobs
                .iter()
                .map(|&(_, t, p)| (t, p))
                .collect::<Vec<_>>(),
        );
        if !seen.insert(key) {
            continue;
        }
        let mut steps = vec![Step::Add(0), Step::Add(1), Step::Next];
        for i in 0..model.jobs.len() {
            steps.push(Step::Release(i));
            steps.extend((0..=3).map(|n| Step::Finish(i, n)));
        }
        for step in steps {
            let mut next = path.clone();
            next.push(step);
            work.push_back(next);
        }
    }
    assert!(seen.len() > 100);
}

#[test]
fn seeded_queue_matches_flat_ledger() {
    let mut rng = Rng::new(0x1a_73);
    for readers in [1, 2, 4, 8] {
        let mut real = Admission::new(readers, 2 * (readers + 1), 2, 17, 17);
        let mut model = Model::default();
        for _ in 0..10000 {
            let count = model.jobs.len();
            let i = rng.below(count.max(1) as u64) as usize;
            let step = match rng.below(10) {
                0..=2 => Step::Add(rng.below(5) as u8),
                3..=5 => Step::Next,
                6..=7 if count > 0 => Step::Finish(i, rng.below(3) as usize),
                _ if count > 0 => Step::Release(i),
                _ => Step::Next,
            };
            model.step(&mut real, readers, 17, step);
        }
    }
}

#[test]
fn admission_refusal_is_atomic_and_release_is_allocation_free() {
    alloc::sweep(
        "new tenant",
        || {
            let mut queue = Admission::new(2, 6, 2, 8, 8);
            assert_eq!(queue.submit("b"), Some(1));
            queue
        },
        || (),
        |q, ()| q.submit("a").ok_or(()),
        |_| true,
        |q, answer| {
            let count = q.outstanding();
            let next = if answer.is_some() { q.dispatch() } else { 0 };
            (count, next, answer)
        },
    );
    let mut queue = Admission::new(1, 6, 2, 8, 8);
    for tenant in ["a", "a", "a"] {
        queue.submit(tenant).unwrap();
    }
    assert_eq!(queue.dispatch(), 1);
    assert_eq!(queue.submit("b"), Some(4));
    alloc::needs_no_memory(|| {
        assert!(queue.finish(1, 1));
        assert_eq!(queue.dispatch(), 4);
        for id in 1..=4 {
            assert!(queue.release(id));
        }
        assert_eq!(queue.outstanding(), 0);
    });
}

pub fn parity(parity: &mut Parity) {
    let mut queue = Admission::new(2, 6, 2, 4, 4);
    let mut bodies = Admission::new(0, 12, 4, 12, 4);
    let mut results = Vec::new();
    let mut steps = Vec::new();
    let mut rng = Rng::new(234);
    for _ in 0..500 {
        let op = rng.below(8) as u8;
        let ticket = rng.below(60) + 1;
        steps.extend([op, ticket as u8]);
        results.push(
            match op {
                0..=2 => queue.submit(&op.to_string()).unwrap(),
                3 => queue.dispatch(),
                4 => queue.finish(ticket, 1) as u64,
                5 => bodies
                    .reserve(&(ticket % 3).to_string(), (ticket % 5) as usize)
                    .unwrap(),
                6 => bodies.release(ticket) as u64,
                _ => queue.release(ticket) as u64,
            }
            .to_string(),
        );
    }
    parity.add("admission", &steps, &results.join(","));
}

#[test]
fn upload_shares_do_not_charge_a_neighbour_or_leak_on_oom() {
    alloc::sweep(
        "upload",
        || {
            let mut bodies = Admission::new(0, 32, 16, 32, 16);
            assert_eq!(bodies.reserve("a", 15), Some(1));
            bodies
        },
        || (),
        |b, ()| b.reserve("b", 16).ok_or(()),
        |_| true,
        |b, id| (b.outstanding(), id),
    );
    let mut bodies = Admission::new(0, 32, 16, 32, 16);
    assert_eq!(bodies.reserve("a", 15), Some(1));
    assert_eq!(bodies.reserve("a", 2), Some(0));
    assert_eq!(bodies.reserve("b", 16), Some(2));
    assert_eq!(bodies.reserve("a", 1), Some(3));
    assert_eq!(bodies.reserve("a", 1), Some(0));
    alloc::needs_no_memory(|| {
        assert!(bodies.release(1));
        assert!(!bodies.release(1));
        assert!(bodies.release(2));
        assert!(bodies.release(3));
    });
    assert_eq!(bodies.reserve("a", 16), Some(4));
    assert_eq!(bodies.reserve("b", 16), Some(5));
}

#[test]
fn writer_namespaces_count_prefixes_once() {
    let mut entries = Vec::new();
    let parse = |entries: &[String]| {
        metrics_server_core::auth_case(&format!(r#"{{"credentials":[{}]}}"#, entries.join(",")), "")
    };
    for i in 0..64 {
        for suffix in ["", "/api"] {
            entries.push(format!(
                r#"{{"token_sha256":"{:064x}","role":"tenant","scope":"t{i}{suffix}","push":true}}"#,
                entries.len()
            ));
        }
    }
    entries.push(format!(
        r#"{{"token_sha256":"{:064x}","role":"tenant","scope":"more","subscribe":true}}"#,
        entries.len()
    ));
    assert_eq!(parse(&entries), Some(0));
    entries.push(format!(
        r#"{{"token_sha256":"{:064x}","role":"tenant","scope":"more","push":true}}"#,
        entries.len()
    ));
    assert_eq!(parse(&entries), None);
    let revoked = format!(
        r#"{{"credentials":[{}],"revoked":["{:064x}"]}}"#,
        entries.join(","),
        entries.len() - 1
    );
    assert_eq!(metrics_server_core::auth_case(&revoked, ""), Some(0));
}

#[test]
fn a_neighbours_panels_can_queue_while_the_last_slot_drains() {
    let mut q = Admission::new(2, 8, 2, 16, 16);
    for id in 1..=3 {
        assert_eq!(q.submit("a"), Some(id));
        assert_eq!(q.dispatch(), id);
        assert!(q.finish(id, 2));
    }
    assert_eq!(q.submit("a"), Some(0));
    assert_eq!(q.submit("b"), Some(4));
    assert_eq!(q.dispatch(), 4);
    assert!(q.finish(4, 1));
    for id in 5..=12 {
        assert_eq!(q.submit("b"), Some(id));
    }
    for id in 5..=12 {
        assert_eq!(q.dispatch(), 0);
        assert!(q.release(id - 1));
        assert_eq!(q.dispatch(), id);
        assert!(q.finish(id, 1));
    }
    for id in [1, 2, 3, 12] {
        assert!(q.release(id));
    }
    assert_eq!(q.outstanding(), 0);
}

#[test]
fn seeded_body_reservations_match_a_flat_recount() {
    let mut rng = Rng::new(0x40_16_21);
    let mut bodies = Admission::new(0, 48, 16, 12, 4);
    let mut model = Model::default();
    for _ in 0..10000 {
        if !model.jobs.is_empty() && rng.below(5) < 2 {
            let i = rng.below(model.jobs.len() as u64) as usize;
            let id = model.jobs.remove(i).0;
            assert!(bodies.release(id));
            assert!(!bodies.release(id));
        } else {
            let tenant = rng.below(5) as u8;
            let bytes = rng.below(19) as usize;
            let (own, _, reserved) = model.usage(Some(tenant));
            let (all, _, retained) = model.usage(None);
            let got = bodies.reserve(&tenant.to_string(), bytes).unwrap();
            if own < 4 && all < 12 && reserved + bytes <= 16 && retained + bytes <= 48 {
                model.last += 1;
                model.jobs.push((model.last, tenant, Phase::Held(bytes)));
                assert_eq!(got, model.last);
            } else {
                assert_eq!(got, 0);
            }
        }
        assert_eq!(bodies.usage(None), model.usage(None));
        for tenant in 0..5 {
            assert_eq!(
                bodies.usage(Some(&tenant.to_string())),
                model.usage(Some(tenant))
            );
        }
    }
}

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ptr;

struct FailingAllocator;
thread_local! { static FAIL_ALLOCATIONS: Cell<bool> = const { Cell::new(false) }; }
unsafe impl GlobalAlloc for FailingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if FAIL_ALLOCATIONS.with(Cell::get) {
            ptr::null_mut()
        } else {
            unsafe { System.alloc(layout) }
        }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe {
            System.dealloc(ptr, layout);
        }
    }
}
#[global_allocator]
static ALLOCATOR: FailingAllocator = FailingAllocator;

use metrics_alert::{
    AlertAction, AlertHaMode, AlertRule, AlertState, Comparator, DataQuality, DeadMan, DedupKey,
    DispatchAction, DispatchQueue, EvaluatedSeries, Evaluator, Finite, HaAction, HaState,
    NotificationKind, NotifyError, OnIncompleteData, RetryState, build_payload,
    build_payload_state, build_payload_with_key,
};

fn finite(value: f64) -> Finite {
    Finite::from_bits(value.to_bits()).expect("test values are finite")
}
fn exact() -> DataQuality {
    DataQuality::exact()
}

fn rule(
    for_ms: u64,
    resolve: bool,
    maintenance: bool,
    incomplete: OnIncompleteData,
    repeat: u64,
) -> AlertRule {
    AlertRule::new(
        "cpu",
        "query/cpu",
        Comparator::Greater,
        finite(10.0),
        for_ms,
        resolve,
        maintenance,
        incomplete,
        "ops",
        repeat,
    )
    .expect("valid rule")
}
fn sample(value: Option<f64>, quality: DataQuality, maintenance: bool) -> EvaluatedSeries {
    EvaluatedSeries::new(7, value.map(finite), quality, maintenance)
}

#[test]
fn simulated_clock_covers_pending_flapping_hold_and_resolve() {
    let mut evaluator =
        Evaluator::new(rule(1_000, true, true, OnIncompleteData::Hold, 5_000), 8).unwrap();
    let high = sample(Some(12.0), exact(), false);
    assert!(evaluator.tick(0, &[high]).unwrap().is_empty());
    assert_eq!(evaluator.state(7), Some(AlertState::Pending));
    assert!(evaluator.tick(999, &[high]).unwrap().is_empty());
    let firing = evaluator.tick(1_000, &[high]).unwrap();
    assert_eq!(firing[0].action(), AlertAction::Started);
    assert!(firing[0].notification());
    let healthy = sample(Some(1.0), exact(), false);
    let resolved = evaluator.tick(1_100, &[healthy]).unwrap();
    assert_eq!(resolved[0].state(), AlertState::Resolved);
    assert!(resolved[0].notification());
    assert_eq!(evaluator.state(7), None);
    // A flap starts a fresh `for` window instead of inheriting the old start.
    assert!(evaluator.tick(2_000, &[high]).unwrap().is_empty());
    assert_eq!(evaluator.starts_at(7), Some(2_000));
}

#[test]
fn incomplete_data_never_silently_resolves_and_modes_are_explicit() {
    let incomplete = sample(Some(1.0), DataQuality::type_mismatch_skipped(), false);
    let mut hold = Evaluator::new(rule(0, true, false, OnIncompleteData::Hold, 0), 4).unwrap();
    assert_eq!(
        hold.tick(0, &[sample(Some(12.0), exact(), false)]).unwrap()[0].state(),
        AlertState::Firing
    );
    let held = hold.tick(1, &[incomplete]).unwrap();
    assert_eq!(held[0].state(), AlertState::Held);
    assert!(!held[0].notification());
    assert!(held[0].quality() == DataQuality::type_mismatch_skipped());
    let recovered = hold.tick(2, &[sample(Some(1.0), exact(), false)]).unwrap();
    assert_eq!(recovered[0].action(), AlertAction::Resolved);
    assert!(recovered[0].notification());

    let mut alert = Evaluator::new(rule(0, true, false, OnIncompleteData::Alert, 0), 4).unwrap();
    let fired = alert
        .tick(
            0,
            &[sample(
                Some(1.0),
                DataQuality::type_mismatch_skipped(),
                false,
            )],
        )
        .unwrap();
    assert_eq!(fired[0].state(), AlertState::Firing);

    let mut anyway =
        Evaluator::new(rule(0, true, false, OnIncompleteData::EvaluateAnyway, 0), 4).unwrap();
    assert!(
        anyway
            .tick(
                0,
                &[sample(
                    Some(1.0),
                    DataQuality::type_mismatch_skipped(),
                    false
                )]
            )
            .unwrap()
            .is_empty()
    );
    let degraded = anyway
        .tick(
            1,
            &[sample(Some(12.0), DataQuality::late_or_lagged(), false)],
        )
        .unwrap();
    assert_eq!(degraded[0].state(), AlertState::Firing);
    let mut missing = Evaluator::new(rule(0, true, false, OnIncompleteData::Hold, 0), 4).unwrap();
    let first = missing
        .tick(0, &[sample(Some(12.0), exact(), false)])
        .unwrap();
    assert_eq!(first[0].state(), AlertState::Firing);
    let held_missing = missing.tick(1, &[sample(None, exact(), false)]).unwrap();
    assert_eq!(held_missing[0].state(), AlertState::Held);
    let ended = missing
        .tick(2, &[EvaluatedSeries::end_of_series(7, exact())])
        .unwrap();
    assert_eq!(ended[0].action(), AlertAction::Resolved);
    assert!(ended[0].notification());
    assert_eq!(missing.active_count(), 0);

    let mut maintenance =
        Evaluator::new(rule(0, true, true, OnIncompleteData::EvaluateAnyway, 0), 4).unwrap();
    assert!(
        maintenance
            .tick(0, &[sample(Some(12.0), exact(), true)])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn repeat_interval_and_bounded_capacity_are_deterministic() {
    let mut atomic =
        Evaluator::new(rule(0, true, false, OnIncompleteData::EvaluateAnyway, 0), 1).unwrap();
    let a = sample(Some(12.0), exact(), false);
    let b = EvaluatedSeries::new(8, Some(finite(12.0)), exact(), false);
    let atomic_events = atomic.tick(0, &[a, b]).unwrap();
    assert_eq!(atomic_events.len(), 1);
    assert_eq!(atomic.shed_count(), 1);
    assert_eq!(atomic.active_count(), 1);
    let atomic_clear = atomic
        .tick(1, &[sample(Some(1.0), exact(), false)])
        .unwrap();
    assert!(atomic_clear[0].notification());

    let mut evaluator = Evaluator::new(
        rule(0, true, false, OnIncompleteData::EvaluateAnyway, 1_000),
        1,
    )
    .unwrap();
    let high = sample(Some(12.0), exact(), false);
    assert_eq!(
        evaluator.tick(0, &[high]).unwrap()[0].action(),
        AlertAction::Started
    );
    assert!(evaluator.tick(999, &[high]).unwrap().is_empty());
    assert_eq!(
        evaluator.tick(1_000, &[high]).unwrap()[0].action(),
        AlertAction::Repeated
    );
    let other = EvaluatedSeries::new(8, Some(finite(12.0)), exact(), false);
    assert!(evaluator.tick(1_001, &[other]).unwrap().is_empty());
    assert_eq!(evaluator.shed_count(), 1);
    assert_eq!(evaluator.active_count(), 1);
}

#[test]
fn ha_promotion_yields_on_recovery_and_dead_man_is_clock_driven() {
    let mode = AlertHaMode::standby("peer").unwrap();
    let mut ha = HaState::new(mode, 100).unwrap();
    assert_eq!(ha.tick(0), HaAction::Suppress);
    assert_eq!(ha.receive_primary_heartbeat(10), HaAction::Suppress);
    assert_eq!(ha.receive_primary_heartbeat(5), HaAction::Suppress);
    assert_eq!(ha.last_primary_heartbeat(), Some(10));
    assert_eq!(ha.tick(20), HaAction::Suppress);
    assert_eq!(ha.tick(109), HaAction::Suppress);
    assert_eq!(ha.tick(110), HaAction::Promoted);
    assert_eq!(ha.tick(111), HaAction::Emit);
    assert_eq!(ha.receive_primary_heartbeat(111), HaAction::Yielded);
    assert!(AlertHaMode::standalone().eq(&AlertHaMode::standalone()));
    assert!(AlertHaMode::primary("peer").is_ok());
    let key = DedupKey::new("cpu", 7, 1000).unwrap();
    assert_eq!(key.rule_id(), "cpu");
    assert_eq!(key.fingerprint(), 7);
    assert_eq!(key.starts_at(), 1000);
    assert_eq!(
        key.token().as_deref(),
        Some("v1:0000000000000007:00000000000003e8:cpu")
    );
    assert_eq!(
        DedupKey::new("zero", 0, 0).unwrap().token().as_deref(),
        Some("v1:0000000000000000:0000000000000000:zero")
    );
    assert_eq!(
        DedupKey::new("max", u64::MAX, u64::MAX)
            .unwrap()
            .token()
            .as_deref(),
        Some("v1:ffffffffffffffff:ffffffffffffffff:max")
    );
    assert_ne!(
        key.token(),
        DedupKey::new("memory", 7, 1000).unwrap().token()
    );
    assert_ne!(key.token(), DedupKey::new("cpu", 8, 1000).unwrap().token());
    assert_ne!(key.token(), DedupKey::new("cpu", 7, 1001).unwrap().token());

    let mut dead = DeadMan::new(1_000).unwrap();
    assert!(dead.tick(0));
    assert!(!dead.tick(999));
    assert!(dead.tick(1_000));
}

#[test]
fn grouping_and_standby_replay_emit_one_page_per_group() {
    let mut grouped = Evaluator::new(
        rule(0, true, false, OnIncompleteData::EvaluateAnyway, 100),
        4,
    )
    .unwrap();
    let first = sample(Some(12.0), exact(), false);
    let second = EvaluatedSeries::new(8, Some(finite(12.0)), exact(), false);
    let started = grouped.tick(0, &[first, second]).unwrap();
    assert_eq!(started.len(), 2);
    assert_eq!(
        started.iter().filter(|event| event.notification()).count(),
        1
    );
    let repeated = grouped.tick(100, &[first, second]).unwrap();
    assert_eq!(
        repeated.iter().filter(|event| event.notification()).count(),
        1
    );
    let third = EvaluatedSeries::new(9, Some(finite(12.0)), exact(), false);
    let mut storm =
        Evaluator::new(rule(0, true, false, OnIncompleteData::EvaluateAnyway, 0), 8).unwrap();
    let started = storm.tick(0, &[first, second, third]).unwrap();
    assert_eq!(
        started.iter().filter(|event| event.notification()).count(),
        1
    );
    for at in 1..=3 {
        assert!(storm.tick(at, &[first, second, third]).unwrap().is_empty());
    }
    let healthy = sample(Some(1.0), exact(), false);
    let healthy_second = EvaluatedSeries::new(8, Some(finite(1.0)), exact(), false);
    let healthy_third = EvaluatedSeries::new(9, Some(finite(1.0)), exact(), false);
    let cleared = storm
        .tick(4, &[healthy, healthy_second, healthy_third])
        .unwrap();
    assert_eq!(
        cleared.iter().filter(|event| event.notification()).count(),
        1
    );
    assert_eq!(cleared[2].incident_fingerprint(), 7);

    let mut standby =
        Evaluator::new(rule(0, true, false, OnIncompleteData::EvaluateAnyway, 0), 4).unwrap();
    let suppressed = standby.tick_owned(0, &[first], false).unwrap();
    assert_eq!(suppressed[0].state(), AlertState::Firing);
    assert!(!suppressed[0].notification());
    let replayed = standby.replay_firing(100, None).unwrap();
    assert_eq!(replayed.len(), 1);
    assert!(replayed[0].notification());
    let mut recovered =
        Evaluator::new(rule(0, true, false, OnIncompleteData::EvaluateAnyway, 0), 4).unwrap();
    recovered.tick_owned(0, &[first], false).unwrap();
    assert!(recovered.replay_firing(100, Some(0)).unwrap().is_empty());
    assert!(
        recovered
            .tick_owned(101, &[first], true)
            .unwrap()
            .is_empty()
    );
    let recovered_clear = recovered
        .tick_owned(102, &[sample(Some(1.0), exact(), false)], true)
        .unwrap();
    assert_eq!(recovered_clear[0].action(), AlertAction::Resolved);
    assert!(recovered_clear[0].notification());
    let mut replay_group =
        Evaluator::new(rule(0, true, false, OnIncompleteData::EvaluateAnyway, 0), 8).unwrap();
    replay_group
        .tick_owned(0, &[first, second, third], false)
        .unwrap();
    let replay_group_events = replay_group.replay_firing(100, None).unwrap();
    assert_eq!(replay_group_events.len(), 1);
    assert!(
        replay_group
            .tick_owned(101, &[first, second, third], true)
            .unwrap()
            .is_empty()
    );

    let mut aligned = Evaluator::new(
        rule(1_000, true, false, OnIncompleteData::EvaluateAnyway, 0),
        4,
    )
    .unwrap();
    let observed = EvaluatedSeries::with_timestamp(7, Some(finite(12.0)), exact(), false, 1_000);
    aligned.tick(1_007, &[observed]).unwrap();
    assert_eq!(aligned.starts_at(7), Some(1_000));
}

#[test]
fn payload_builders_and_retry_backoff_are_bounded() {
    let payload_key = DedupKey::new("cpu", 7, 1_000).unwrap();
    for kind in [
        NotificationKind::Discord,
        NotificationKind::EmailSmtp,
        NotificationKind::PagerDuty,
        NotificationKind::IncidentIo,
        NotificationKind::JsonWebhook,
    ] {
        let payload = match kind {
            NotificationKind::PagerDuty | NotificationKind::IncidentIo => build_payload_with_key(
                kind,
                "https://example.invalid",
                "title",
                "body",
                "alerts@example.invalid",
                "Mon, 29 Dec 2026 12:00:00 +0000",
                true,
                &payload_key,
                1024,
            )
            .unwrap(),
            _ => build_payload(kind, "https://example.invalid", "title", "body", 1024).unwrap(),
        };
        assert!(payload.len() <= 1024);
        assert!(!payload.content_type().is_empty());
    }
    let discord = build_payload(
        NotificationKind::Discord,
        "dest",
        "title",
        "line\nnext",
        1024,
    )
    .unwrap();
    assert_eq!(discord.body(), "{\"content\":\"title\\nline\\nnext\"}");
    let pager = build_payload_with_key(
        NotificationKind::PagerDuty,
        "route",
        "title",
        "body",
        "alerts@example.invalid",
        "Mon, 29 Dec 2026 12:00:00 +0000",
        true,
        &payload_key,
        1024,
    )
    .unwrap();
    assert!(pager.body().contains("\"routing_key\":\"route\""));
    assert!(pager.body().contains("\"event_action\":\"trigger\""));
    assert!(
        pager
            .body()
            .contains("\"dedup_key\":\"v1:0000000000000007:00000000000003e8:cpu\"")
    );
    let pager_resolved = build_payload_with_key(
        NotificationKind::PagerDuty,
        "route",
        "title",
        "body",
        "alerts@invalid.example",
        "Mon, 29 Dec 2026 12:00:00 +0000",
        false,
        &payload_key,
        1024,
    )
    .unwrap();
    assert!(
        pager_resolved
            .body()
            .contains("\"event_action\":\"resolve\"")
    );
    let incident = build_payload_with_key(
        NotificationKind::IncidentIo,
        "alert-key",
        "title",
        "body",
        "alerts@example.invalid",
        "Mon, 29 Dec 2026 12:00:00 +0000",
        true,
        &payload_key,
        1024,
    )
    .unwrap();
    assert!(
        incident
            .body()
            .contains("\"deduplication_key\":\"v1:0000000000000007:00000000000003e8:cpu\"")
    );
    let incident_resolved = build_payload_with_key(
        NotificationKind::IncidentIo,
        "alert-key",
        "title",
        "body",
        "alerts@invalid.example",
        "Mon, 29 Dec 2026 12:00:00 +0000",
        false,
        &payload_key,
        1024,
    )
    .unwrap();
    assert!(incident_resolved.body().contains("\"status\":\"resolved\""));
    let email = build_payload_state(
        NotificationKind::EmailSmtp,
        "oncall@example.invalid",
        "CPU élevé",
        "line\nnext",
        "alerts@example.invalid",
        "Mon, 29 Dec 2026 12:00:00 +0000",
        true,
        1024,
    )
    .unwrap();
    assert!(email.body().contains("From: alerts@example.invalid\r\n"));
    assert!(
        email
            .body()
            .contains("Date: Mon, 29 Dec 2026 12:00:00 +0000\r\n")
    );
    assert!(email.body().contains("Subject: =?UTF-8?B?"));
    assert!(email.body().contains("\r\n\r\nline\r\nnext"));
    let key = DedupKey::new("cpu", 7, 1_000).unwrap();
    let keyed = build_payload_with_key(
        NotificationKind::PagerDuty,
        "route",
        "title",
        "body",
        "alerts@invalid.example",
        "Mon, 29 Dec 2026 12:00:00 +0000",
        true,
        &key,
        1024,
    )
    .unwrap();
    assert!(
        keyed
            .body()
            .contains("v1:0000000000000007:00000000000003e8:cpu")
    );
    assert!(!keyed.body().contains("\"dedup_key\":\"route\""));
    assert!(
        build_payload(
            NotificationKind::JsonWebhook,
            "dest",
            "title",
            &"x".repeat(100),
            32
        )
        .is_err()
    );
    let escaped =
        build_payload(NotificationKind::JsonWebhook, "dest", "a\"b", "c\\d", 128).unwrap();
    assert_eq!(escaped.body(), "{\"title\":\"a\\\"b\",\"body\":\"c\\\\d\"}");

    let payload =
        build_payload(NotificationKind::JsonWebhook, "dest", "title", "body", 1024).unwrap();
    let mut queue = DispatchQueue::new(2, 100, 250).unwrap();
    queue.enqueue(1, payload, 0).unwrap();
    assert_eq!(queue.pending(), 1);
    assert_eq!(queue.due(0), Some(1));
    assert_eq!(queue.state(1), Some(RetryState::InFlight));
    assert_eq!(queue.complete(1, 0, false), DispatchAction::RetryScheduled);
    assert_eq!(queue.attempts(1), Some(1));
    assert_eq!(queue.next_at(1), Some(200));
    assert_eq!(queue.due(199), None);
    assert_eq!(queue.due(200), Some(1));
    assert_eq!(
        queue.complete(1, 200, false),
        DispatchAction::RetryScheduled
    );
    assert_eq!(queue.next_at(1), Some(450)); // capped at 250ms after the attempt
    assert_eq!(queue.due(450), Some(1));
    assert_eq!(queue.complete(1, 450, true), DispatchAction::Delivered);
    assert_eq!(queue.remove(1), true);
    assert_eq!(queue.len(), 0);
    assert_eq!(queue.pending(), 0);
    let mut ordered = DispatchQueue::new(2, 100, 250).unwrap();
    ordered
        .enqueue(
            1,
            build_payload(NotificationKind::JsonWebhook, "d", "t", "b", 128).unwrap(),
            100,
        )
        .unwrap();
    ordered
        .enqueue(
            2,
            build_payload(NotificationKind::JsonWebhook, "d", "t", "b", 128).unwrap(),
            0,
        )
        .unwrap();
    assert_eq!(ordered.due(0), Some(2));
    assert!(
        queue
            .enqueue(
                2,
                build_payload(NotificationKind::Discord, "d", "t", "b", 128).unwrap(),
                0
            )
            .is_ok()
    );
    assert!(
        queue
            .enqueue(
                2,
                build_payload(NotificationKind::Discord, "d", "t", "b", 128).unwrap(),
                0
            )
            .is_err()
    );
    assert!(
        queue
            .enqueue(
                3,
                build_payload(NotificationKind::Discord, "d", "t", "b", 128).unwrap(),
                0
            )
            .is_ok()
    );
    assert!(
        queue
            .enqueue(
                4,
                build_payload(NotificationKind::Discord, "d", "t", "b", 128).unwrap(),
                0
            )
            .is_err()
    );
}

#[test]
fn provider_keys_preserve_identity_and_boundaries() {
    let special = "a:b\"c\\d-é";
    let key = DedupKey::new(special, 0x0123, 0x4567).unwrap();
    let token = key.token().unwrap();
    assert_eq!(token, "v1:0000000000000123:0000000000004567:a:b\"c\\d-é");
    for kind in [NotificationKind::PagerDuty, NotificationKind::IncidentIo] {
        let trigger = build_payload_with_key(
            kind, "route", "title", "body", "from", "date", true, &key, 4096,
        )
        .unwrap();
        let resolve = build_payload_with_key(
            kind, "route", "title", "body", "from", "date", false, &key, 4096,
        )
        .unwrap();
        let escaped = "v1:0000000000000123:0000000000004567:a:b\\\"c\\\\d-é";
        assert!(trigger.body().contains(escaped));
        assert!(resolve.body().contains(escaped));
    }

    let ascii_218 = "a".repeat(218);
    let utf8_218 = "é".repeat(109);
    for id in [&ascii_218, &utf8_218] {
        let key = DedupKey::new(id, 1, 2).unwrap();
        assert_eq!(key.token().unwrap().len(), 255);
        for kind in [NotificationKind::PagerDuty, NotificationKind::IncidentIo] {
            assert!(
                build_payload_with_key(
                    kind, "route", "title", "body", "from", "date", true, &key, 4096
                )
                .is_ok()
            );
            assert!(
                build_payload_with_key(
                    kind, "route", "title", "body", "from", "date", false, &key, 4096
                )
                .is_ok()
            );
        }
    }
    let id_219 = "a".repeat(219);
    let oversized = DedupKey::new(&id_219, 1, 2).unwrap();
    assert_eq!(oversized.token().unwrap().len(), 256);
    for kind in [NotificationKind::PagerDuty, NotificationKind::IncidentIo] {
        assert!(matches!(
            build_payload_with_key(
                kind, "route", "title", "body", "from", "date", true, &oversized, 4096
            ),
            Err(NotifyError::Limit)
        ));
    }
    for kind in [
        NotificationKind::Discord,
        NotificationKind::EmailSmtp,
        NotificationKind::JsonWebhook,
    ] {
        assert!(
            build_payload_with_key(
                kind, "route", "title", "body", "from", "date", true, &oversized, 4096
            )
            .is_ok()
        );
    }
    assert!(
        AlertRule::new(
            &"a".repeat(256),
            "query",
            Comparator::Greater,
            finite(1.0),
            0,
            true,
            false,
            OnIncompleteData::Hold,
            "group",
            0
        )
        .is_ok()
    );
    assert!(DedupKey::new(&"a".repeat(256), 1, 2).is_ok());
}

#[test]
fn allocation_failure_preserves_single_and_multi_sample_state() {
    let mut evaluator =
        Evaluator::new(rule(0, true, false, OnIncompleteData::EvaluateAnyway, 0), 2).unwrap();
    let first = sample(Some(12.0), exact(), false);
    FAIL_ALLOCATIONS.with(|flag| flag.set(true));
    assert!(evaluator.tick_owned(0, &[first], true).is_err());
    FAIL_ALLOCATIONS.with(|flag| flag.set(false));
    assert_eq!(evaluator.active_count(), 0);
    assert!(evaluator.tick(0, &[first]).unwrap()[0].notification());

    let mut pending = Evaluator::new(
        rule(1_000, true, false, OnIncompleteData::EvaluateAnyway, 0),
        2,
    )
    .unwrap();
    assert!(pending.tick(0, &[first]).unwrap().is_empty());
    let second = EvaluatedSeries::new(8, Some(finite(12.0)), exact(), false);
    FAIL_ALLOCATIONS.with(|flag| flag.set(true));
    assert!(pending.tick_owned(1_000, &[first, second], true).is_err());
    FAIL_ALLOCATIONS.with(|flag| flag.set(false));
    assert_eq!(pending.state(7), Some(AlertState::Pending));
    assert_eq!(pending.state(8), None);
    let retried = pending.tick_owned(1_000, &[first, second], true).unwrap();
    assert_eq!(retried[0].action(), AlertAction::Started);
    assert_eq!(pending.state(7), Some(AlertState::Firing));
    assert_eq!(pending.state(8), Some(AlertState::Pending));
}

#[test]
fn sorted_tables_cover_empty_duplicate_capacity_expiration_and_replay_order() {
    let payload = || build_payload(NotificationKind::JsonWebhook, "d", "t", "b", 128).unwrap();
    let mut queue = DispatchQueue::new(2, 10, 100).unwrap();
    assert_eq!(queue.due(0), None);
    queue.enqueue(9, payload(), 0).unwrap();
    queue.enqueue(3, payload(), 0).unwrap();
    assert_eq!(queue.due(0), Some(3));
    assert_eq!(queue.due(0), Some(9));
    assert!(queue.enqueue(9, payload(), 0).is_err());
    assert!(queue.enqueue(11, payload(), 0).is_err());

    let mut evaluator =
        Evaluator::new(rule(0, true, false, OnIncompleteData::EvaluateAnyway, 0), 3).unwrap();
    let high9 = EvaluatedSeries::new(9, Some(finite(12.0)), exact(), false);
    let high3 = EvaluatedSeries::new(3, Some(finite(12.0)), exact(), false);
    let high7 = EvaluatedSeries::new(7, Some(finite(12.0)), exact(), false);
    evaluator
        .tick_owned(0, &[high9, high3, high7], false)
        .unwrap();
    let replay = evaluator.replay_firing(1, None).unwrap();
    assert_eq!(replay.len(), 1);
    assert_eq!(replay[0].fingerprint(), 3);
    assert_eq!(evaluator.state(9), Some(AlertState::Firing));
    let ended = EvaluatedSeries::end_of_series(3, exact());
    let resolved = evaluator.tick(2, &[ended]).unwrap();
    assert_eq!(resolved[0].fingerprint(), 3);
    assert_eq!(evaluator.active_count(), 2);
}

#[test]
fn interpreter_replay_is_stable() {
    assert_eq!(metrics_alert::replay_cases(&[]), 0);
}

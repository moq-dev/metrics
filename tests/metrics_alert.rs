#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use metrics_alert::{
    AlertAction, AlertError, AlertEvent, AlertHaMode, AlertRule, AlertState, Comparator,
    DataQuality, DeadMan, DedupKey, DispatchAction, DispatchQueue, EvaluatedSeries, Evaluator,
    Finite, HaAction, HaError, HaState, NotificationKind, NotifyError, OnIncompleteData,
    RetryState, build_payload, build_payload_state, build_payload_with_key,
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
    assert_eq!(ha.tick(10), HaAction::Suppress);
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
        true,
        1024,
    )
    .unwrap();
    assert_eq!(email.destination(), "oncall@example.invalid");
    assert_eq!(email.subject(), "CPU élevé");
    assert_eq!(email.body(), "line\nnext");
    assert!(email.firing());
    assert_eq!(email.content_type(), "text/plain; charset=utf-8");
    let key = DedupKey::new("cpu", 7, 1_000).unwrap();
    let keyed = build_payload_with_key(
        NotificationKind::PagerDuty,
        "route",
        "title",
        "body",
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
        let trigger =
            build_payload_with_key(kind, "route", "title", "body", true, &key, 4096).unwrap();
        let resolve =
            build_payload_with_key(kind, "route", "title", "body", false, &key, 4096).unwrap();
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
                build_payload_with_key(kind, "route", "title", "body", true, &key, 4096).is_ok()
            );
            assert!(
                build_payload_with_key(kind, "route", "title", "body", false, &key, 4096).is_ok()
            );
        }
    }
    let id_219 = "a".repeat(219);
    let oversized = DedupKey::new(&id_219, 1, 2).unwrap();
    assert_eq!(oversized.token().unwrap().len(), 256);
    for kind in [NotificationKind::PagerDuty, NotificationKind::IncidentIo] {
        assert!(matches!(
            build_payload_with_key(kind, "route", "title", "body", true, &oversized, 4096),
            Err(NotifyError::Limit)
        ));
    }
    for kind in [
        NotificationKind::Discord,
        NotificationKind::EmailSmtp,
        NotificationKind::JsonWebhook,
    ] {
        assert!(
            build_payload_with_key(kind, "route", "title", "body", true, &oversized, 4096).is_ok()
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
    let without_memory = |evaluator: &mut Evaluator, now_ms, series: &[EvaluatedSeries]| {
        let tick = || evaluator.tick_owned(now_ms, series, true).err();
        assert_eq!(
            alloc::refuse(0, alloc::Refusal::Onward, tick).0,
            Some(AlertError::Allocation)
        );
    };
    without_memory(&mut evaluator, 0, &[first]);
    assert_eq!(evaluator.active_count(), 0);
    assert!(evaluator.tick(0, &[first]).unwrap()[0].notification());

    let mut pending = Evaluator::new(
        rule(1_000, true, false, OnIncompleteData::EvaluateAnyway, 0),
        2,
    )
    .unwrap();
    assert!(pending.tick(0, &[first]).unwrap().is_empty());
    let second = EvaluatedSeries::new(8, Some(finite(12.0)), exact(), false);
    without_memory(&mut pending, 1_000, &[first, second]);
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
fn regression_group_order_replay_and_held_recovery() {
    let first = sample(Some(12.0), exact(), false);
    let late = EvaluatedSeries::new(8, Some(finite(12.0)), exact(), false);
    for repeat in [0, 100] {
        let mut evaluator = Evaluator::new(
            rule(0, true, false, OnIncompleteData::EvaluateAnyway, repeat),
            8,
        )
        .unwrap();
        assert_eq!(
            evaluator.tick(0, &[first]).unwrap()[0].action(),
            AlertAction::Started
        );
        let joined = evaluator.tick(10, &[late]).unwrap();
        assert_eq!(joined.len(), 1);
        assert_eq!(joined[0].action(), AlertAction::Started);
        assert!(!joined[0].notification());
        assert!(evaluator.tick(11, &[late]).unwrap().is_empty());
        if repeat != 0 {
            let repeated = evaluator.tick(100, &[first, late]).unwrap();
            assert_eq!(
                repeated
                    .iter()
                    .filter(|event| event.action() == AlertAction::Repeated)
                    .count(),
                1
            );
            assert!(repeated.iter().any(|event| event.notification()));
        }
    }

    let mut suppressed_repeat = Evaluator::new(
        rule(0, true, false, OnIncompleteData::EvaluateAnyway, 100),
        4,
    )
    .unwrap();
    suppressed_repeat.tick(0, &[first]).unwrap();
    let suppressed = suppressed_repeat.tick_owned(100, &[first], false).unwrap();
    assert_eq!(suppressed[0].action(), AlertAction::Repeated);
    assert!(!suppressed[0].notification());
    let replayed_repeat = suppressed_repeat.replay_firing(101, None).unwrap();
    assert_eq!(replayed_repeat.len(), 1);
    assert_eq!(replayed_repeat[0].action(), AlertAction::Repeated);
    assert!(replayed_repeat[0].notification());

    let mut duplicate_end =
        Evaluator::new(rule(0, true, false, OnIncompleteData::EvaluateAnyway, 0), 4).unwrap();
    let duplicate_end_events = duplicate_end
        .tick(0, &[first, EvaluatedSeries::end_of_series(7, exact())])
        .unwrap();
    assert_eq!(duplicate_end_events.len(), 2);
    assert_eq!(duplicate_end_events[1].action(), AlertAction::Resolved);
    assert_eq!(duplicate_end.active_count(), 0);

    let mut duplicate_healthy =
        Evaluator::new(rule(0, true, false, OnIncompleteData::EvaluateAnyway, 0), 4).unwrap();
    let duplicate_healthy_events = duplicate_healthy
        .tick(0, &[first, sample(Some(1.0), exact(), false)])
        .unwrap();
    assert_eq!(duplicate_healthy_events.len(), 2);
    assert_eq!(duplicate_healthy_events[1].action(), AlertAction::Resolved);
    assert_eq!(duplicate_healthy.active_count(), 0);

    let mut replay = Evaluator::new(
        rule(0, true, false, OnIncompleteData::EvaluateAnyway, 100),
        8,
    )
    .unwrap();
    replay.tick_owned(11, &[first], false).unwrap();
    assert!(replay.replay_firing(10, Some(10)).unwrap().is_empty());
    assert_eq!(replay.replay_firing(11, Some(10)).unwrap().len(), 1);

    let mut mixed =
        Evaluator::new(rule(0, true, false, OnIncompleteData::EvaluateAnyway, 0), 8).unwrap();
    mixed.tick_owned(0, &[first], false).unwrap();
    mixed.tick_owned(20, &[late], false).unwrap();
    let mixed_replay = mixed.replay_firing(20, Some(10)).unwrap();
    assert!(mixed_replay.is_empty());
    assert!(mixed.replay_firing(21, None).unwrap().is_empty());
    let clears = mixed
        .tick(
            22,
            &[
                EvaluatedSeries::end_of_series(7, exact()),
                EvaluatedSeries::end_of_series(8, exact()),
            ],
        )
        .unwrap();
    assert!(!clears[0].notification());
    assert!(clears[1].notification());
    assert_eq!(clears[1].incident_fingerprint(), 7);
    assert_eq!(clears[1].incident_starts_at(), 0);
    assert!(mixed.tick(23, &[late]).unwrap()[0].notification());

    let mut held = Evaluator::new(rule(0, false, false, OnIncompleteData::Hold, 0), 4).unwrap();
    held.tick(0, &[first]).unwrap();
    assert_eq!(
        held.tick(
            1,
            &[sample(
                Some(12.0),
                DataQuality::type_mismatch_skipped(),
                false
            )]
        )
        .unwrap()[0]
            .state(),
        AlertState::Held
    );
    let restored = held.tick(2, &[sample(Some(1.0), exact(), false)]).unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].state(), AlertState::Firing);
    assert_eq!(restored[0].action(), AlertAction::Resumed);
    assert_eq!(held.state(7), Some(AlertState::Firing));

    let held_again = held
        .tick(
            3,
            &[sample(
                Some(12.0),
                DataQuality::type_mismatch_skipped(),
                false,
            )],
        )
        .unwrap();
    assert_eq!(held_again[0].state(), AlertState::Held);
    let resumed_breach = held.tick(4, &[sample(Some(12.0), exact(), false)]).unwrap();
    assert_eq!(resumed_breach[0].state(), AlertState::Firing);
    assert_eq!(resumed_breach[0].action(), AlertAction::Resumed);

    let mut held_pending =
        Evaluator::new(rule(1000, true, false, OnIncompleteData::Hold, 0), 4).unwrap();
    held_pending.tick(0, &[first]).unwrap();
    held_pending
        .tick(
            100,
            &[sample(
                Some(12.0),
                DataQuality::type_mismatch_skipped(),
                false,
            )],
        )
        .unwrap();
    let pending_clear = held_pending
        .tick(200, &[sample(Some(1.0), exact(), false)])
        .unwrap();
    assert_eq!(pending_clear.len(), 1);
    assert_eq!(pending_clear[0].state(), AlertState::Resolved);
    assert_eq!(pending_clear[0].action(), AlertAction::Resolved);
    assert!(!pending_clear[0].notification());
    assert_eq!(held_pending.active_count(), 0);
    held_pending.tick(1000, &[first]).unwrap();
    let pending_started = held_pending.tick(2000, &[first]).unwrap();
    assert_eq!(pending_started[0].action(), AlertAction::Started);
    assert!(pending_started[0].notification());

    let mut pending_resume =
        Evaluator::new(rule(1000, true, false, OnIncompleteData::Hold, 0), 4).unwrap();
    pending_resume.tick(0, &[first]).unwrap();
    pending_resume
        .tick(
            100,
            &[sample(
                Some(12.0),
                DataQuality::type_mismatch_skipped(),
                false,
            )],
        )
        .unwrap();
    let pending_breach = pending_resume.tick(200, &[first]).unwrap();
    assert_eq!(pending_breach[0].state(), AlertState::Pending);
    assert_eq!(pending_breach[0].action(), AlertAction::Resumed);
    assert!(!pending_breach[0].notification());
    let pending_started_after_resume = pending_resume.tick(1000, &[first]).unwrap();
    assert_eq!(
        pending_started_after_resume[0].action(),
        AlertAction::Started
    );
    assert!(pending_started_after_resume[0].notification());

    let mut pending_end =
        Evaluator::new(rule(1000, true, false, OnIncompleteData::Hold, 0), 4).unwrap();
    pending_end.tick(0, &[first]).unwrap();
    pending_end
        .tick(
            100,
            &[sample(
                Some(12.0),
                DataQuality::type_mismatch_skipped(),
                false,
            )],
        )
        .unwrap();
    let pending_expired = pending_end
        .tick(200, &[EvaluatedSeries::end_of_series(7, exact())])
        .unwrap();
    assert_eq!(pending_expired[0].state(), AlertState::Resolved);
    assert_eq!(pending_expired[0].action(), AlertAction::Resolved);
    assert!(!pending_expired[0].notification());

    let mut held_standby =
        Evaluator::new(rule(0, true, false, OnIncompleteData::Hold, 0), 4).unwrap();
    held_standby.tick_owned(1, &[first], false).unwrap();
    held_standby
        .tick_owned(
            1,
            &[sample(
                Some(12.0),
                DataQuality::type_mismatch_skipped(),
                false,
            )],
            false,
        )
        .unwrap();
    let held_page = held_standby.replay_firing(100, Some(0)).unwrap();
    assert_eq!(held_page.len(), 1);
    assert!(held_page[0].notification());
}

#[test]
fn failover_remembers_cleared_members_until_the_whole_group_resets() {
    let high = |id| EvaluatedSeries::new(id, Some(finite(12.0)), exact(), false);
    let end = |id| EvaluatedSeries::end_of_series(id, exact());
    let mut standby = Evaluator::new(rule(0, true, false, OnIncompleteData::Hold, 0), 2).unwrap();
    standby.tick_owned(10, &[high(8)], false).unwrap();
    standby.tick_owned(16, &[high(7)], false).unwrap();
    standby.tick_owned(17, &[end(8)], false).unwrap();
    assert!(standby.replay_firing(25, Some(15)).unwrap().is_empty());
    let resolved = standby.tick(26, &[end(7)]).unwrap();
    assert!(resolved[0].notification());
    assert_eq!(resolved[0].incident_fingerprint(), 8);
    assert_eq!(resolved[0].incident_starts_at(), 10);
    standby.tick_owned(27, &[high(7)], false).unwrap();
    assert_eq!(standby.replay_firing(28, Some(15)).unwrap().len(), 1);

    // A pending member at heartbeat time was not yet announced.
    let mut pending = Evaluator::new(rule(6, true, false, OnIncompleteData::Hold, 0), 1).unwrap();
    pending.tick_owned(10, &[high(8)], false).unwrap();
    pending.tick_owned(16, &[high(8)], false).unwrap();
    assert_eq!(pending.replay_firing(25, Some(15)).unwrap().len(), 1);
}

/// What a receiver tells incidents apart by. Another one after a failover would page twice.
fn incident(event: &AlertEvent) -> (u64, u64, String) {
    let (fingerprint, starts_at) = (event.incident_fingerprint(), event.incident_starts_at());
    let key = DedupKey::new("cpu", fingerprint, starts_at).unwrap();
    (fingerprint, starts_at, key.token().unwrap())
}

#[test]
fn a_promoted_standby_names_an_incident_as_its_primary_did() {
    let high = |id| EvaluatedSeries::new(id, Some(finite(12.0)), exact(), false);
    let healthy = |id| EvaluatedSeries::new(id, Some(finite(1.0)), exact(), false);
    for for_ms in [0, 5] {
        for has_opener_cleared in [false, true] {
            let new =
                || Evaluator::new(rule(for_ms, true, false, OnIncompleteData::Hold, 0), 4).unwrap();
            let (mut primary, mut standby) = (new(), new());
            // Both see the same, and all that may differ is who pages.
            let mut tick = |at, series: &[EvaluatedSeries]| {
                let owned = primary.tick(at, series).unwrap();
                let suppressed = standby.tick_owned(at, series, false).unwrap();
                let identity = |event: &AlertEvent| {
                    let own = (event.fingerprint(), event.starts_at());
                    (event.action(), own, incident(event))
                };
                assert!(
                    owned
                        .iter()
                        .map(identity)
                        .eq(suppressed.iter().map(identity)),
                    "at {at}"
                );
                assert!(suppressed.iter().all(|event| !event.notification()));
                owned.into_iter().find(|event| event.notification())
            };
            let first = tick(10, &[high(8)]);
            let first = first.or_else(|| tick(15, &[high(8)])).unwrap();
            tick(20, &[healthy(8)]);
            let heartbeat = 25;
            let refired = tick(30, &[high(8)]);
            let refired = refired.or_else(|| tick(35, &[high(8)])).unwrap();
            assert_eq!(refired.action(), AlertAction::Started);
            assert_ne!(incident(&first), incident(&refired));
            if has_opener_cleared {
                tick(40, &[high(9)]);
                tick(45, &[high(9)]);
                tick(50, &[healthy(8)]);
            }

            let replayed = standby.replay_firing(60, Some(heartbeat)).unwrap();
            assert_eq!(replayed.len(), 1);
            assert!(replayed[0].notification());
            assert_eq!(replayed[0].action(), AlertAction::Started);
            assert_eq!(incident(&replayed[0]), incident(&refired));
            // The page names a series that still fires, even if that isn't the one that opened the incident.
            let own = (replayed[0].fingerprint(), replayed[0].starts_at());
            let opener = (refired.fingerprint(), refired.starts_at());
            assert_eq!(own, if has_opener_cleared { (9, 40) } else { opener });

            // It also closes what the primary opened.
            let resolved = standby.tick(70, &[healthy(8), healthy(9)]).unwrap();
            let resolved = resolved.last().unwrap();
            assert!(resolved.notification());
            assert_eq!(resolved.action(), AlertAction::Resolved);
            assert_eq!(incident(resolved), incident(&refired));
        }
    }
}

#[test]
fn regression_ha_email_and_dispatch_limits() {
    let mode = AlertHaMode::standby("peer").unwrap();
    let mut ha = HaState::new(mode, 100).unwrap();
    ha.receive_primary_heartbeat(u64::MAX);
    assert_eq!(ha.last_primary_heartbeat(), None);
    ha.tick(10);
    ha.receive_primary_heartbeat(20);
    assert_eq!(ha.last_primary_heartbeat(), Some(10));
    ha.tick(11);
    ha.receive_primary_heartbeat(111);
    assert_eq!(ha.last_primary_heartbeat(), Some(10));
    // Neither an older nor a duplicate packet can advance coverage from 10
    // to 16 and hide an alert that started after the primary failed.
    let mut standby = Evaluator::new(rule(0, true, false, OnIncompleteData::Hold, 0), 1).unwrap();
    standby
        .tick_owned(14, &[sample(Some(12.0), exact(), false)], false)
        .unwrap();
    ha.tick(16);
    for sent in [18, 20] {
        assert_eq!(ha.receive_primary_heartbeat(sent), HaAction::Suppress);
        assert_eq!(ha.last_primary_heartbeat(), Some(10));
    }
    assert_eq!(ha.tick(110), HaAction::Promoted);
    assert_eq!(
        standby
            .replay_firing(110, ha.last_primary_heartbeat())
            .unwrap()
            .len(),
        1
    );
    assert_eq!(ha.receive_primary_heartbeat(10), HaAction::Emit);
    assert_eq!(ha.receive_primary_heartbeat(u64::MAX), HaAction::Emit);
    assert!(ha.active());
    let primary = HaState::new(AlertHaMode::primary("peer").unwrap(), 100).unwrap();
    let mut primary = primary;
    assert_eq!(primary.receive_primary_heartbeat(0), HaAction::Emit);

    assert!(
        build_payload_state(
            NotificationKind::EmailSmtp,
            "to@example.invalid",
            "title",
            "bare\rreturn",
            true,
            4096,
        )
        .is_err()
    );
    let subject = "é".repeat(256);
    let body = "x".repeat(1024);
    let email = |limit| {
        build_payload_state(
            NotificationKind::EmailSmtp,
            "to@example.invalid",
            &subject,
            &body,
            false,
            limit,
        )
    };
    assert!(matches!(email(1535), Err(NotifyError::Limit)));
    let mut mail = DispatchQueue::new(1, 1, 1).unwrap();
    mail.enqueue(1, email(1536).unwrap(), 0).unwrap();
    assert_eq!(mail.payload_firing(1), Some(false));
    assert_eq!(mail.payload_subject(1), Some(subject));
    assert_eq!(mail.payload_body(1), Some(body));

    assert!(matches!(
        DispatchQueue::new(4097, 1, 1),
        Err(NotifyError::Capacity)
    ));
    let payload = || build_payload(NotificationKind::JsonWebhook, "d", "t", "b", 128).unwrap();
    let mut queue = DispatchQueue::new(1, 1, 1_000).unwrap();
    queue.enqueue(1, payload(), 0).unwrap();
    let mut now = 0;
    for _ in 0..30 {
        assert_eq!(queue.due(now), Some(1));
        assert_eq!(
            queue.complete(1, now, false),
            DispatchAction::RetryScheduled
        );
        now = queue.next_at(1).unwrap();
    }
    assert_eq!(queue.due(now), Some(1));
    assert_eq!(queue.complete(1, now, false), DispatchAction::Exhausted);
    assert_eq!(queue.state(1), Some(RetryState::Exhausted));
}

#[test]
fn interpreter_replay_is_stable() {
    assert_eq!(metrics_alert::replay_cases(&[]), 0);
}

fn event_text(event: &AlertEvent) -> String {
    format!(
        "{:?} {:?} {} {} {} {} {} {};",
        event.state(),
        event.action(),
        event.fingerprint(),
        event.incident_fingerprint(),
        event.starts_at(),
        event.incident_starts_at(),
        event.at_ms(),
        event.notification(),
    )
}

const FINGERPRINTS: u64 = 6;

/// All that an evaluator says about its alerts.
fn dump(evaluator: &Evaluator) -> String {
    let mut text = format!("{} {}", evaluator.active_count(), evaluator.shed_count());
    for fingerprint in 0..FINGERPRINTS {
        if let Some(state) = evaluator.state(fingerprint) {
            let starts_at = evaluator.starts_at(fingerprint).unwrap();
            text += &format!(" {fingerprint}:{state:?}:{starts_at}");
        }
    }
    text
}

/// What an evaluator does next, which also depends on the group that it doesn't show.
fn future(evaluator: &mut Evaluator) -> String {
    let at =
        |fingerprint, value| EvaluatedSeries::new(fingerprint, Some(finite(value)), exact(), false);
    let mut text = String::new();
    for (now_ms, series) in [
        (5_000, [at(1, 12.0), at(2, 12.0), at(4, 12.0)]),
        (6_000, [at(1, 1.0), at(2, 1.0), at(4, 1.0)]),
    ] {
        for event in evaluator.tick(now_ms, &series).unwrap() {
            text += &event_text(&event);
        }
    }
    text + &dump(evaluator)
}

#[test]
fn refused_allocations_change_and_leak_nothing() {
    let is_refusal = |error: &AlertError| *error == AlertError::Allocation;
    let make = || rule(500, true, false, OnIncompleteData::Hold, 1_000);
    let high = |fingerprint| EvaluatedSeries::new(fingerprint, Some(finite(12.0)), exact(), false);
    alloc::sweep(
        "AlertRule::new",
        || (),
        || (),
        |_, _| {
            AlertRule::new(
                "cpu",
                "query/cpu",
                Comparator::Greater,
                finite(10.0),
                1,
                true,
                true,
                OnIncompleteData::Hold,
                "ops",
                5,
            )
        },
        is_refusal,
        |_, rule| rule.map(|it| [it.rule_id(), it.query_ref(), it.group()].map(str::to_owned)),
    );
    // Neither of these has anything to allocate yet, so they can't fail.
    let whole = rule(0, true, false, OnIncompleteData::Hold, 0);
    let (evaluator, refused) = alloc::refuse(0, alloc::Refusal::Onward, || {
        Evaluator::new(whole, 4).is_ok() && DispatchQueue::new(2, 1, 1).is_ok()
    });
    assert_eq!((evaluator, refused), (true, 0));

    // Alert 1 fires and 2 is pending, so the next tick starts, resolves and adds some.
    let evaluator = |emit| {
        move || {
            let mut evaluator = Evaluator::new(make(), 8).unwrap();
            evaluator.tick_owned(0, &[high(1)], emit).unwrap();
            evaluator
                .tick_owned(600, &[high(1), high(2)], emit)
                .unwrap();
            evaluator
        }
    };
    let next = [
        EvaluatedSeries::new(1, Some(finite(1.0)), exact(), false),
        high(2),
        high(3),
        high(4),
        high(5),
    ];
    let texts = |events: Vec<AlertEvent>| events.iter().map(event_text).collect::<String>();
    alloc::sweep(
        "Evaluator::tick",
        evaluator(true),
        || (),
        |evaluator, _| evaluator.tick(1_200, &next),
        is_refusal,
        |evaluator, events| {
            let text = dump(evaluator);
            (text, events.map(|it| (texts(it), future(evaluator))))
        },
    );
    alloc::sweep(
        "Evaluator::replay_firing",
        evaluator(false),
        || (),
        |evaluator, _| evaluator.replay_firing(700, None),
        is_refusal,
        |evaluator, events| {
            let text = dump(evaluator);
            (text, events.map(|it| (texts(it), future(evaluator))))
        },
    );
    alloc::sweep(
        "DedupKey::new",
        || (),
        || (),
        |_, _| DedupKey::new("cpu", 1, 2),
        |error| *error == HaError::Allocation,
        |_, key| key.map(|it| it.token().unwrap()),
    );

    let is_refusal = |error: &NotifyError| *error == NotifyError::Allocation;
    let key = DedupKey::new("cpu", 1, 2).unwrap();
    for kind in [
        NotificationKind::Discord,
        NotificationKind::EmailSmtp,
        NotificationKind::PagerDuty,
        NotificationKind::IncidentIo,
        NotificationKind::JsonWebhook,
    ] {
        alloc::sweep(
            "build_payload_with_key",
            || (),
            || (),
            |_, _| {
                build_payload_with_key(
                    kind,
                    "dest",
                    "CPU \u{e9}lev\u{e9}",
                    "a\n\"b\"",
                    true,
                    &key,
                    4096,
                )
            },
            is_refusal,
            |_, payload| {
                payload
                    .map(|it| [it.body(), it.content_type(), it.destination()].map(str::to_owned))
            },
        );
    }
    // Four entries fill the first room that the table made, so the next one has to grow it.
    let payload = || build_payload(NotificationKind::JsonWebhook, "d", "t", "b", 128).unwrap();
    for held in [0, 4] {
        alloc::sweep(
            "DispatchQueue::enqueue",
            || {
                let mut queue = DispatchQueue::new(8, 10, 100).unwrap();
                (0..held).for_each(|id| queue.enqueue(id, payload(), id).unwrap());
                queue
            },
            payload,
            |queue, payload| queue.enqueue(9, payload, 3),
            is_refusal,
            |queue, _| {
                (0..10)
                    .map(|id| (queue.state(id), queue.next_at(id), queue.payload_body(id)))
                    .collect::<Vec<_>>()
            },
        );
    }
}

/// Reads bytes as calls on an evaluator and a queue. `metrics_alert.mjs` reads them the same.
fn script_answer(bytes: &[u8]) -> String {
    let mut bytes = bytes.iter().copied();
    let mut next = || bytes.next().unwrap_or(0);
    let comparator = [
        Comparator::Greater,
        Comparator::GreaterEqual,
        Comparator::Less,
        Comparator::LessEqual,
        Comparator::Equal,
        Comparator::NotEqual,
    ][usize::from(next() % 6)];
    let incomplete = [
        OnIncompleteData::Hold,
        OnIncompleteData::Alert,
        OnIncompleteData::EvaluateAnyway,
    ][usize::from(next() % 3)];
    let flags = next();
    let (for_ms, repeat_ms) = (u64::from(next() % 4), u64::from(next() % 4));
    let rule = AlertRule::new(
        "cpu",
        "query/cpu",
        comparator,
        finite(10.0),
        for_ms,
        flags & 1 != 0,
        flags & 2 != 0,
        incomplete,
        "ops",
        repeat_ms,
    )
    .unwrap();
    let capacity = 1 + u32::from(next() % 4);
    let mut evaluator = Evaluator::new(rule, capacity).unwrap();
    let mut queue = DispatchQueue::new(2, 2, 9).unwrap();
    let mut now_ms = 0;
    let mut answer = String::new();
    while let Some(code) = bytes.next() {
        let mut next = || bytes.next().unwrap_or(0);
        now_ms += u64::from(code >> 4 & 3);
        let is_set = code & 128 != 0;
        let result = match code % 4 {
            0 | 1 => {
                let series: Vec<_> = (0..next() % 4)
                    .map(|_| {
                        let (fingerprint, flags) = (u64::from(next()) % FINGERPRINTS, next());
                        let value = [None, Some(12.0), Some(1.0), Some(10.0)];
                        let quality = DataQuality::from_bits(next()).unwrap_or(exact());
                        if flags & 8 != 0 {
                            return EvaluatedSeries::end_of_series(fingerprint, quality);
                        }
                        let value = value[usize::from(flags & 3)].map(finite);
                        EvaluatedSeries::new(fingerprint, value, quality, flags & 4 != 0)
                    })
                    .collect();
                evaluator.tick_owned(now_ms, &series, is_set)
            }
            2 => evaluator.replay_firing(now_ms, is_set.then(|| now_ms.saturating_sub(1))),
            _ => {
                let (code, id) = (next(), u64::from(next() % 4));
                answer += &match code % 4 {
                    0 => {
                        let payload =
                            build_payload(NotificationKind::JsonWebhook, "d", "t", "b", 64);
                        let got = queue.enqueue(id, payload.unwrap(), now_ms);
                        got.map_or_else(|it| format!("{it:?}"), |()| "ok".into())
                    }
                    1 => queue.due(now_ms).map_or("none".into(), |id| id.to_string()),
                    2 => format!("{:?}", queue.complete(id, now_ms, is_set)),
                    _ => queue.remove(id).to_string(),
                };
                assert!(queue.len() <= 2);
                answer += ";";
                continue;
            }
        };
        let events = result.expect("only the heap can refuse this few");
        events.iter().for_each(|it| answer += &event_text(it));
        assert!(evaluator.active_count() <= u64::from(capacity));
    }
    answer + &dump(&evaluator)
}

/// Pending, firing, repeated, held, resolved and expired alerts, and a queue that retries.
const SCRIPT: [u8; 58] = [
    0, 0, 3, 1, 2, 2, // The rule, its times and the capacity.
    128, 2, 1, 1, 0, 2, 1, 0, // Two alerts are pending.
    160, 3, 1, 1, 0, 2, 1, 0, 3, 1, 0, // They fire, and a third is new.
    160, 2, 1, 1, 0, 2, 0, 0, // One repeats and one is held.
    3, 0, 1, 3, 1, 0, 19, 2, 1, 51, 1, 0, 131, 2, 1, // A queue fails and then delivers.
    130, 160, 1, 1, 2, 0, 148, 1, 2, 8, // One resolves and one expires.
];

/// Undoes the JSON escapes that a payload may have.
fn unescaped(text: &str) -> String {
    let mut chars = text.chars();
    std::iter::from_fn(|| {
        Some(match chars.next()? {
            '\\' => match chars.next().expect("an escape") {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                it => it,
            },
            it => {
                assert!(it != '"' && it >= ' ', "{it:?} isn't escaped");
                it
            }
        })
    })
    .collect()
}

fn payload_answer(text: &str) -> String {
    let answer = |kind| match build_payload(kind, "d", "t", text, 4096) {
        Ok(payload) => payload.body().to_owned(),
        Err(error) => {
            assert!(error != NotifyError::Allocation);
            format!("{error:?}")
        }
    };
    let json = answer(NotificationKind::JsonWebhook);
    if let Some(body) = json.strip_prefix(r#"{"title":"t","body":""#) {
        assert_eq!(unescaped(body.strip_suffix("\"}").unwrap()), text);
    }
    let [discord, email] = [NotificationKind::Discord, NotificationKind::EmailSmtp].map(answer);
    format!("{json}|{discord}|{email}")
}

const BODY: &str = "CPU is \"high\" on a\\b\r\nfor 5 m\u{e9}t\tnow";

#[test]
fn mutated_scripts_and_payloads_keep_every_invariant() {
    fuzz::cases("alert scripts", 3000, |rng| {
        script_answer(&fuzz::mutate(rng, &SCRIPT));
    });
    fuzz::cases("alert payloads", 3000, |rng| {
        payload_answer(&fuzz::mutate_text(rng, BODY));
    });
}

#[test]
fn records_answers_for_wasm32() {
    let mut parity = fuzz::Parity::new();
    for end in 0..=SCRIPT.len() {
        parity.add("script", &SCRIPT[..end], &script_answer(&SCRIPT[..end]));
    }
    let rng = &mut fuzz::Rng::new(1);
    for _ in 0..fuzz::iterations(1000) {
        let script = fuzz::mutate(rng, &SCRIPT);
        parity.add("script", &script, &script_answer(&script));
        let body = fuzz::mutate_text(rng, BODY);
        parity.add("payload", body.as_bytes(), &payload_answer(&body));
    }
    parity.write();
}

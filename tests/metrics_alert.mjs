import assert from "node:assert/strict";
import { load } from "../.tmp/crates/metrics_alert/wasm32/index.mjs";
import { Script, bits, replay } from "./common/parity.mjs";

const api = await load();
api.arena(() => {
  const { metrics_alert: alert, metrics_core: core, types } = api;
  const text = value => api.copy(new TextEncoder().encode(value));
  const option = (name, value) => {
    const result = types[`Option_${name}`].split(value);
    assert.equal(result.tag, "Some");
    return result.fields._0;
  };
  const result = (name, value) => {
    const outcome = types[name].split(value);
    assert.equal(outcome.tag, "Ok");
    return outcome.fields._0;
  };
  const token = key => {
    const value = types.Option_String.split(alert.DedupKey.token(key));
    assert.equal(value.tag, "Some");
    return types.String.split(value.fields._0);
  };
  const key = (ruleId, fingerprint, startsAt) => {
    const value = types.Result_metrics_alert_ha_DedupKey_metrics_alert_ha_HaError.split(
      alert.DedupKey.new(text(ruleId), fingerprint, startsAt));
    assert.equal(value.tag, "Ok");
    return value.fields._0;
  };
  const payload = (kind, keyValue, firing = true) => {
    const value = types.Result_metrics_alert_notify_NotificationPayload_metrics_alert_notify_NotifyError.split(
      alert.build_payload_with_key(kind, text("route"), text("title"), text("body"), firing, keyValue, 4096));
    assert.equal(value.tag, "Ok");
    return types.str.split(alert.NotificationPayload.body(value.fields._0));
  };
  // The deterministic Rattle replay exercises the same clock and transition paths as Rust.
  assert.equal(alert.replay_cases(api.copy(new Uint8Array())), 0);
  const keyZero = key("cpu", 0n, 0n);
  assert.equal(token(keyZero), "v1:0000000000000000:0000000000000000:cpu");
  const keyMax = key("cpu", 0xffffffffffffffffn, 0xffffffffffffffffn);
  assert.equal(token(keyMax), "v1:ffffffffffffffff:ffffffffffffffff:cpu");
  const identity = key("a:b\"c\\d-é", 0x123n, 0x456n);
  assert.equal(token(identity), "v1:0000000000000123:0000000000000456:a:b\"c\\d-é");
  assert.match(payload(alert.NotificationKind.make("PagerDuty", {}), identity), /dedup_key.*v1:0000000000000123:0000000000000456:a:b\\"c\\\\d-é/);
  assert.match(payload(alert.NotificationKind.make("IncidentIo", {}), identity, false), /deduplication_key.*v1:0000000000000123:0000000000000456:a:b\\"c\\\\d-é/);
  const wide = key("a".repeat(219), 1n, 2n);
  for (const kind of ["PagerDuty", "IncidentIo"]) {
    const outcome = types.Result_metrics_alert_notify_NotificationPayload_metrics_alert_notify_NotifyError.split(
      alert.build_payload_with_key(alert.NotificationKind.make(kind, {}), text("route"), text("title"), text("body"), true, wide, 4096));
    assert.equal(outcome.tag, "Err");
    assert.equal(alert.NotifyError.split(outcome.fields._0).tag, "Limit");
  }
  for (const kind of ["Discord", "EmailSmtp", "JsonWebhook"]) {
    const outcome = types.Result_metrics_alert_notify_NotificationPayload_metrics_alert_notify_NotifyError.split(
      alert.build_payload_with_key(alert.NotificationKind.make(kind, {}), text("route"), text("title"), text("body"), true, wide, 4096));
    assert.equal(outcome.tag, "Ok");
  }
  const threshold = option("metrics_core_number_Finite", core.Finite.from_bits(0x4024000000000000n));
  const rule = result("Result_metrics_alert_eval_AlertRule_metrics_alert_eval_AlertError",
    alert.AlertRule.new(text("cpu"), text("query/cpu"), alert.Comparator.make("Greater", {}), threshold, 1000n, true, true,
      alert.OnIncompleteData.make("Hold", {}), text("ops"), 5000n));
  const evaluator = result("Result_metrics_alert_eval_Evaluator_metrics_alert_eval_AlertError", alert.Evaluator.new(rule, 4));
  const quality = core.DataQuality.exact();
  const value = option("metrics_core_number_Finite", core.Finite.from_bits(0x4028000000000000n));
  const series = alert.EvaluatedSeries.new(7n, types.Option_metrics_core_number_Finite.make("Some", {_0: value}), quality, false);
  const first = types.Result_Vec_metrics_alert_eval_AlertEvent_metrics_alert_eval_AlertError.split(
    alert.Evaluator.tick(evaluator, 0n, types.Slice_metrics_alert_eval_EvaluatedSeries.make([series])));
  assert.equal(first.tag, "Ok");
  first.fields._0[Symbol.dispose]();
  const quality2 = core.DataQuality.exact();
  const value2 = option("metrics_core_number_Finite", core.Finite.from_bits(0x4028000000000000n));
  const series2 = alert.EvaluatedSeries.new(7n, types.Option_metrics_core_number_Finite.make("Some", {_0: value2}), quality2, false);
  const events = types.Result_Vec_metrics_alert_eval_AlertEvent_metrics_alert_eval_AlertError.split(
    alert.Evaluator.tick(evaluator, 1000n, types.Slice_metrics_alert_eval_EvaluatedSeries.make([series2])));
  assert.equal(events.tag, "Ok");
  assert.equal(types.Vec_metrics_alert_eval_AlertEvent.split(events.fields._0).length, 1);

  // Duplicate rows are ordered state transitions, including an end marker or
  // healthy sample after a firing sample in the same batch.
  const thresholdDuplicate = option("metrics_core_number_Finite", core.Finite.from_bits(0x4024000000000000n));
  const zeroRule = result("Result_metrics_alert_eval_AlertRule_metrics_alert_eval_AlertError",
    alert.AlertRule.new(text("cpu"), text("query/cpu"), alert.Comparator.make("Greater", {}), thresholdDuplicate, 0n, true, false,
      alert.OnIncompleteData.make("EvaluateAnyway", {}), text("ops"), 0n));
  const duplicate = result("Result_metrics_alert_eval_Evaluator_metrics_alert_eval_AlertError", alert.Evaluator.new(zeroRule, 4));
  const highValue = option("metrics_core_number_Finite", core.Finite.from_bits(0x4028000000000000n));
  const high = alert.EvaluatedSeries.new(7n, types.Option_metrics_core_number_Finite.make("Some", {_0: highValue}), core.DataQuality.exact(), false);
  const ended = alert.EvaluatedSeries.end_of_series(7n, core.DataQuality.exact());
  const duplicateEvents = types.Result_Vec_metrics_alert_eval_AlertEvent_metrics_alert_eval_AlertError.split(
    alert.Evaluator.tick(duplicate, 0n, types.Slice_metrics_alert_eval_EvaluatedSeries.make([high, ended])));
  assert.equal(duplicateEvents.tag, "Ok");
  assert.equal(types.Vec_metrics_alert_eval_AlertEvent.split(duplicateEvents.fields._0).length, 2);

  const haMode = types.Result_metrics_alert_ha_AlertHaMode_metrics_alert_ha_HaError.split(
    alert.AlertHaMode.standby(text("peer")));
  assert.equal(haMode.tag, "Ok");
  const ha = types.Result_metrics_alert_ha_HaState_metrics_alert_ha_HaError.split(
    alert.HaState.new(haMode.fields._0, 100n));
  assert.equal(ha.tag, "Ok");
  const haState = ha.fields._0;
  assert.equal(alert.HaAction.split(alert.HaState.tick(haState, 10n)).tag, "Suppress");
  assert.equal(alert.HaAction.split(alert.HaState.receive_primary_heartbeat(haState, 20n)).tag, "Suppress");
  assert.equal(alert.HaAction.split(alert.HaState.tick(haState, 16n)).tag, "Suppress");
  for (const sent of [18n, 20n]) {
    assert.equal(alert.HaAction.split(alert.HaState.receive_primary_heartbeat(haState, sent)).tag, "Suppress");
    assert.equal(option("u64", alert.HaState.last_primary_heartbeat(haState)), 10n);
  }
  assert.equal(alert.HaAction.split(alert.HaState.tick(haState, 110n)).tag, "Promoted");
  assert.equal(alert.HaAction.split(alert.HaState.receive_primary_heartbeat(haState, 10n)).tag, "Emit");

  const bareCr = types.Result_metrics_alert_notify_NotificationPayload_metrics_alert_notify_NotifyError.split(
    alert.build_payload_state(alert.NotificationKind.make("EmailSmtp", {}), text("to@example.invalid"), text("title"), text("bad\rbody"),
      true, 4096));
  assert.equal(bareCr.tag, "Err");
  const longSubject = types.Result_metrics_alert_notify_NotificationPayload_metrics_alert_notify_NotifyError.split(
    alert.build_payload_state(alert.NotificationKind.make("EmailSmtp", {}), text("to@example.invalid"), text("é".repeat(256)), text("body"),
      true, 4096));
  assert.equal(longSubject.tag, "Ok");
  assert.equal(types.str.split(alert.NotificationPayload.body(longSubject.fields._0)), "body");
  assert.equal(types.str.split(alert.NotificationPayload.subject(longSubject.fields._0)), "é".repeat(256));
  assert.equal(alert.NotificationPayload.firing(longSubject.fields._0), true);
  assert.equal(alert.HaAction.split(alert.HaState.receive_primary_heartbeat(haState, 2n ** 64n - 1n)).tag, "Emit");
  assert.equal(option("u64", alert.HaState.last_primary_heartbeat(haState)), 10n);

  const tooWide = types.Result_metrics_alert_notify_DispatchQueue_metrics_alert_notify_NotifyError.split(
    alert.DispatchQueue.new(4097, 1n, 1n));
  assert.equal(tooWide.tag, "Err");
  assert.equal(alert.NotifyError.split(tooWide.fields._0).tag, "Capacity");

  const makeHigh = fingerprint => alert.EvaluatedSeries.new(
    BigInt(fingerprint),
    types.Option_metrics_core_number_Finite.make("Some", {
      _0: option("metrics_core_number_Finite", core.Finite.from_bits(0x4028000000000000n)),
    }),
    core.DataQuality.exact(), false);
  const joinedRule = result("Result_metrics_alert_eval_AlertRule_metrics_alert_eval_AlertError",
    alert.AlertRule.new(text("cpu"), text("query/cpu"), alert.Comparator.make("Greater", {}),
      option("metrics_core_number_Finite", core.Finite.from_bits(0x4024000000000000n)), 0n, true, false,
      alert.OnIncompleteData.make("EvaluateAnyway", {}), text("ops"), 100n));
  const joinedEvaluator = result("Result_metrics_alert_eval_Evaluator_metrics_alert_eval_AlertError",
    alert.Evaluator.new(joinedRule, 4));
  const joinedFirst = types.Result_Vec_metrics_alert_eval_AlertEvent_metrics_alert_eval_AlertError.split(
    alert.Evaluator.tick(joinedEvaluator, 0n, types.Slice_metrics_alert_eval_EvaluatedSeries.make([makeHigh(7)])));
  assert.equal(joinedFirst.tag, "Ok");
  const joinedLater = types.Result_Vec_metrics_alert_eval_AlertEvent_metrics_alert_eval_AlertError.split(
    alert.Evaluator.tick(joinedEvaluator, 10n, types.Slice_metrics_alert_eval_EvaluatedSeries.make([makeHigh(8)])));
  assert.equal(joinedLater.tag, "Ok");
  const lateEvent = types.Vec_metrics_alert_eval_AlertEvent.split(joinedLater.fields._0)[0];
  assert.equal(alert.AlertAction.split(alert.AlertEvent.action(lateEvent)).tag, "Started");
  assert.equal(alert.AlertEvent.notification(lateEvent), false);

  const replayRule = result("Result_metrics_alert_eval_AlertRule_metrics_alert_eval_AlertError",
    alert.AlertRule.new(text("cpu"), text("query/cpu"), alert.Comparator.make("Greater", {}),
      option("metrics_core_number_Finite", core.Finite.from_bits(0x4024000000000000n)), 0n, true, false,
      alert.OnIncompleteData.make("EvaluateAnyway", {}), text("ops"), 0n));
  const replayEvaluator = result("Result_metrics_alert_eval_Evaluator_metrics_alert_eval_AlertError",
    alert.Evaluator.new(replayRule, 4));
  const replayFirst = types.Result_Vec_metrics_alert_eval_AlertEvent_metrics_alert_eval_AlertError.split(
    alert.Evaluator.tick_owned(replayEvaluator, 11n, types.Slice_metrics_alert_eval_EvaluatedSeries.make([makeHigh(7)]), false));
  assert.equal(replayFirst.tag, "Ok");
  const replayAtHeartbeat = types.Result_Vec_metrics_alert_eval_AlertEvent_metrics_alert_eval_AlertError.split(
    alert.Evaluator.replay_firing(replayEvaluator, 10n, types.Option_u64.make("Some", {_0: 10n})));
  assert.equal(replayAtHeartbeat.tag, "Ok");
  assert.equal(types.Vec_metrics_alert_eval_AlertEvent.split(replayAtHeartbeat.fields._0).length, 0);
  const replayAfterHeartbeat = types.Result_Vec_metrics_alert_eval_AlertEvent_metrics_alert_eval_AlertError.split(
    alert.Evaluator.replay_firing(replayEvaluator, 11n, types.Option_u64.make("Some", {_0: 10n})));
  assert.equal(types.Vec_metrics_alert_eval_AlertEvent.split(replayAfterHeartbeat.fields._0).length, 1);

  for (const clearOpener of [false, true]) {
    const mixedRule = result("Result_metrics_alert_eval_AlertRule_metrics_alert_eval_AlertError",
      alert.AlertRule.new(text("cpu"), text("query/cpu"), alert.Comparator.make("Greater", {}),
        option("metrics_core_number_Finite", core.Finite.from_bits(0x4024000000000000n)), 0n, true, false,
        alert.OnIncompleteData.make("Hold", {}), text("ops"), 0n));
    const mixed = result("Result_metrics_alert_eval_Evaluator_metrics_alert_eval_AlertError", alert.Evaluator.new(mixedRule, 4));
    const mixedEvents = value => types.Vec_metrics_alert_eval_AlertEvent.split(result("Result_Vec_metrics_alert_eval_AlertEvent_metrics_alert_eval_AlertError", value));
    for (const [at, key] of [[10n, 8], [11n, 7]]) {
      mixedEvents(alert.Evaluator.tick_owned(mixed, at, types.Slice_metrics_alert_eval_EvaluatedSeries.make([makeHigh(key)]), false));
    }
    if (clearOpener) {
      const end = alert.EvaluatedSeries.end_of_series(8n, core.DataQuality.exact());
      mixedEvents(alert.Evaluator.tick_owned(mixed, 12n, types.Slice_metrics_alert_eval_EvaluatedSeries.make([end]), false));
    }
    assert.equal(mixedEvents(alert.Evaluator.replay_firing(mixed, 12n, types.Option_u64.make("Some", {_0: 10n}))).length, 0);
    assert.equal(mixedEvents(alert.Evaluator.replay_firing(mixed, 13n, types.Option_u64.make("None", {}))).length, 0);
  }

  const heldRule = result("Result_metrics_alert_eval_AlertRule_metrics_alert_eval_AlertError",
    alert.AlertRule.new(text("cpu"), text("query/cpu"), alert.Comparator.make("Greater", {}),
      option("metrics_core_number_Finite", core.Finite.from_bits(0x4024000000000000n)), 0n, false, false,
      alert.OnIncompleteData.make("Hold", {}), text("ops"), 0n));
  const heldEvaluator = result("Result_metrics_alert_eval_Evaluator_metrics_alert_eval_AlertError",
    alert.Evaluator.new(heldRule, 4));
  alert.Evaluator.tick(heldEvaluator, 0n, types.Slice_metrics_alert_eval_EvaluatedSeries.make([makeHigh(7)]));
  const heldQuality = core.DataQuality.type_mismatch_skipped();
  alert.Evaluator.tick(heldEvaluator, 1n, types.Slice_metrics_alert_eval_EvaluatedSeries.make([
    alert.EvaluatedSeries.new(7n, types.Option_metrics_core_number_Finite.make("Some", {
      _0: option("metrics_core_number_Finite", core.Finite.from_bits(0x4028000000000000n)),
    }), heldQuality, false)]));
  const recoveredHeld = types.Result_Vec_metrics_alert_eval_AlertEvent_metrics_alert_eval_AlertError.split(
    alert.Evaluator.tick(heldEvaluator, 2n, types.Slice_metrics_alert_eval_EvaluatedSeries.make([
      alert.EvaluatedSeries.new(7n, types.Option_metrics_core_number_Finite.make("Some", {
        _0: option("metrics_core_number_Finite", core.Finite.from_bits(0x3ff0000000000000n)),
      }), core.DataQuality.exact(), false)])));
  const heldEvent = types.Vec_metrics_alert_eval_AlertEvent.split(recoveredHeld.fields._0)[0];
  assert.equal(alert.AlertState.split(alert.AlertEvent.state(heldEvent)).tag, "Firing");

  const dispatchOutcome = types.Result_metrics_alert_notify_DispatchQueue_metrics_alert_notify_NotifyError.split(
    alert.DispatchQueue.new(1, 1n, 1000n));
  assert.equal(dispatchOutcome.tag, "Ok");
  const dispatch = dispatchOutcome.fields._0;
  const dispatchPayloadOutcome = types.Result_metrics_alert_notify_NotificationPayload_metrics_alert_notify_NotifyError.split(
    alert.build_payload(alert.NotificationKind.make("JsonWebhook", {}), text("d"), text("t"), text("body"), 128));
  assert.equal(dispatchPayloadOutcome.tag, "Ok");
  const dispatchPayload = dispatchPayloadOutcome.fields._0;
  alert.DispatchQueue.enqueue(dispatch, 1n, dispatchPayload, 0n);
  assert.equal(option("u64", alert.DispatchQueue.due(dispatch, 0n)), 1n);
});

const { metrics_alert: own, metrics_core: core, types } = api;
const lend = (text) => api.copy(typeof text === "string" ? new TextEncoder().encode(text) : text);
const option = (type, value) => {
  const { tag, fields } = types[`Option_${type}`].split(value);
  return tag === "Some" ? fields._0 : null;
};
const some = (type, value) => types[`Option_${type}`].make(...(value === null ? ["None", {}] : ["Some", { _0: value }]));
const result = (type, error, value) => {
  const [module, name] = error;
  const { tag, fields } = types[`Result_${type}_metrics_alert_${module}_${name}`].split(value);
  return tag === "Ok" ? { ok: fields._0 } : { error: own[name].split(fields._0).tag };
};
const alertError = ["eval", "AlertError"];
const notifyError = ["notify", "NotifyError"];
const finite = (value) => option("metrics_core_number_Finite", core.Finite.from_bits(bits(value)));
const kind = (name) => own.NotificationKind.make(name, {});
const build = (name, body, max) => result("metrics_alert_notify_NotificationPayload", notifyError,
  own.build_payload(kind(name), lend("d"), lend("t"), lend(body), max));
const eventText = (event) => {
  const { AlertEvent: E } = own;
  return [own.AlertState.split(E.state(event)).tag, own.AlertAction.split(E.action(event)).tag, E.fingerprint(event),
    E.incident_fingerprint(event), E.starts_at(event), E.incident_starts_at(event), E.at_ms(event), E.notification(event)].join(" ") + ";";
};
replay(api, "metrics_alert", {
  script: (input) => {
    const script = new Script(input);
    const next = () => script.byte();
    const comparator = ["Greater", "GreaterEqual", "Less", "LessEqual", "Equal", "NotEqual"][next() % 6];
    const incomplete = ["Hold", "Alert", "EvaluateAnyway"][next() % 3];
    const flags = next();
    const [forMs, repeatMs] = [BigInt(next() % 4), BigInt(next() % 4)];
    const rule = result("metrics_alert_eval_AlertRule", alertError, own.AlertRule.new(lend("cpu"), lend("query/cpu"),
      own.Comparator.make(comparator, {}), finite(10), forMs, (flags & 1) !== 0, (flags & 2) !== 0,
      own.OnIncompleteData.make(incomplete, {}), lend("ops"), repeatMs)).ok;
    const evaluator = result("metrics_alert_eval_Evaluator", alertError, own.Evaluator.new(rule, 1 + (next() % 4))).ok;
    const queue = result("metrics_alert_notify_DispatchQueue", notifyError, own.DispatchQueue.new(2, 2n, 9n)).ok;
    let now = 0n;
    let answer = "";
    while (!script.done) {
      const code = next();
      now += BigInt((code >> 4) & 3);
      const isSet = (code & 128) !== 0;
      let got;
      if (code % 4 < 2) {
        const series = Array.from({ length: next() % 4 }, () => {
          const [fingerprint, flags] = [BigInt(next() % 6), next()];
          const quality = option("metrics_core_quality_DataQuality", core.DataQuality.from_bits(next())) ?? core.DataQuality.exact();
          if ((flags & 8) !== 0) return own.EvaluatedSeries.end_of_series(fingerprint, quality);
          const value = [null, 12, 1, 10][flags & 3];
          return own.EvaluatedSeries.new(fingerprint, some("metrics_core_number_Finite", value === null ? null : finite(value)),
            quality, (flags & 4) !== 0);
        });
        got = own.Evaluator.tick_owned(evaluator, now, types.Slice_metrics_alert_eval_EvaluatedSeries.make(series), isSet);
      } else if (code % 4 === 2) {
        got = own.Evaluator.replay_firing(evaluator, now, some("u64", isSet ? (now === 0n ? 0n : now - 1n) : null));
      } else {
        const [step, id] = [next() % 4, BigInt(next() % 4)];
        if (step === 0) {
          answer += result("unit", notifyError, own.DispatchQueue.enqueue(queue, id, build("JsonWebhook", "b", 64).ok, now)).error ?? "ok";
        } else if (step === 1) {
          answer += option("u64", own.DispatchQueue.due(queue, now)) ?? "none";
        } else if (step === 2) {
          answer += own.DispatchAction.split(own.DispatchQueue.complete(queue, id, now, isSet)).tag;
        } else {
          answer += own.DispatchQueue.remove(queue, id);
        }
        answer += ";";
        continue;
      }
      const events = result("Vec_metrics_alert_eval_AlertEvent", alertError, got).ok;
      for (const event of types.Vec_metrics_alert_eval_AlertEvent.split(events)) answer += eventText(event);
    }
    answer += `${own.Evaluator.active_count(evaluator)} ${own.Evaluator.shed_count(evaluator)}`;
    for (let fingerprint = 0n; fingerprint < 6n; fingerprint++) {
      const state = option("metrics_alert_eval_AlertState", own.Evaluator.state(evaluator, fingerprint));
      if (state === null) continue;
      answer += ` ${fingerprint}:${own.AlertState.split(state).tag}:${option("u64", own.Evaluator.starts_at(evaluator, fingerprint))}`;
    }
    return answer;
  },
  payload: (input) => ["JsonWebhook", "Discord", "EmailSmtp"].map((name) => {
    const { ok, error } = build(name, input, 4096);
    return error ?? types.str.split(own.NotificationPayload.body(ok));
  }).join("|"),
});
console.log("metrics_alert wasm32 contracts passed");

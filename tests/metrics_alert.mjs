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
      alert.build_payload_with_key(kind, text("route"), text("title"), text("body"), text("from"), text("date"), firing, keyValue, 4096));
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
      alert.build_payload_with_key(alert.NotificationKind.make(kind, {}), text("route"), text("title"), text("body"), text("from"), text("date"), true, wide, 4096));
    assert.equal(outcome.tag, "Err");
    assert.equal(alert.NotifyError.split(outcome.fields._0).tag, "Limit");
  }
  for (const kind of ["Discord", "EmailSmtp", "JsonWebhook"]) {
    const outcome = types.Result_metrics_alert_notify_NotificationPayload_metrics_alert_notify_NotifyError.split(
      alert.build_payload_with_key(alert.NotificationKind.make(kind, {}), text("route"), text("title"), text("body"), text("from"), text("date"), true, wide, 4096));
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

import assert from "node:assert/strict";
import { load } from "../.tmp/crates/metrics_alert/wasm32/index.mjs";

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
    alert.Evaluator.tick(evaluator, 0n, types.Slice.make([series])));
  assert.equal(first.tag, "Ok");
  first.fields._0[Symbol.dispose]();
  const quality2 = core.DataQuality.exact();
  const value2 = option("metrics_core_number_Finite", core.Finite.from_bits(0x4028000000000000n));
  const series2 = alert.EvaluatedSeries.new(7n, types.Option_metrics_core_number_Finite.make("Some", {_0: value2}), quality2, false);
  const events = types.Result_Vec_metrics_alert_eval_AlertEvent_metrics_alert_eval_AlertError.split(
    alert.Evaluator.tick(evaluator, 1000n, types.Slice.make([series2])));
  assert.equal(events.tag, "Ok");
  assert.equal(types.Vec.split(events.fields._0).length, 1);
});
console.log("metrics_alert wasm32 contracts passed");

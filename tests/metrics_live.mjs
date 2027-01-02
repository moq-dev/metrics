import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load } from "../.tmp/crates/metrics_live/wasm32/index.mjs";
import { replay } from "./common/parity.mjs";

const api = await load();
const { metrics_live: own, metrics_ring: ring, metrics_wire: wire, metrics_core: core, types } = api;
const encoder = new TextEncoder();
const NOW = 1_000_000n;

/** Calls with every string copied in. */
const call = (run, ...args) => run(...args.map((value) => (typeof value === "string" ? api.copy(encoder.encode(value)) : value)));
/** What an `Option` or `Result` has, or what `fail` makes of the error. */
const inner = (value, fail = () => null) => {
	const { tag, fields } = api.split(value);
	if (tag === "Some" || tag === "Ok") return fields[0];
	return fail(fields[0]);
};
const ok = (value) => inner(value, (error) => assert.fail(api.split(error).tag));
const text = (value) => {
	const got = inner(value);
	return got === null ? null : types.str.split(got);
};
const failure = (value) => {
	const { tag, fields } = api.split(value);
	return tag === "Err" ? own.QueryError?.split(fields[0]).tag ?? api.split(fields[0]).tag : null;
};
const clock = (ms) => ring.CollectorTime.new(ms);
const viewOf = (id) => types.Option_metrics_live_engine_ViewId.make(...(id === null ? ["None", {}] : ["Some", { _0: api.duplicate(id) }]));
const labels = (pairs) => {
	const made = wire.Labels.empty();
	for (const [key, value] of pairs) ok(call(wire.Labels.insert, made, key, value));
	return made;
};
const newRing = () => ok(ring.HotRing.new(ok(ring.Limits.new(ring.LimitsConfig.new(16_000_000n, 32, 16, 16))), ok(ring.new_seed(1n, 2n)), clock(NOW)));

api.arena(() => {
	const cases = readFileSync(new URL("../rattle/metrics_live/mir/cases.txt", import.meta.url), "utf8").trim().split("\n");
	for (const line of cases) {
		const [name, input, answer] = line.split(" ");
		assert.equal(BigInt.asUintN(64, own[name](api.copy(new Uint8Array(Buffer.from(input, "hex"))))), BigInt(answer), line);
	}
});

// A dashboard in a browser reads the same frames as one that is native.
api.arena(() => {
	const hot = newRing();
	const engine = ok(own.Engine.new(hot, own.LiveConfig.new(), ok(ring.new_seed(3n, 4n))));
	const source = ring.Source.new(1n, core.Grant.root(), core.PrincipalRole.make("System", {}), labels([]));
	const subscribe = (query) => call(own.subscribe_query, engine, hot, clock(NOW), query, core.Grant.root());
	const rate = ok(subscribe("metrics('cdn/**', 'bytes') | rate(2s) | sum by (region)"));
	const seen = ok(subscribe("events('cdn/**')"));
	assert.equal(failure(subscribe("metrics('cdn/**' | sum")), "Invalid");

	const batch = wire.Batch.new(ok(wire.RunId.new(7n)), 1n);
	for (const [region, value] of [["eu", 100n], ["us", 50n]]) {
		const amount = wire.SampleValue.make("Counter", { _0: wire.CounterValue.make("Integer", { _0: value }) });
		const kind = wire.SeriesKind.make("DeltaCounterInt", { window_ms: 1000n });
		const start = types.Option_u64.make("None", {});
		ok(wire.Batch.push_sample(batch, ok(call(wire.MetricSample.new_typed, NOW, "cdn/a", "bytes", labels([["region", region]]), kind, start, amount))));
	}
	const event = ok(call(wire.Event.new, 1n, NOW, "cdn/a", "joined", labels([["region", "eu"]])));
	ok(call(wire.Event.push_field, event, "who", "someone"));
	ok(wire.Batch.push_event(batch, event));
	assert.equal(ring.IngestOutcome.split(ring.HotRing.ingest(hot, clock(NOW), source, batch)).tag, "Committed");

	const due = [];
	ok(own.Engine.advance(engine, hot, clock(NOW + 1000n)));
	for (let id = inner(own.Engine.next_due(engine, viewOf(null))); id !== null; id = inner(own.Engine.next_due(engine, viewOf(id)))) due.push(id);
	assert.equal(due.length, 2);

	const frameOf = (id) => ok(own.Frame.decode(api.copy(types.Vec_u8.split(ok(own.Engine.frame(engine, api.duplicate(id)))))));
	const metaOf = (frame) => own.Meta.split(own.Frame.meta(frame)).fields;
	const rows = (frame) => Array.from({ length: own.Frame.row_count(frame) }, (_, row) =>
		[text(own.Frame.row_key(frame, row, 0)), core.Finite.get(inner(own.Frame.row_value(frame, row)))]);
	const first = frameOf(rate);
	assert.deepEqual(rows(first).sort(), [["eu", 50], ["us", 25]]);
	const meta = metaOf(first);
	assert.deepEqual([meta.is_keyframe, meta.sequence, meta.timestamp_ms, core.DataQuality.bits(meta.quality)], [true, 0n, NOW + 1000n, 0]);

	const events = frameOf(seen);
	assert.deepEqual([own.Frame.row_count(events), inner(own.Frame.event_run_id(events, 0)), text(own.Frame.event_kind(events, 0)),
		text(own.Frame.event_label_value(events, 0, 0)), text(own.Frame.event_field_value(events, 0, 0))], [1, 7n, "joined", "eu", "someone"]);

	// Both leave the window, so the next frame only has their numbers.
	ok(own.Engine.advance(engine, hot, clock(NOW + 2000n)));
	const second = frameOf(rate);
	assert.deepEqual([metaOf(second).is_keyframe, own.Frame.named_count(second), own.Frame.row_count(second)], [false, 0, 2]);
	assert.equal(core.Finite.get(inner(own.Frame.row_value(second, 0))), 0);
	assert.equal(own.Engine.unsubscribe(engine, api.duplicate(rate)), true);
	assert.equal(own.Engine.view_count(engine), 2);
});

// Prefix-scoped event drops make raw keyframes shed until the ring's event window ends.
api.arena(() => {
	const { fields } = ring.LimitsConfig.split(ring.LimitsConfig.new(16_000_000n, 8, 8, 1));
	const hot = ok(ring.HotRing.new(ok(ring.Limits.new(ring.LimitsConfig.make({ ...fields, max_events: 8, max_events_per_scope: 8, window_ms: 1000n }))), ok(ring.new_seed(21n, 22n)), clock(NOW)));
	const { fields: liveFields } = own.LiveConfig.split(own.LiveConfig.new());
	const engine = ok(own.Engine.new(hot, own.LiveConfig.make({ ...liveFields, keyframe_every: 1 } ), ok(ring.new_seed(23n, 24n))));
	const source = ring.Source.new(1n, core.Grant.root(), core.PrincipalRole.make("System", {}), labels([]));
	const batch = wire.Batch.new(ok(wire.RunId.new(1n)), 1n);
	ok(wire.Batch.push_event(batch, ok(call(wire.Event.new, 1n, NOW, "a/x", "seen", labels([])))));
	ok(wire.Batch.push_event(batch, ok(call(wire.Event.new, 2n, NOW, "a/y", "seen", labels([])))));
	assert.equal(ring.IngestOutcome.split(ring.HotRing.ingest(hot, clock(NOW), source, batch)).tag, "Committed");
	const id = ok(call(own.subscribe_query, engine, hot, clock(NOW), "events('a/**')", core.Grant.root()));
	const frameOf = () => ok(own.Frame.decode(api.copy(types.Vec_u8.split(ok(own.Engine.frame(engine, api.duplicate(id)))))));
	assert.equal(core.DataQuality.bits(own.Meta.split(own.Frame.meta(frameOf())).fields.quality), 4);
	ok(own.Engine.advance(engine, hot, clock(NOW + 999n)));
	assert.equal(core.DataQuality.bits(own.Meta.split(own.Frame.meta(frameOf())).fields.quality), 4);
	ok(own.Engine.advance(engine, hot, clock(NOW + 1_000n)));
	assert.equal(core.DataQuality.bits(own.Meta.split(own.Frame.meta(frameOf())).fields.quality), 0);
});

// A tail goes on from a seal: a late sample is in it, and what the seal had isn't. Nothing of the frame is copied.
api.arena(() => {
	const hot = ok(ring.HotRing.new(ok(ring.Limits.new(ring.LimitsConfig.new(32_000_000n, 256, 64, 32))), ok(ring.new_seed(31n, 32n)), clock(NOW)));
	const engine = ok(own.Engine.new(hot, own.LiveConfig.new(), ok(ring.new_seed(33n, 34n))));
	const source = ring.Source.new(1n, core.Grant.root(), core.PrincipalRole.make("System", {}), labels([]));
	const send = (batch_id, at, value) => {
		const batch = wire.Batch.new(ok(wire.RunId.new(1n)), batch_id);
		const amount = wire.SampleValue.make("Counter", { _0: wire.CounterValue.make("Integer", { _0: value }) });
		const start = types.Option_u64.make("None", {});
		ok(wire.Batch.push_sample(batch, ok(call(wire.MetricSample.new_typed, at, "cdn/a", "bytes", labels([["region", "eu"]]), wire.SeriesKind.make("DeltaCounterInt", { window_ms: 1000n }), start, amount))));
		assert.equal(ring.IngestOutcome.split(ring.HotRing.ingest(hot, clock(NOW), source, batch)).tag, "Committed");
	};
	send(1n, NOW, 5n);
	const after = ring.SealToken.cursor(ring.HotRing.seal(hot));
	const query = "metrics('cdn/**', 'bytes') | rate(1s) | sum";
	const id = ok(call(own.subscribe_query_after, engine, hot, clock(NOW), query, core.Grant.root(), ring.HotRing.ring_epoch(hot), after));
	send(2n, NOW - 500n, 7n);
	ok(own.Engine.advance(engine, hot, clock(NOW + 1000n)));
	const frame = ok(own.Engine.tail_frame(engine, api.duplicate(id)));
	assert.deepEqual([own.TailFrame.series_count(frame), inner(own.TailFrame.point_count(frame, 0)), own.TailFrame.quality_count(frame)], [1, 1, 0]);
	const point = own.TailPointMeta.split(inner(own.TailFrame.point_meta(frame, 0, 0))).fields;
	assert.deepEqual([point.timestamp_ms, point.cursor > after], [NOW - 500n, true]);
	assert.equal(text(own.TailFrame.series_label_value(frame, 0, 0)), "eu");
});

// A child admitted after a refusal inherits its tenant's watermark. Pruning the tenant must not leak that signal.
api.arena(() => {
	const { fields } = ring.LimitsConfig.split(ring.LimitsConfig.new(16_000_000n, 8, 8, 1));
	const hot = ok(ring.HotRing.new(ok(ring.Limits.new(ring.LimitsConfig.make({ ...fields, idle_ttl_ms: 10n }))), ok(ring.new_seed(11n, 12n)), clock(NOW)));
	const engine = ok(own.Engine.new(hot, own.LiveConfig.new(), ok(ring.new_seed(13n, 14n))));
	const source = ring.Source.new(1n, core.Grant.root(), core.PrincipalRole.make("System", {}), labels([]));
	const send = (id, now, scope, drop) => {
		const batch = wire.Batch.new(ok(wire.RunId.new(1n)), id);
		const gauge = wire.SampleValue.make("Gauge", { _0: wire.GaugeValue.make("Integer", { _0: 1n }) });
		ok(wire.Batch.push_sample(batch, ok(call(wire.MetricSample.new_typed, now, scope, "load", labels([]),
			wire.SeriesKind.make("GaugeInt", {}), types.Option_u64.make("None", {}), gauge))));
		if (drop) ok(wire.Batch.push_event(batch, ok(call(wire.Event.new, id, now, scope, "seen", labels([])))));
		assert.equal(ring.IngestOutcome.split(ring.HotRing.ingest(hot, clock(now), source, batch)).tag, "Committed");
	};
	const check = (scope, now, expected) => {
		for (const query of [`events('${scope}')`, `metrics('${scope}', 'load') | raw | sum`]) {
			const id = ok(call(own.subscribe_query, engine, hot, clock(now), query, core.Grant.root()));
			const frame = ok(own.Frame.decode(api.copy(types.Vec_u8.split(ok(own.Engine.frame(engine, id))))));
			assert.equal(core.DataQuality.bits(own.Meta.split(own.Frame.meta(frame)).fields.quality), expected);
		}
	};
	send(1n, NOW, "a/old", false);
	send(2n, NOW + 5n, "a", false);
	send(3n, NOW + 5n, "a/new", true);
	send(4n, NOW + 11n, "a/new/deep", false);
	check("a/new/deep", NOW + 11n, 4);
	ok(ring.HotRing.sweep(hot, clock(NOW + 22n)));
	check("a/new", NOW + 22n, 4);
	check("b/new", NOW + 22n, 0);
	send(5n, NOW + 22n, "b/old", false);
	send(6n, NOW + 22n, "c/new", true);
	check("c/new", NOW + 22n, 4);
	check("d/new", NOW + 22n, 0);
});

// The earlier frame's event is already gone when the host drains it.
api.arena(() => {
	const { fields } = ring.LimitsConfig.split(ring.LimitsConfig.new(16_000_000n, 8, 8, 2));
	const hot = ok(ring.HotRing.new(ok(ring.Limits.new(ring.LimitsConfig.make({ ...fields, max_events_per_scope: 1 }))), ok(ring.new_seed(11n, 12n)), clock(NOW)));
	const engine = ok(own.Engine.new(hot, own.LiveConfig.new(), ok(ring.new_seed(13n, 14n))));
	const source = ring.Source.new(1n, core.Grant.root(), core.PrincipalRole.make("System", {}), labels([]));
	const ids = ["a/x", "a/y", "b/**"].map((path) => ok(call(own.subscribe_query, engine, hot, clock(NOW), `events('${path}') | count`, core.Grant.root())));
	const batches = [1n, 2n].map((seq) => {
		const batch = wire.Batch.new(ok(wire.RunId.new(1n)), seq);
		ok(wire.Batch.push_event(batch, ok(call(wire.Event.new, seq, NOW, "a/x", "seen", labels([])))));
		return batch;
	});
	assert.equal(ok(own.publish_pair(hot, engine, clock(NOW), source, ...batches)), 0n);
	assert.deepEqual(ids.map((id) => {
		const frame = ok(own.Frame.decode(api.copy(types.Vec_u8.split(ok(own.Engine.frame(engine, id))))));
		return core.DataQuality.bits(own.Meta.split(own.Frame.meta(frame)).fields.quality);
	}), [4, 0, 0]);
});

// A retained future end takes exactly one slot. A due end frees the whole window.
for (const due of [false, true]) api.arena(() => {
	const hot = newRing();
	const { fields } = own.LiveConfig.split(own.LiveConfig.new());
	const config = (more) => own.LiveConfig.make({ ...fields, ...more });
	assert.equal(failure(own.Engine.new(hot, config({ max_groups: 0xffffffff }), ok(ring.new_seed(1n, 2n)))), "Limit");
	const engine = ok(own.Engine.new(hot, config({ max_points_per_series: 2 }), ok(ring.new_seed(3n, 4n))));
	const source = ring.Source.new(1n, core.Grant.root(), core.PrincipalRole.make("System", {}), labels([]));
	const batch = wire.Batch.new(ok(wire.RunId.new(1n)), 1n);
	const add = (at, kind, value) => ok(wire.Batch.push_sample(batch, ok(call(wire.MetricSample.new_typed,
		at, "a", "bytes", labels([]), kind, types.Option_u64.make("None", {}), value))));
	const increment = (at) => add(at, wire.SeriesKind.make("DeltaCounterInt", { window_ms: 1000n }), wire.SampleValue.make("Counter", { _0: wire.CounterValue.make("Integer", { _0: 7n }) }));
	if (due) increment(NOW - 2n);
	increment(NOW - 1n);
	add(due ? NOW : NOW + 1000n, wire.SeriesKind.make("UntypedEndOfSeries", {}), wire.SampleValue.make("EndOfSeries", {}));
	assert.equal(ring.IngestOutcome.split(ring.HotRing.ingest(hot, clock(NOW), source, batch)).tag, "Committed");
	for (let i = 0; i < 2; i++) {
		const id = ok(call(own.subscribe_query, engine, hot, clock(NOW), "metrics('a', 'bytes') | increase(5s) | sum", core.Grant.root()));
		const frame = ok(own.Frame.decode(api.copy(types.Vec_u8.split(ok(own.Engine.frame(engine, api.duplicate(id)))))));
		const meta = own.Meta.split(own.Frame.meta(frame)).fields;
		assert.deepEqual([meta.is_keyframe, core.DataQuality.bits(meta.quality), own.Frame.row_count(frame)], [true, 0, due ? 0 : 1]);
		if (!due) assert.equal(core.Finite.get(inner(own.Frame.row_value(frame, 0))), 7);
		assert.equal(own.Engine.unsubscribe(engine, id), true);
	}
});

// Recovery counts in cursor order across scopes. A stale exact row frees capacity beside the folded one.
api.arena(() => {
	const { fields } = ring.LimitsConfig.split(ring.LimitsConfig.new(16_000_000n, 8, 8, 8));
	const hot = ok(ring.HotRing.new(ok(ring.Limits.new(ring.LimitsConfig.make({ ...fields, max_deltas: 1 }))), ok(ring.new_seed(11n, 12n)), clock(NOW)));
	const { fields: live } = own.LiveConfig.split(own.LiveConfig.new());
	const engine = ok(own.Engine.new(hot, own.LiveConfig.make({ ...live, max_groups: 1, max_events: 2, keyframe_every: 1 }), ok(ring.new_seed(13n, 14n))));
	const id = ok(call(own.subscribe_query, engine, hot, clock(NOW), "events('a/**') | count by (region) | every 1s | stale 3s", core.Grant.root()));
	const source = ring.Source.new(1n, core.Grant.root(), core.PrincipalRole.make("System", {}), labels([]));
	const send = (seq, ms, name) => {
		const batch = wire.Batch.new(ok(wire.RunId.new(1n)), seq);
		ok(wire.Batch.push_event(batch, ok(call(wire.Event.new, seq, NOW + ms, "a/" + name, "seen", labels([["region", name]])))));
		assert.equal(ring.IngestOutcome.split(ring.HotRing.ingest(hot, clock(NOW + ms), source, batch)).tag, "Committed");
	};
	const read = (ms) => {
		ok(own.Engine.advance(engine, hot, clock(NOW + ms)));
		const frame = ok(own.Frame.decode(api.copy(types.Vec_u8.split(ok(own.Engine.frame(engine, api.duplicate(id)))))));
		const meta = own.Meta.split(own.Frame.meta(frame)).fields;
		const rows = Array.from({ length: own.Frame.row_count(frame) }, (_, i) =>
			[text(own.Frame.row_key(frame, i, 0)), core.Finite.get(inner(own.Frame.row_value(frame, i)))]);
		return [core.DataQuality.bits(meta.quality), meta.folded, Object.fromEntries(rows)];
	};
	for (let seq = 1n; seq <= 8n; seq++) send(seq, 0n, seq % 2n ? "first" : "other");
	assert.deepEqual(read(0n), [9, 4, { first: 4, null: 4 }]);
	send(9n, 2000n, "other");
	assert.deepEqual(read(2000n), [1, 1, { first: 0, null: 1 }]);
	assert.deepEqual(read(3000n), [1, 1, { null: 0 }]);
	send(10n, 4000n, "fresh");
	assert.deepEqual(read(4000n), [1, 1, { fresh: 1, null: 0 }]);
	assert.deepEqual(read(5000n), [0, 0, { fresh: 0 }]);
});

const answer = (run) => (input) => `${BigInt.asUintN(64, run(api.copy(input)))}`;
replay(api, "metrics_live", { frame: answer(own.frame_case), script: answer(own.live_cases), tail: answer(own.tail_cases) });
console.log("metrics_live wasm32 contract passed");

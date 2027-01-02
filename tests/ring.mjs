import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load } from "../.tmp/crates/metrics_ring/wasm32/index.mjs";
import { bits, replay } from "./common/parity.mjs";

const api = await load();
const { metrics_ring: own, metrics_wire: wire, metrics_core: core, metrics_sketch: sketch, types } = api;
/** Any call moves a handle that it gets by value, so a key that is read with is a copy of the caller's. */
const HotRing = Object.fromEntries(Object.entries(own.HotRing).map(([name, run]) => [name,
	/^(series|point|prefix|event|next(?!_series)|newer|first|last)_/.test(name)
		? (ring, ...args) => run(ring, ...args.map((value) => (value !== null && typeof value === "object" ? api.duplicate(value) : value)))
		: run]));
const encoder = new TextEncoder();
const NOW = 1_000_000n;

/** Calls with every string copied in. */
const call = (run, ...args) => {
	try {
		return run(...args.map((value) => (typeof value === "string" ? api.copy(encoder.encode(value)) : value)));
	} finally {
		api.end();
	}
};
const some = (type, value) => types[`Option_${type}`].make(...(value === null ? ["None", {}] : ["Some", { _0: value }]));
const option = (type, value) => {
	const { tag, fields } = types[`Option_${type}`].split(value);
	return tag === "Some" ? fields._0 : null;
};
const text = (value) => {
	const got = option("str", value);
	return got === null ? null : types.str.split(got);
};
/** The value, or the name of the error and what it has. */
const result = (type, error, value) => {
	const { tag, fields } = types[`Result_${type}_${error}`].split(value);
	return { isOk: tag === "Ok", value: fields._0 };
};
const ok = (type, error, value) => {
	const { isOk, value: got } = result(type, error, value);
	assert.ok(isOk, `${type} failed`);
	return got;
};
const wired = (type, value) => ok(type, "metrics_wire_model_WireError", value);
const sketched = (type, value) => ok(`metrics_sketch_${type}`, "metrics_sketch_mapping_SketchError", value);
const ringError = (value) => {
	const { isOk, value: error } = result("unit", "metrics_ring_error_RingError", value);
	return isOk ? null : own.RingError.split(error).tag;
};
const initError = (type, value) => {
	const { isOk, value: error } = result(type, "metrics_ring_error_RingInitError", value);
	return isOk ? null : own.RingInitError.split(error);
};

const clock = (ms) => own.CollectorTime.new(ms);
const labels = (pairs) => {
	const made = wire.Labels.empty();
	for (const [key, value] of pairs) wired("unit", call(wire.Labels.insert, made, key, value));
	return made;
};
const integer = (value) => wire.SampleValue.make("Counter", { _0: wire.CounterValue.make("Integer", { _0: value }) });
const delta = () => wire.Temporality.make("Delta", { window_ms: 1000n });
const since = (start) => wire.Temporality.make("Cumulative", { start_ms: some("u64", start) });
const root = (id, metadata = []) => own.Source.new(id, core.Grant.root(), core.PrincipalRole.make("System", {}), labels(metadata));
const newBatch = (id) => call(wire.Batch.new, wired("metrics_wire_model_RunId", call(wire.RunId.new, 1n)), id);
const push = (batch, at, scope, name, temporality, value, pairs = []) => {
	const sample = call(wire.MetricSample.new, at, scope, name, labels(pairs), temporality, value);
	wired("unit", wire.Batch.push_sample(batch, wired("metrics_wire_model_MetricSample", sample)));
	return batch;
};
const pushEvent = (batch, seq, at, scope, kind) => {
	const event = call(wire.Event.new, seq, at, scope, kind, labels([]));
	wired("unit", wire.Batch.push_event(batch, wired("metrics_wire_model_Event", event)));
	return batch;
};
const limits = (first, more) => {
	const { fields } = own.LimitsConfig.split(own.LimitsConfig.new(...first));
	return ok("metrics_ring_limits_Limits", "metrics_ring_error_LimitsError", own.Limits.new(own.LimitsConfig.make({ ...fields, ...more })));
};
const seed = (key0, key1) => own.new_seed(key0, key1);
const goodSeed = () => ok("metrics_core_hash_HashSeed", "metrics_ring_error_RingInitError", seed(1n, 2n));
const newRing = (now, first, more = {}) =>
	ok("metrics_ring_table_HotRing", "metrics_ring_error_RingInitError", HotRing.new(limits(first, more), goodSeed(), clock(now)));

/** The answer as text, like `outcome_text` of `ring.rs`. */
const outcome = (value) => {
	const { tag, fields } = own.IngestOutcome.split(value);
	if (tag === "Backpressure") return `Backpressure(${own.BackpressureReason.split(fields._0).tag})`;
	if (tag === "ClockJump") return `ClockJump ${fields.current_ms} ${fields.received_ms}`;
	if (tag !== "Committed") return tag;
	const of = own.CommitSummary.split(fields._0).fields;
	const dropped = of.dropped_cardinality + of.dropped_late + of.dropped_future + of.dropped_kind + of.dropped_range + of.dropped_bytes + of.unmatched_ends;
	return `Committed ${of.stored} ${of.folded} ${dropped} ${of.events_stored} ${of.dropped_events_duplicate + of.dropped_events_limit}`;
};
const seriesKey = (value) => option("metrics_ring_key_SeriesKey", value);
const prefixKey = (value) => option("metrics_ring_key_PrefixKey", value);
const eventKey = (value) => option("metrics_ring_key_EventKey", value);
const follow = (first, next) => {
	const keys = [];
	for (let key = first; key !== null; key = next(key)) keys.push(key);
	return keys;
};
const allSeries = (ring) => {
	const next = (key) => seriesKey(HotRing.next_series(ring, some("metrics_ring_key_SeriesKey", key && api.duplicate(key))));
	return follow(next(null), next);
};
const allEvents = (ring) => follow(eventKey(HotRing.oldest_event(ring)), (key) => eventKey(HotRing.newer_event(ring, key)));
const isOverflow = (ring, key) =>
	own.SeriesClass.split(option("metrics_ring_identity_SeriesClass", HotRing.series_class(ring, key))).tag === "Overflow";
const counter = (value) => {
	const got = option("metrics_wire_model_CounterValue", value);
	if (got === null) return "none";
	const { tag, fields } = wire.CounterValue.split(got);
	return tag === "Integer" ? `${fields._0}` : `f${bits(core.NonNegativeFinite.get(fields._0))}`;
};
const pointKind = (ring, key, at) => own.PointKind.split(option("metrics_ring_series_PointKind", HotRing.point_kind(ring, key, at))).tag;
const dump = (ring) => {
	let all = "";
	for (const key of allSeries(ring)) {
		all += [text(HotRing.series_scope(ring, key)), text(HotRing.series_name(ring, key)),
			isOverflow(ring, key), counter(HotRing.series_total(ring, key))].join(" ");
		for (let at = 0; at < option("u32", HotRing.series_label_count(ring, key)); at++) {
			const isFolded = option("bool", HotRing.series_label_folded(ring, key, at));
			all += ` ${text(HotRing.series_label_key(ring, key, at))}${isFolded ? "*" : `=${text(HotRing.series_label_value(ring, key, at))}`}`;
		}
		for (let at = 0; at < option("u32", HotRing.series_point_count(ring, key)); at++) {
			all += ` ${pointKind(ring, key, at)}@${option("u64", HotRing.point_timestamp_ms(ring, key, at))}:${counter(HotRing.point_counter(ring, key, at))}`;
		}
		all += ";";
	}
	for (const key of allEvents(ring)) {
		all += `${[option("u64", HotRing.event_seq(ring, key)), text(HotRing.event_scope(ring, key)),
			text(HotRing.event_kind(ring, key)), option("u32", HotRing.event_field_count(ring, key))].join(" ")};`;
	}
	return all;
};
const total = (ring, kind, prefix, name) => {
	const selector = ok("metrics_core_scope_ScopeSelector", "metrics_core_scope_CoreError",
		call(core.ScopeSelector.new, core.ScopeKind.make(kind, {}), prefix));
	return option("u64", call(own.delta_total_of, ring, selector, name));
};
const totalOfAll = (ring, name) => option("u64", call(own.delta_total_of_all, ring, name));

/** Every test has an arena of its own, so what it makes goes with it. */
const test = (name, run) => {
	try {
		api.arena(run);
	} catch (error) {
		throw new Error(`${name} failed`, { cause: error });
	}
};

test("the recorded cases", () => {
	const cases = readFileSync(new URL("../rattle/metrics_ring/mir/cases.txt", import.meta.url), "utf8").trim().split("\n");
	for (const line of cases) {
		const [name, input, answer] = line.split(" ");
		const bytes = api.copy(new Uint8Array(Buffer.from(input, "hex")));
		assert.equal(BigInt.asUintN(64, call(own[name], bytes)), BigInt(answer), line);
	}
});

test("series, overflow, histograms and changes", () => {
	const ring = newRing(NOW, [16_000_000n, 8, 8, 1]);
	const source = root(1n, [["node", "n1"]]);
	const send = (id, ...sample) => outcome(HotRing.ingest(ring, clock(NOW), source, push(newBatch(id), NOW, ...sample)));
	const histogram = sketched("exp_ExpHistogram", sketch.ExpHistogram.from_runs(
		sketched("mapping_Scale", sketch.Scale.new(2)), sketched("mapping_BucketLimit", sketch.BucketLimit.new(160)),
		option("metrics_core_number_NonNegativeFinite", core.NonNegativeFinite.new(0)), 1n,
		types.Slice_metrics_sketch_exp_BucketRun.make([sketch.BucketRun.make({ offset: -3, count: 5n })]), types.Slice_metrics_sketch_exp_BucketRun.make([]),
		6n, option("metrics_core_number_Finite", core.Finite.new(4)), some("metrics_sketch_exp_Bounds", null)));
	assert.equal(send(1n, "cdn/a", "bytes", delta(), integer(3n)), "Committed 1 0 0 0 0");
	assert.equal(send(1n, "cdn/a", "bytes", delta(), integer(3n)), "Duplicate");
	assert.equal(send(2n, "cdn/b", "bytes", delta(), integer(4n), [["user", "__other__"]]), "Committed 0 1 0 0 0");
	assert.equal(send(3n, "cdn/a", "latency", since(5n), wire.SampleValue.make("Histogram", { _0: histogram })), "Committed 1 0 0 0 0");
	// Unknown, known, unknown start times split one counter across two wire groups.
	const batch = newBatch(4n);
	for (const [time, start, value] of [[10n, null, 100n], [20n, NOW + 15n, 5n], [30n, null, 110n]]) {
		push(batch, NOW + time, "cdn/a", "resets", since(start), integer(value));
	}
	pushEvent(batch, 9n, NOW, "cdn/a", "joined");
	assert.equal(outcome(HotRing.ingest(ring, clock(NOW + 30n), source, batch)), "Committed 3 0 0 1 0");
	assert.equal(dump(ring), [
		"cdn/a bytes false 3 node=n1 Delta@1000000:3;",
		"cdn/a latency false 6 node=n1 Start@1000000:none;",
		"cdn/a resets false 110 node=n1 Baseline@1000010:0 Reset@1000020:5 Increase@1000030:105;",
		"cdn bytes true 4 node=n1 user=__other__ Delta@1000000:4;",
		"9 cdn/a joined 0;",
	].join(""));
	const latency = allSeries(ring)[1];
	const summary = wire.HistogramSummary.split(option("metrics_wire_batch_HistogramSummary", HotRing.point_histogram(ring, latency, 0))).fields;
	assert.equal(summary.count, 6n);
	const run = option("metrics_sketch_exp_BucketRun", HotRing.point_positive_run(ring, latency, 0, 0));
	assert.deepEqual({ ...sketch.BucketRun.split(run).fields }, { offset: -3, count: 5n });
	const changes = () => follow(option("metrics_ring_delta_IngestDelta", HotRing.next_delta(ring)),
		() => option("metrics_ring_delta_IngestDelta", HotRing.next_delta(ring))).map((change) => own.IngestDelta.split(change).tag);
	assert.deepEqual(changes(), ["Point", "Point", "Point", "Point", "Point", "Point", "EventStored"]);
	// `cdn/b` has no prefix, so only its parent has its total.
	assert.deepEqual(["Exact", "Overflow", "Direct", "Recursive"].map((kind) => total(ring, kind, "cdn", "bytes")), [0n, 4n, 7n, 7n]);
	assert.equal(totalOfAll(ring, "bytes"), 7n);

	// The tree has the same series and events as the tables.
	const scopes = [];
	const visit = (prefix) => {
		const seen = [text(HotRing.prefix_scope(ring, prefix))];
		for (const first of [HotRing.first_series, HotRing.first_overflow]) {
			seen.push(follow(seriesKey(first(ring, prefix)), (key) => seriesKey(HotRing.next_in_prefix(ring, key))).length);
		}
		seen.push(follow(eventKey(HotRing.first_event(ring, prefix)), (key) => eventKey(HotRing.next_event(ring, key))).length);
		scopes.push(seen);
		follow(prefixKey(HotRing.first_child(ring, prefix)), (key) => prefixKey(HotRing.next_sibling(ring, key))).forEach(visit);
	};
	visit(prefixKey(HotRing.root_prefix(ring)));
	assert.deepEqual(scopes, [["", 0, 0, 0], ["cdn", 0, 1, 0], ["cdn/a", 3, 0, 1]]);
	const cdn = prefixKey(call(HotRing.find_prefix, ring, "cdn"));
	assert.equal(option("u64", HotRing.last_overflow_ms(ring, cdn)), NOW);
	assert.equal(option("u64", HotRing.last_cardinality_drop_ms(ring, cdn)), null);

	// A range has its start, but not its end.
	const resets = allSeries(ring)[2];
	const within = (from, start, end) => option("u32", HotRing.next_in_range(ring, resets, from,
		option("metrics_core_time_TimeRange", core.TimeRange.closed(start, end))));
	assert.deepEqual([within(0, NOW + 11n, NOW + 20n), within(0, NOW + 20n, NOW + 21n), within(0, NOW + 11n, NOW + 31n)], [null, 1, 1]);

	const older = HotRing.seal(ring);
	send(5n, "cdn/a", "bytes", delta(), integer(1n));
	const newer = HotRing.seal(ring);
	assert.equal(own.SealToken.cursor(newer), 8n);
	assert.equal(ringError(HotRing.mark_flushed(ring, newer)), null);
	assert.equal(ringError(HotRing.mark_flushed(ring, older)), "StaleSeal");
	assert.equal(HotRing.flushed_cursor(ring), 8n);
});

test("only a flush releases pinned points and events", () => {
	const ring = newRing(NOW, [16_000_000n, 8, 8, 8], {
		keep_unflushed: true, max_points_per_series: 5, max_events_per_scope: 1,
	});
	const source = root(1n);
	const send = (batch) => outcome(HotRing.ingest(ring, clock(NOW), source, batch));
	const point = (id) => push(newBatch(id), NOW, "a", "n", delta(), integer(id));
	for (let id = 1n; id <= 5n; id++) assert.equal(send(point(id)), "Committed 1 0 0 0 0");
	assert.equal(send(pushEvent(newBatch(6n), 1n, NOW, "a", "seen")), "Committed 0 0 0 1 0");
	const seal = HotRing.seal(ring);
	const before = dump(ring);
	assert.equal(send(point(7n)), "Backpressure(Unflushed)");
	assert.equal(send(pushEvent(newBatch(8n), 2n, NOW, "a", "seen")), "Backpressure(Unflushed)");
	assert.equal(dump(ring), before);
	assert.equal(ringError(HotRing.mark_flushed(ring, seal)), null);
	assert.equal(send(point(7n)), "Committed 1 0 0 0 0");
	assert.equal(send(pushEvent(newBatch(8n), 2n, NOW, "a", "seen")), "Committed 0 0 0 1 0");
	assert.equal(send(point(7n)), "Duplicate");
});

test("a queue of changes that is full says so until it is synced", () => {
	const ring = newRing(NOW, [16_000_000n, 8, 8, 8], { max_deltas: 2 });
	const source = root(1n);
	const send = (id) => HotRing.ingest(ring, clock(NOW), source, push(newBatch(id), NOW, "a", "n", delta(), integer(1n)));
	const next = () => option("metrics_ring_delta_IngestDelta", HotRing.next_delta(ring));
	for (const id of [1n, 2n, 3n]) send(id);
	assert.equal(HotRing.is_lagged(ring), true);
	assert.equal(next(), null);
	HotRing.resync(ring);
	send(4n);
	assert.equal(HotRing.is_lagged(ring), false);
	assert.equal(own.IngestDelta.split(next()).tag, "Point");
	assert.equal(next(), null);
});

test("event drop watermarks are scoped and late events do not stamp them", () => {
	const ring = newRing(NOW, [16_000_000n, 8, 8, 1], { max_events: 8, max_events_per_scope: 8 });
	const source = root(1n);
	const batch = newBatch(1n);
	pushEvent(batch, 1n, NOW, "a/x", "seen");
	pushEvent(batch, 2n, NOW, "b/y", "seen");
	assert.equal(outcome(HotRing.ingest(ring, clock(NOW), source, batch)), "Committed 0 0 0 1 1");
	const rootKey = prefixKey(HotRing.root_prefix(ring));
	assert.equal(option("u64", HotRing.last_event_drop_ms(ring, rootKey)), NOW);
	assert.equal(HotRing.last_event_drop_seq(ring, rootKey), 1n);
	const a = prefixKey(call(HotRing.find_prefix, ring, "a"));
	assert.equal(option("u64", HotRing.last_event_drop_ms(ring, a)), null);

	const late = newRing(NOW, [16_000_000n, 8, 8, 1], { window_ms: 1000n, max_future_ms: 10n });
	const keep = newBatch(1n);
	pushEvent(keep, 1n, NOW, "kept", "seen");
	assert.equal(outcome(HotRing.ingest(late, clock(NOW), source, keep)), "Committed 0 0 0 1 0");
	for (const [id, at] of [[2n, NOW - 1001n], [3n, NOW + 11n]]) {
		const one = newBatch(id);
		pushEvent(one, id, at, "kept", "late");
		assert.equal(outcome(HotRing.ingest(late, clock(NOW), source, one)), "Committed 0 0 0 0 1");
	}
	const kept = prefixKey(call(HotRing.find_prefix, late, "kept"));
	assert.equal(option("u64", HotRing.last_event_drop_ms(late, kept)), null);
	assert.equal(HotRing.last_event_drop_seq(late, kept), 0n);
});

test("what is refused changes nothing, and can come again", () => {
	const ring = newRing(NOW, [16_000_000n, 8, 8, 8], { max_emitters: 1, max_clock_jump_ms: 1000n });
	const tenant = (role, scope) => own.Source.new(7n,
		ok("metrics_core_scope_Grant", "metrics_core_scope_CoreError", call(core.Grant.parse, scope)),
		core.PrincipalRole.make(role, {}), labels([]));
	const send = (source, now, ...scopes) => {
		const batch = newBatch(1n);
		for (const [scope, name] of scopes) push(batch, NOW, scope, name, delta(), integer(1n));
		return outcome(HotRing.ingest(ring, clock(now), source, batch));
	};
	const acme = tenant("Tenant", "acme");
	const bytes = HotRing.memory_bytes(ring);
	assert.equal(send(acme, NOW, ["acme/a", "n"], ["acmes", "n"]), "Unauthorized");
	assert.equal(send(acme, NOW, ["acme/a", "n"], ["acme/a", "moq.n"]), "Unauthorized");
	assert.equal(send(tenant("Relay", "acme"), NOW, ["acme/a", "n"], ["other", "n"]), "Unauthorized");
	assert.equal(send(acme, NOW + 1001n, ["acme/a", "n"]), "ClockJump 1000000 1001001");
	assert.equal(ringError(HotRing.sweep(ring, clock(NOW + 1001n))), "ClockJump");
	assert.deepEqual([dump(ring), HotRing.memory_bytes(ring), HotRing.prefix_count(ring)], ["", bytes, 1]);
	assert.equal(send(tenant("Relay", "acme"), NOW, ["acme/.hidden", "moq.n"]), "Committed 1 0 0 0 0");
	assert.equal(send(acme, NOW, ["acme/a", "n"]), "Duplicate");
	assert.equal(send(root(8n), NOW, ["other", "n"]), "Backpressure(EmitterTableFull)");
	HotRing.advance_clock(ring, clock(NOW + 10_000_000n));
	assert.equal(ringError(HotRing.sweep(ring, clock(NOW + 10_000_000n))), null);
	assert.deepEqual([dump(ring), HotRing.memory_bytes(ring)], ["", bytes]);
	const stats = own.Stats.split(HotRing.stats(ring)).fields;
	assert.deepEqual([stats.unauthorized_batches, stats.clock_jumps, stats.backpressure_batches], [3n, 2n, 1n]);
});

test("a ring says why it can't be made", () => {
	assert.equal(initError("metrics_core_hash_HashSeed", seed(0n, 0n)).tag, "DegenerateSeed");
	const small = initError("metrics_ring_table_HotRing", HotRing.new(limits([1000n, 8, 8, 8]), goodSeed(), clock(NOW)));
	assert.equal(small.tag, "InsufficientMemoryBudget");
	assert.equal(small.fields.max_bytes, 1000n);
	const required = small.fields.required_bytes;
	assert.notEqual(initError("metrics_ring_table_HotRing", HotRing.new(limits([required - 1n, 8, 8, 8]), goodSeed(), clock(NOW))), null);
	const ring = newRing(NOW, [required, 8, 8, 8]);
	assert.equal(HotRing.memory_bytes(ring), required);
	assert.notEqual(HotRing.ring_epoch(ring), 0n);
});

test("a restart counts no lifetime again", () => {
	const ring = newRing(NOW, [16_000_000n, 8, 8, 8]);
	const scope = ok("metrics_core_scope_Scope", "metrics_core_scope_CoreError", call(core.Scope.parse, "a"));
	const last = wire.CounterValue.make("Integer", { _0: 100n });
	const seeded = call(api.metrics_ring.seed_counter_baseline, ring, scope, "known", labels([]), some("u64", 5n), NOW - 20n, last);
	assert.equal(ok("bool", "metrics_ring_error_RingError", seeded), true);
	assert.equal(HotRing.series_count(ring), 0);
	HotRing.set_forgotten_ms(ring, NOW - 10n);
	const batch = newBatch(1n);
	for (const name of ["known", "unknown"]) push(batch, NOW, "a", name, since(5n), integer(130n));
	assert.equal(outcome(HotRing.ingest(ring, clock(NOW), root(1n), batch)), "Committed 2 0 0 0 0");
	assert.equal(dump(ring), "a known false 30 Increase@1000000:30;a unknown false 0 Baseline@1000000:0;");
});

const snapshot = (sum, count = 1n) => sketched("exp_ExpHistogram", sketch.ExpHistogram.from_runs(
	sketched("mapping_Scale", sketch.Scale.new(2)), sketched("mapping_BucketLimit", sketch.BucketLimit.new(160)),
	option("metrics_core_number_NonNegativeFinite", core.NonNegativeFinite.new(0)), 0n,
	types.Slice_metrics_sketch_exp_BucketRun.make([sketch.BucketRun.make({ offset: 0, count })]), types.Slice_metrics_sketch_exp_BucketRun.make([]),
	count, option("metrics_core_number_Finite", core.Finite.new(sum)), some("metrics_sketch_exp_Bounds", null)));

test("seeded histograms are remembered on eviction and a baseline never subtracts", () => {
	const ring = newRing(NOW, [16_000_000n, 8, 8, 8], { idle_ttl_ms: 10n });
	const scope = ok("metrics_core_scope_Scope", "metrics_core_scope_CoreError", call(core.Scope.parse, "a"));
	const seed = (start) => result("bool", "metrics_ring_error_RingError",
		call(own.seed_histogram_baseline, ring, scope, "h", labels([]), some("u64", start), NOW, snapshot(1)));
	assert.equal(seed(NOW + 1n).isOk, false);
	assert.equal(HotRing.prefix_count(ring), 1);
	assert.equal(seed(1n).value, true);
	const at = NOW + 11n;
	assert.equal(ringError(HotRing.sweep(ring, clock(at))), null);
	assert.equal(HotRing.prefix_count(ring), 1);
	const batch = newBatch(1n);
	push(batch, at, "a", "h", since(1n), wire.SampleValue.make("Histogram", { _0: snapshot(-Number.MAX_VALUE) }));
	push(batch, at + 1n, "a", "h", since(null), wire.SampleValue.make("EndOfSeries", {}));
	push(batch, at + 2n, "a", "h", since(null), wire.SampleValue.make("Histogram", { _0: snapshot(Number.MAX_VALUE, 2n) }));
	assert.equal(outcome(HotRing.ingest(ring, clock(at), root(1n), batch)), "Committed 3 0 0 0 0");
	const [key] = allSeries(ring);
	assert.equal(counter(HotRing.series_total(ring, key)), "0");
	assert.deepEqual([0, 2].map(i => pointKind(ring, key, i)), ["Baseline", "Baseline"]);
});

test("ingest uses the incoming clock and skips future histogram storage", () => {
	const config = { max_emitters: 1, window_ms: 1000n, idle_ttl_ms: 1000n, max_future_ms: 0n };
	const size = HotRing.memory_bytes(newRing(NOW, [16_000_000n, 8, 8, 8], config));
	const ring = newRing(NOW, [size, 8, 8, 8], config);
	const batch = (id, at) => push(newBatch(id), at, "a", "h", delta(), wire.SampleValue.make("Histogram", { _0: snapshot(1) }));
	for (const [id, now] of [[1n, NOW], [2n, NOW + 1001n]]) {
		const next = batch(id, now + 1n);
		assert.equal(outcome(HotRing.ingest(ring, clock(now), root(id), next)), "Committed 0 0 1 0 0");
	}
	const { fields } = own.LimitsConfig.split(own.LimitsConfig.new(16_000_000n, 8, 8, 8));
	assert.equal(api.split(own.Limits.new(own.LimitsConfig.make({ ...fields, max_symbols: 15 }))).tag, "Err");
});

const smallRing = () => newRing(110n, [16_000_000n, 8, 4, 2], {
	max_prefixes: 16, max_points_per_series: 8, max_overflow_names: 8, max_label_values: 2, max_detail_series: 4, max_prefix_detail: 2,
	max_symbols: 128, max_events: 4, max_events_per_scope: 2, max_emitters: 2, max_deltas: 64,
});
replay(api, "metrics_ring", {
	frame: (input) => {
		const { isOk, value } = result("metrics_wire_batch_Batch", "metrics_wire_model_WireError", wire.Batch.decode(api.copy(input)));
		if (!isOk) return wire.WireError.split(value).tag;
		const ring = smallRing();
		return `${outcome(HotRing.ingest(ring, clock(110n), root(1n), value))};${dump(ring)}`;
	},
	script: (input) => `${BigInt.asUintN(64, own.ring_cases(api.copy(input)))}`,
	points: (input) => `${BigInt.asUintN(64, own.point_cases(api.copy(input)))}`,
});
console.log("metrics_ring wasm32 contract passed");

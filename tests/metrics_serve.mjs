import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load } from "../.tmp/crates/metrics_serve/wasm32/index.mjs";
import { hex, replay } from "./common/parity.mjs";

const api = await load();
const { metrics_serve: own, metrics_store: store, metrics_live: live, metrics_query: query, metrics_block: block, metrics_core: core, metrics_wire: wire, types } = api;
const encoder = new TextEncoder();
const START = 1_699_999_200_000n;
const HOUR = 3_600_000n;

/** Calls with every string copied in. */
const call = (run, ...args) => run(...args.map((value) => (typeof value === "string" ? api.copy(encoder.encode(value)) : value)));
/** What an `Option` or `Result` has, or nothing. */
const inner = (value) => {
	const { tag, fields } = api.split(value);
	if (tag === "Some" || tag === "Ok") return fields[0];
	return tag === "None" ? null : assert.fail(api.split(fields[0]).tag);
};
const failure = (value) => {
	const { tag, fields } = api.split(value);
	return tag === "Err" ? api.split(fields[0]).tag : null;
};
const text = (value) => {
	const got = inner(value);
	return got === null ? null : types.str.split(got);
};
const range = (count) => Array.from({ length: Number(count) }, (_, at) => at);
const grant = (scope, role = "Tenant") => inner(core.ReadGrant.new(scope === null ? core.Grant.root() : inner(call(core.Grant.parse, scope)), core.PrincipalRole.make(role, {})));
const slice = (value) => types.Slice_u8.split(value).slice();
const trackOf = (asked) => types.String.split(inner(query.name_plan(inner(call(query.parse, asked)))));
const scopeOf = (asked) => asked.split("'")[1].replace(/[*]+$/, "").replace(/[/]$/, "");

/** What a header says, without the rest of its group. */
function headerOf(group) {
	const header = inner(own.read_header(api.copy(group)));
	if (header === null) return null;
	const { frame_ts_ms, frame_index: sequence, quality, is_keyframe } = own.TimedFrameHeader.split(header).fields;
	return { frame_ts_ms, sequence, quality: core.DataQuality.bits(quality), is_keyframe };
}

api.arena(() => {
	const cases = readFileSync(new URL("../rattle/metrics_serve/mir/cases.txt", import.meta.url), "utf8").trim().split("\n");
	assert.equal(cases.length, 3);
	for (const line of cases) assert.equal(own[line.split(" ")[0]](api.copy(new Uint8Array())), true, line);
	assert.equal(own.timescale(), 1000);
});

// A grant for another scope opens neither a query nor a preset, and a preset is the query that it has.
api.arena(() => {
	const asked = "metrics('cdn/p1/**', 'bytes') | increase(1s) | sum";
	const router = inner(call(own.TrackRouter.new, "cdn/p1"));
	inner(call(own.TrackRouter.add_preset, router, "totals", asked));
	assert.equal(failure(call(own.TrackRouter.add_preset, router, "wide", asked.replace("cdn/p1", "cdn"))), "Unauthorized");
	const ask = (path, scope) => call(own.TrackRouter.resolve_for, router, path, grant(scope));
	const paths = [trackOf(asked), "cdn/p1/.metrics/view/totals"];
	const views = inner(own.Views.new(own.ServeConfig.new(), inner(core.HashSeed.new(1n, 2n))));
	const keys = paths.map((path) => {
		for (const scope of ["cdn/p2", "edge", "cdn/p1/below", "cdn/p"]) assert.equal(failure(ask(path, scope)), "Unauthorized", `${path} by ${scope}`);
		return own.Views.key_of(views, api.copy(slice(own.ResolvedTrack.canonical(inner(ask(path, "cdn"))))));
	});
	assert.equal(keys[0], keys[1]);
	for (const path of [trackOf(asked.replace("p1", "p2")), "cdn/p2/.metrics/view/totals", "cdn/p1/.metrics/view/none", ""]) {
		assert.equal(failure(ask(path, "cdn")), "Unauthorized", path);
	}
	// Relay root grants cannot resolve `.self` query tracks or presets; only System can.
	const selfAsked = "metrics('.self', 'server.samples') | increase(1s) | sum";
	const selfRouter = inner(call(own.TrackRouter.new, ".self"));
	inner(call(own.TrackRouter.add_preset, selfRouter, "own", selfAsked));
	for (const path of [trackOf(selfAsked), ".self/.metrics/view/own"]) {
		assert.equal(failure(call(own.TrackRouter.resolve_for, selfRouter, path, grant(null, "Relay"))), "Unauthorized", path);
		assert.equal(failure(call(own.TrackRouter.resolve_for, selfRouter, path, grant("cdn", "Tenant"))), "Unauthorized", path);
		inner(call(own.TrackRouter.resolve_for, selfRouter, path, grant(null, "System")));
	}

	// Both are one view, which goes after the grace.
	const subscribe = (path) => own.Subscription.split(inner(own.Views.subscribe(views, inner(ask(path, "cdn/p1")), START))).fields;
	const [first, second] = paths.map(subscribe);
	assert.deepEqual([first.is_new, second.is_new, own.Views.view_count(views)], [true, false, 1]);
	const id = () => api.duplicate(first.view);
	for (const now of [10n, 20n]) assert.equal(own.Views.unsubscribe(views, id(), now), true);
	assert.equal(own.Views.unsubscribe(views, id(), 30n), false);
	assert.equal(inner(own.Views.next_expiry_ms(views)), 10_020n);
	assert.equal(inner(own.Views.expire(views, 10_019n)), null);
	assert.notEqual(inner(own.Views.expire(views, 10_020n)), null);
	assert.equal(own.Views.view_count(views), 0);
});

/** The limits of `World::with`, and `max_groups`. */
function configs([max_series, max_series_per_scope, max_children_per_prefix, max_groups]) {
	const ha = store.DurabilityMode.make("HaMicroBlockOnly", { ha_confirmed: true });
	const { fields } = store.StoreConfig.split(store.StoreConfig.new(ha));
	const limits = store.StoreConfig.make({
		...fields, max_ring_bytes: 32n << 20n, max_series, max_series_per_scope, max_children_per_prefix,
		max_points_per_series: 1100, max_events_per_scope: 1100, max_emitters: 4,
	});
	const serve = own.ServeConfig.split(own.ServeConfig.new()).fields;
	const bounds = live.LiveConfig.split(serve.live).fields;
	const config = own.ServeConfig.make({ ...serve, live: live.LiveConfig.make({ ...bounds, max_groups }) });
	return { limits, config };
}

function tiers() {
	const { fields } = store.CompactConfig.split(store.CompactConfig.new());
	return store.CompactConfig.make({ ...fields, raw_ms: 30n * HOUR, minute_ms: 60n * HOUR, hour_ms: 100n * HOUR });
}

/** Does all that a script of `metrics_serve.rs` says: a store, its blocks and their rollups, and streams over them. */
class Host {
	constructor(limits, now) {
		const { limits: bounds, config } = configs(limits);
		this.config = config;
		this.engine = inner(store.Engine.new(bounds, 1n, 2n, now));
		this.objects = new Map();
		this.follows = [];
		const source = store.FrameSource.new(1n, core.Grant.root(), core.PrincipalRole.make("System", {}), wire.Labels.empty());
		this.source = types.Vec_u8.split(inner(store.FrameSource.encode(source))).slice();
	}

	frame(now, bytes) {
		const envelope = inner(store.Envelope.new(api.copy(this.source)));
		inner(store.Envelope.push_frame(envelope, api.copy(bytes)));
		inner(store.Engine.admit(this.engine, now, envelope));
		inner(store.Engine.apply(this.engine, now, envelope));
	}

	flush(now) {
		const { engine, objects } = this;
		if (!inner(store.Engine.seal(engine, now))) return;
		for (let page; (page = inner(store.Engine.page(engine))) !== null; ) inner(store.Engine.supply(engine, types.Vec_u8.make(slice(page))));
		inner(store.Engine.close(engine));
		for (const at of range(store.Engine.flush_block_count(engine))) {
			objects.set(text(store.Engine.flush_key(engine, BigInt(at))), slice(inner(store.Engine.flush_bytes(engine, BigInt(at)))));
		}
		inner(store.Engine.commit(engine));
	}

	/** A page as it is stored, which is how it was before too. */
	page(name, at) {
		const stored = api.copy(this.objects.get(name));
		const index = inner(block.Index.open(stored, BigInt(this.objects.get(name).length)));
		return slice(inner(block.Index.stored(index, at, stored)));
	}

	compact(now, tenant) {
		const { objects } = this;
		const { Compactor } = store;
		const before = inner(store.Engine.compact_before(this.engine));
		const compactor = inner(Compactor.new(types.Option_str.make("Some", { _0: types.str.make(tenant) }), tiers()));
		for (const name of [...objects.keys()].sort()) if (name.startsWith(`${tenant}/`)) inner(call(Compactor.add, compactor, name, api.copy(objects.get(name)), before));
		while (inner(Compactor.plan(compactor, now))) {
			for (let wanted; (wanted = inner(Compactor.wants(compactor))) !== null; ) {
				const [from, page] = Object.values(api.split(wanted).fields);
				inner(Compactor.read(compactor, api.copy(this.page(text(Compactor.key(compactor, from)), store.PageSpan.split(page).fields.at))));
			}
			if (!inner(Compactor.finish(compactor))) continue;
			for (let page; (page = inner(Compactor.page(compactor))) !== null; ) inner(Compactor.supply(compactor, types.Vec_u8.make(slice(page))));
			const [name, bytes] = [text(Compactor.output_key(compactor)), slice(inner(Compactor.output_bytes(compactor)))];
			inner(call(Compactor.add, compactor, name, api.copy(bytes), before));
			objects.set(name, bytes);
		}
		const leased = inner(store.Engine.leased(this.engine));
		const expiry = inner(Compactor.expired(compactor, now, leased, this.engine));
		for (const at of types.Vec_usize.split(inner(store.Expiry.recorded(expiry, this.engine)))) objects.delete(text(Compactor.key(compactor, at)));
	}

	history(id) {
		const { engine, objects } = this;
		const { Engine } = store;
		for (const at of [0n, 1n]) {
			const prefix = text(Engine.list_prefix(engine, id(), at));
			if (prefix === null) break;
			for (const name of [...objects.keys()].sort()) if (name.startsWith(prefix)) inner(call(Engine.offer, engine, id(), name));
		}
		inner(Engine.offered(engine, id()));
		do {
			for (let name; (name = text(Engine.wants_block(engine, id()))) !== null; ) inner(Engine.add_block(engine, id(), api.copy(objects.get(name))));
		} while (!inner(Engine.plan_reads(engine, id())));
		for (let name; (name = text(Engine.wants_page_of(engine, id()))) !== null; ) {
			const page = inner(Engine.wants_page(engine, id()));
			inner(Engine.supply_page(engine, id(), api.copy(this.page(name, store.PageSpan.split(page).fields.at))));
		}
		return inner(Engine.take_history(engine, id()));
	}

	/** Opens a stream by the name of its track, as a subscriber does. An end of 0 is none. */
	open(now, start, end, asked) {
		const router = inner(call(own.TrackRouter.new, scopeOf(asked)));
		const track = inner(call(own.TrackRouter.resolve_for, router, trackOf(asked), grant(scopeOf(asked))));
		const seed = inner(core.HashSeed.new(7n, 8n));
		const stream = inner(end === 0n ? own.QueryStream.subscribe(track, start, this.config, seed) : own.FetchCursor.open(track, inner(core.TimeRange.closed(start, end)), this.config, seed));
		const source = inner(own.open_source(this.engine, stream, tiers(), now));
		const id = () => api.duplicate(source);
		inner(own.QueryStream.push(stream, this.history(id), now));
		this.follows.push({ stream, id, isLive: end === 0n });
	}

	/** All groups that are due. */
	groups({ stream, id, isLive }, now) {
		const groups = [];
		const drain = () => {
			for (let group; (group = inner(inner(own.QueryStream.poll(stream, now)))) !== null; ) {
				groups.push(own.TrackEvent.split(group));
			}
		};
		if (!own.QueryStream.wants_frame(stream)) drain();
		if (isLive) {
			const frame = inner(inner(store.Engine.poll(this.engine, id(), now)));
			if (frame !== null) inner(own.QueryStream.push(stream, frame, now));
			drain();
		}
		return groups;
	}
}

function hash(bytes) {
	let hash = 0xcbf2_9ce4_8422_2325n;
	for (const byte of bytes) hash = BigInt.asUintN(64, (hash ^ BigInt(byte)) * 0x0100_0000_01b3n);
	return hash.toString(16).padStart(16, "0");
}

function serves(script) {
	const view = new DataView(script.buffer, script.byteOffset, script.length);
	const answers = [];
	let host = null;
	for (let at = 0; at < script.length; ) {
		const [what, now, length] = [script[at], view.getBigUint64(at + 1, true), view.getUint32(at + 9, true)];
		const bytes = script.slice(at + 13, at + 13 + length);
		const ask = new DataView(bytes.buffer);
		at += 13 + length;
		if (what === 0) host = new Host([0, 4, 8, 12].map((from) => ask.getUint32(from, true)), now);
		else if (what === 1) host.frame(now, bytes);
		else if (what === 2) host.flush(now);
		else if (what === 3) host.compact(now, new TextDecoder().decode(bytes));
		else if (what === 4) host.open(now, ask.getBigUint64(0, true), ask.getBigUint64(8, true), new TextDecoder().decode(bytes.slice(16)));
		else {
			for (const [stream, follow] of host.follows.entries()) {
				for (const { tag, fields } of host.groups(follow, now)) {
					if (tag === "EmptySpan") {
						answers.push(`${stream} gap ${fields.start_ms} ${fields.end_ms}`);
						continue;
					}
					const key = fields.group_key_ms;
					if (tag === "EndGroup") {
						const end = own.GroupEnd.split(fields.end);
						answers.push(`${stream} end ${key} ${end.tag === "Implicit" ? "implicit" : Object.values(end.fields)[0]}`);
						continue;
					}
					const group = types.Vec_u8.split(fields.payload ?? fields.frame_0_payload).slice();
					const prev = tag === "StartGroup" ? own.Prev.split(fields.prev) : null;
					const link = prev === null ? "delta" : prev.tag === "Unknown" ? "unknown" : Object.values(prev.fields)[0];
					const { frame_ts_ms, sequence, quality, is_keyframe } = headerOf(group);
					if (prev === null) assert.deepEqual([fields.frame_index, fields.frame_ts_ms], [sequence, frame_ts_ms]);
					answers.push(`${stream} ${key} ${link} ${frame_ts_ms} ${sequence} ${quality} ${Number(is_keyframe)} ${hash(group)}`);
				}
			}
		}
	}
	const router = inner(call(own.TrackRouter.new, "cdn"));
	inner(call(own.TrackRouter.add_preset, router, "sum", "metrics('cdn/**', 'bytes') | increase(1s) | sum | stale 5s"));
	const snapshot = inner(own.CatalogGroup.snapshot(router, grant(null, "Relay"), host.engine, host.config, inner(core.HashSeed.new(7n, 8n)), START));
	const { payload, end } = own.CatalogGroup.split(snapshot).fields;
	assert.equal(own.GroupEnd.split(end).tag, "Implicit");
	answers.push(`catalog ${hash(types.Vec_u8.split(payload).slice())}`);
	return answers.join("\n");
}
replay(api, "metrics_serve", { serves });

/** Someone who only gets groups. */
class Reader {
	rows = new Map();
	events = [];

	read(group) {
		const { Frame } = live;
		const frame = inner(Frame.decode(api.copy(group)));
		const meta = live.Meta.split(Frame.meta(frame)).fields;
		const header = headerOf(group);
		assert.deepEqual([header.frame_ts_ms, header.sequence, header.is_keyframe], [meta.timestamp_ms, meta.sequence, meta.is_keyframe]);
		if (meta.is_keyframe) [this.rows, this.events] = [new Map(), []];
		if (live.FrameKind.split(meta.kind).tag === "Events") {
			for (const row of range(Frame.row_count(frame))) this.events.push(inner(Frame.event_seq(frame, row)));
		} else {
			for (const at of range(Frame.removed_count(frame))) assert.ok(this.rows.delete(inner(Frame.removed_id(frame, at))));
			for (const row of range(Frame.row_count(frame))) {
				const [id, value] = [inner(Frame.row_id(frame, row)), core.Finite.get(inner(Frame.row_value(frame, row)))];
				if (row < Frame.named_count(frame)) this.rows.set(id, [text(Frame.row_key(frame, row, 0)), value]);
				else this.rows.get(id)[1] = value;
			}
		}
		const rows = [...this.rows.values()].map(([key, value]) => `${key}=${value}`).sort();
		return [Number(header.frame_ts_ms - START), header.is_keyframe, header.quality, rows, this.events.map(Number)];
	}
}

// The recorded groups are from Rust, and say here what they say there.
const fixture = readFileSync(new URL("./fixtures/metrics_serve_timed_group.hex", import.meta.url), "utf8").trim().split("\n")
	.map((line) => line.split(" ")).map(([name, group]) => [name, new Uint8Array(Buffer.from(group, "hex"))]);
api.arena(() => {
	const said = { load: [], events: [] };
	const readers = { load: new Reader(), events: new Reader() };
	for (const [name, group] of fixture) said[name].push(readers[name].read(group));
	assert.deepEqual(said.load[0], [999, true, 1, ["eu=-1.5", "null=6.25", "sa=8"], []]);
	assert.deepEqual(said.load[1], [1999, false, 1, ["eu=0.5", "null=6.25", "sa=8"], []]);
	assert.deepEqual(said.load[2].slice(3), [["eu=1.5"], []]);
	assert.deepEqual(said.load.at(-1).slice(3), [[], []]);
	assert.deepEqual(said.events, [[50, true, 0, [], [1]], [1999, false, 0, [], [1, 2]]]);
});

// A header that is cut off is none, and one of other bytes is none or what they say.
api.arena(() => {
	const [, group] = fixture[0];
	for (const end of range(group.length)) assert.equal(headerOf(group.slice(0, end)) === null, end < 60, `${end} bytes of ${hex(group)}`);
	for (const at of range(4)) assert.equal(headerOf(group.with(at, group[at] ^ 1)), null);
});
console.log("metrics_serve wasm32 contract passed");

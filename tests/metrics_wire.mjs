import assert from "node:assert/strict";
import { load as loadGC } from "../.tmp/js/index.mjs";
import { load as loadLLVM } from "../.tmp/wasm32/index.mjs";

const gc = await loadGC();
const llvm = await loadLLVM();
const gcWire = gc.metrics_wire;
const llvmWire = llvm.metrics_wire;

function call(api, functionName, data) {
	const region = api.copy(data);
	try {
		return api.metrics_wire[functionName](region);
	} finally {
		api.end();
	}
}

function encode(api, data) {
	const region = api.copy(data);
	try {
		const owned = api.metrics_wire.encode_bytes(region);
		try {
			return api.types.Vec.bytes(owned);
		} finally {
			owned[Symbol.dispose]();
		}
	} finally {
		api.end();
	}
}

function encodeRich(api) {
	const region = api.copy(new Uint8Array());
	try {
		const owned = api.metrics_wire.rich_bytes(region);
		try {
			return api.types.Vec.bytes(owned);
		} finally {
			owned[Symbol.dispose]();
		}
	} finally {
		api.end();
	}
}

function ownedBytes(owned, api) {
	try {
		return api.types.Vec.bytes(owned);
	} finally {
		owned[Symbol.dispose]();
	}
}

function newBatch(api, batchId) {
	return ownedBytes(api.metrics_wire.wire_bytes_new(batchId), api);
}

function pushBytes(api, functionName, data, ...args) {
	const region = api.copy(data);
	const staged = args.map((value) => typeof value === "string" ? api.copy(new TextEncoder().encode(value)) : value);
	try {
		return ownedBytes(api.metrics_wire[functionName](region, ...staged), api);
	} finally {
		api.end();
	}
}

function callIndex(api, functionName, data, index) {
	const region = api.copy(data);
	try {
		return api.metrics_wire[functionName](region, index);
	} finally {
		api.end();
	}
}

function buildBatch(api) {
	let frame = newBatch(api, 77n);
	frame = pushBytes(api, "wire_bytes_push_counter", frame, 100n, "tenant/service", "requests", 9007199254740993n);
	frame = pushBytes(api, "wire_bytes_push_counter", frame, 101n, "tenant/service", "requests", 9007199254740994n);
	frame = pushBytes(api, "wire_bytes_push_gauge", frame, 102n, "tenant/service", "temperature", -17n);
	frame = pushBytes(api, "wire_bytes_push_counter_float", frame, 103n, "tenant/service", "ratio", 0x3ff0000000000000n);
	frame = pushBytes(api, "wire_bytes_push_gauge_float", frame, 104n, "tenant/service", "load", 0x3fe0000000000000n);
	frame = pushBytes(api, "wire_bytes_push_end_of_series", frame, 105n, "tenant/service", "ended");
	frame = pushBytes(api, "wire_bytes_push_event", frame, 42n, 106n, "tenant/service", "ready");
	return frame;
}

const cases = [new Uint8Array(), new Uint8Array([0]), new TextEncoder().encode("MW01"), new TextEncoder().encode("MW01\x01")];
let state = 0x6d2b79f5;
for (let length = 0; length < 128; length++) {
	const size = (length * 37) % 1025;
	const data = new Uint8Array(size);
	for (let index = 0; index < size; index++) {
		state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
		data[index] = state >>> 24;
	}
	cases.push(data);
}
cases.push(new Uint8Array(1024 * 1024 + 1).fill(0xff));

for (const data of cases) {
	assert.equal(call(gc, "wire_cases", data), call(llvm, "wire_cases", data));
	assert.equal(call(gc, "hostile_case", data), call(llvm, "hostile_case", data));
	assert.equal(call(gc, "finite_case", data), call(llvm, "finite_case", data));
}

assert.equal(call(gc, "wire_cases", new Uint8Array()), 2n);
assert.equal(call(gc, "hostile_case", new Uint8Array()), 2n);
assert.equal(call(gc, "hostile_case", new Uint8Array([0])), 1n);
assert.equal(call(gc, "finite_case", new Uint8Array([0])), 1n);
assert.equal(call(gc, "finite_case", new Uint8Array([1])), 0n);
assert.equal(call(gc, "finite_case", new Uint8Array([2])), 0n);
assert.equal(call(gc, "finite_case", new Uint8Array([3])), 0n);

const encodedGC = encode(gc, new Uint8Array());
const encodedLLVM = encode(llvm, new Uint8Array());
assert.deepEqual(encodedGC, encodedLLVM);
assert.equal(call(gc, "decode_batch_id", encodedGC), 9n);
assert.equal(call(llvm, "decode_batch_id", encodedLLVM), 9n);
const richGC = encodeRich(gc);
const richLLVM = encodeRich(llvm);
assert.deepEqual(richGC, richLLVM);
assert.equal(call(gc, "decode_batch_id", richGC), 10n);
assert.equal(call(llvm, "decode_batch_id", richLLVM), 10n);

for (const frame of [encodedGC, richGC]) {
	for (const cut of [0, 1, 5, 16, 32, 64, 128]) {
		if (cut < frame.length) {
			const truncated = frame.slice(0, cut);
			assert.equal(call(gc, "hostile_case", truncated), call(llvm, "hostile_case", truncated));
		}
	}
	for (const index of [0, 4, 17, 31, 63]) {
		if (index < frame.length) {
			const mutated = frame.slice();
			mutated[index] ^= 0x5a;
			assert.equal(call(gc, "hostile_case", mutated), call(llvm, "hostile_case", mutated));
		}
	}
}

const builtGC = buildBatch(gc);
const builtLLVM = buildBatch(llvm);
assert.deepEqual(builtGC, builtLLVM);
for (const api of [gc, llvm]) {
	assert.equal(call(api, "wire_bytes_batch_id", builtGC), 77n);
	assert.equal(call(api, "wire_bytes_sample_count", builtGC), 6n);
	assert.equal(call(api, "wire_bytes_event_count", builtGC), 1n);
	assert.deepEqual(
		[0, 1, 2, 3, 4, 5].map((index) => callIndex(api, "wire_bytes_sample_kind", builtGC, BigInt(index))),
		[0, 0, 2, 1, 3, 5],
	);
	assert.equal(callIndex(api, "wire_bytes_sample_counter", builtGC, 0n), 9007199254740993n);
	assert.equal(callIndex(api, "wire_bytes_sample_counter", builtGC, 1n), 9007199254740994n);
	assert.equal(callIndex(api, "wire_bytes_sample_gauge", builtGC, 2n), -17n);
	assert.equal(callIndex(api, "wire_bytes_sample_float_bits", builtGC, 3n), 0x3ff0000000000000n);
	assert.equal(callIndex(api, "wire_bytes_sample_float_bits", builtGC, 4n), 0x3fe0000000000000n);
	assert.equal(callIndex(api, "wire_bytes_sample_timestamp", builtGC, 5n), 105n);
	assert.equal(callIndex(api, "wire_bytes_event_seq", builtGC, 0n), 42n);
	assert.equal(callIndex(api, "wire_bytes_event_timestamp", builtGC, 0n), 106n);
}

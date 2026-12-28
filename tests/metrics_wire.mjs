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

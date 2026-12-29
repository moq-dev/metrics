import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

/** A cursor over a script's bytes, which gives zeros past the end like its Rust twin. */
export class Script {
	constructor(bytes) {
		this.bytes = bytes;
		this.at = 0;
	}
	get done() {
		return this.at >= this.bytes.length;
	}
	byte() {
		return this.bytes[this.at++] ?? 0;
	}
	/** Eight bytes as a float, lowest byte first. */
	float() {
		const view = new DataView(new ArrayBuffer(8));
		for (let at = 0; at < 8; at++) view.setUint8(at, this.byte());
		return view.getFloat64(0, true);
	}
}

/** The bits of a float, in which a zero has its sign. */
export function bits(value) {
	const view = new DataView(new ArrayBuffer(8));
	view.setFloat64(0, value);
	return view.getBigUint64(0);
}

export const hex = (bytes) => Buffer.from(bytes).toString("hex");

/** Asks wasm32 all that `Parity` of `fuzz.rs` recorded for this crate, and compares the answers with those of Rust. */
export function replay(api, crate, questions) {
	const data = readFileSync(new URL(`../../.tmp/crates/${crate}/parity.bin`, import.meta.url));
	let at = 0;
	const next = () => {
		const start = at + 4;
		at = start + data.readUInt32LE(at);
		assert.ok(at <= data.length, "the corpus is cut off");
		return data.subarray(start, at);
	};
	const seen = new Set();
	while (at < data.length) {
		const [name, input, expected] = [next().toString(), new Uint8Array(next()), next().toString()];
		assert.ok(name in questions, `nothing answers ${name}`);
		const answer = api.arena(() => questions[name](input));
		if (answer !== expected) assert.fail(`${crate} ${name} on ${hex(input)}:\nwasm32: ${answer}\nRust:   ${expected}`);
		seen.add(name);
	}
	assert.deepEqual([...seen].sort(), Object.keys(questions).sort(), "a question was never asked");
}

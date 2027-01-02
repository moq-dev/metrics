import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

export const fixture = (name) => Buffer.from(readFileSync(new URL(`../fixtures/zstd/${name}.hex`, import.meta.url), "utf8").trim(), "hex");

// RFC 8878, one raw final block in a frame without a content size.
export function rawFrame(bytes) {
	assert.ok(bytes.length <= 128 * 1024);
	const header = Buffer.from([0x28, 0xb5, 0x2f, 0xfd, 0, 56, 0, 0, 0]);
	header.writeUIntLE(bytes.length * 8 + 1, 6, 3);
	return Buffer.concat([header, bytes]);
}

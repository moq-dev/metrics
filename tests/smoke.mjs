import assert from "node:assert/strict";
import { load } from "../.tmp/crates/metrics_smoke/wasm32/index.mjs";

const api = await load();
api.arena(() => {
	const { metrics_smoke } = api;
	for (let value = 0; value <= 255; value++) {
		assert.equal(metrics_smoke.increment(value), value + 1);
	}
});

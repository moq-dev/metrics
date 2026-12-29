import assert from "node:assert/strict";
import { load as loadGC } from "../.tmp/crates/metrics_smoke/js/index.mjs";
import { load as loadLLVM } from "../.tmp/crates/metrics_smoke/wasm32/index.mjs";

for (const load of [loadGC, loadLLVM]) {
	const { metrics_smoke } = await load();
	for (let value = 0; value <= 255; value++) {
		assert.equal(metrics_smoke.increment(value), value + 1);
	}
}

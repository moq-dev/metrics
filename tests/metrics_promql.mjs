// Checks that the answers in metrics_promql.yml are Prometheus's. metrics_promql.rs holds this crate to the same file.
// The crate has no wasm32 build to test, since browsers lack its correctly rounded math.
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

execFileSync("promtool", ["test", "rules", fileURLToPath(new URL("./metrics_promql.yml", import.meta.url))], { stdio: "inherit" });

import { execFileSync } from "node:child_process";
import { globSync, readFileSync } from "node:fs";

function toml(path) {
	return JSON.parse(execFileSync("taplo", ["get", "-f", path, "-o", "json"]));
}

// Each gate task must track every crate that contributes to its MIR.
function closure(crate) {
	const crates = new Set([crate]);
	for (const name of crates) {
		for (const dep of toml(`rattle/${name}/snek.toml`).deps ?? []) crates.add(dep);
	}
	return crates;
}

const { tests } = toml("quest.toml");
for (const path of globSync("rattle/*/snek.toml")) {
	const name = path.split("/")[1];
	const key = `test-${name.replace(/^metrics_/, "")}`;
	const task = tests[key];
	if (task?.tier !== "gate" || !task.tags?.includes("crate") || !task.run.startsWith(`just test-crate ${name} `)) {
		throw new Error(`Missing gate task [tests.${key}] for ${name}`);
	}
	for (const dep of closure(name)) {
		const input = `rattle/${dep}/**`;
		if (!task.paths.includes(input)) throw new Error(`[tests.${key}] paths must include ${input}`);
	}
	// An edit to the shared harness has to run every suite that includes it.
	const suite = task.run.split(" ")[3];
	const sources = [`tests/${suite}.rs`, `tests/${suite}.mjs`];
	for (const source of sources) {
		if (!task.paths.includes(source)) throw new Error(`[tests.${key}] paths must include ${source}`);
	}
	const isShared = sources.some((source) => /["/]common\//.test(readFileSync(source, "utf8")));
	if (isShared && !task.paths.includes("tests/common/**")) {
		throw new Error(`[tests.${key}] paths must include tests/common/**`);
	}
}

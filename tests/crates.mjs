import { execFileSync } from "node:child_process";
import { globSync, mkdirSync } from "node:fs";
import { resolve } from "node:path";

function toml(path) {
	return JSON.parse(execFileSync("taplo", ["get", "-f", path, "-o", "json"]));
}

// The LLVM workspace and Quest's cache must see the same transitive inputs.
function closure(crate) {
	const crates = new Set([crate]);
	for (const name of crates) {
		for (const dep of toml(`rattle/${name}/snek.toml`).deps ?? []) crates.add(dep);
	}
	return crates;
}

const crate = process.argv[2];
if (crate) {
	// mir2llvm checks every .rt hash, including the printers bundled into snek.
	const dir = `.tmp/crates/${crate}/web/rattle`;
	mkdirSync(dir, { recursive: true });
	const sources = Array.from(closure(crate), (name) => resolve("rattle", name));
	for (const name of ["interpret", "mirtext"]) sources.push(resolve(process.env.RATTLE2, "rattle", name));
	execFileSync("ln", ["-sfn", ...sources, dir]);
} else {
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
	}
}

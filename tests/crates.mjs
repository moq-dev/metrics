// Checks repository rules that need no toolchain. `--self-test` breaks a small valid repository once per rule.
import { execFileSync } from "node:child_process";
import { globSync, readFileSync } from "node:fs";

// Crates that touch the OS declare syscalls with calls_named instead of defaulting to no_more.
const OS_FACING = [];
// Crates whose functions hold a std::sync lock, which the standard library promises nothing tighter of than allocations.
// They pass every other rule. Shrink-only as well: drop a crate once the pinned Rattle bounds its locks.
const HOLDS_LOCKS = ["metrics_store_linux"];
// Shrink-only: drop a crate in the change that makes it pass. Never add one.
const WITHOUT_NO_MORE_DEFAULT = [];
const WITH_MODULE_ALLOWANCES = [];

const INPUTS = [
	"quest.toml",
	"justfile",
	"Cargo.toml",
	"rattle/*/snek.toml",
	"rattle/*/README.md",
	"rattle/*/specs/Allows.antt",
	"rattle/*/src/{lib,main}.rt",
	"tests/*.{mjs,rs}",
];

const parsed = new Map();
function toml(text) {
	if (!parsed.has(text)) parsed.set(text, JSON.parse(execFileSync("taplo", ["get", "-o", "json"], { input: text })));
	return parsed.get(text);
}

// Returns every problem in a repository given as a map from path to text.
function problems(files, { osFacing, holdsLocks, withoutNoMoreDefault, withModuleAllowances }) {
	const found = [];
	const crates = [...files.keys()].flatMap((path) => /^rattle\/([^/]+)\/snek\.toml$/.exec(path)?.[1] ?? []);

	for (const [list, names] of Object.entries({ osFacing, holdsLocks, withoutNoMoreDefault, withModuleAllowances })) {
		for (const name of names) {
			if (!crates.includes(name)) found.push(`${name} no longer exists. Remove it from ${list} in tests/crates.mjs`);
		}
	}
	for (const name of crates) {
		found.push(...gateProblems(files, name));
		found.push(...attributeProblems(files, name, osFacing.includes(name)));
		found.push(...readmeProblems(files, name));
	}
	for (const [path, text] of files) {
		if (/^rattle\/[^/]+\/specs\/Allows\.antt$/.test(path) && /\bunrestricted\b/.test(withoutComments(text))) {
			found.push(`${path} must not use unrestricted`);
		}
	}
	for (const name of crates) {
		const path = `rattle/${name}/specs/Allows.antt`;
		const text = files.get(path);
		if (text === undefined) {
			found.push(`Missing ${path}`);
		} else if (osFacing.includes(name)) {
			if (!/\bcalls_named\b/.test(allowanceList(text) ?? "")) found.push(`${path} must declare calls_named`);
		} else {
			found.push(
				...allowanceProblems(path, text, {
					holdsLocks: holdsLocks.includes(name),
					lacksDefault: withoutNoMoreDefault.includes(name),
					hasModules: withModuleAllowances.includes(name),
				}),
			);
		}
	}
	found.push(...repositoryProblems(files));
	return found;
}

// Each gate task must track every crate that contributes to its MIR.
function closure(files, crate) {
	const crates = new Set([crate]);
	for (const name of crates) {
		for (const dep of toml(files.get(`rattle/${name}/snek.toml`) ?? "").deps ?? []) crates.add(dep);
	}
	return crates;
}

function gateProblems(files, name) {
	const key = `test-${name.replace(/^metrics_/, "").replaceAll("_", "-")}`;
	const task = toml(files.get("quest.toml")).tests[key];
	if (task?.tier !== "gate" || !task.tags?.includes("crate") || !task.run.startsWith(`just test-crate ${name} `)) {
		return [`Missing gate task [tests.${key}] for ${name}`];
	}
	const suite = task.run.split(" ")[3];
	const sources = [`tests/${suite}.rs`, `tests/${suite}.mjs`];
	const crates = [...closure(files, name)];
	const required = [...crates.map((dep) => `rattle/${dep}/snek.toml`), ...sources];
	const inputs = [...crates.map((dep) => `rattle/${dep}/**`), ...sources];
	// An edit to the shared harness has to run every suite that includes it.
	if (sources.some((source) => /["/]common\//.test(files.get(source) ?? ""))) inputs.push("tests/common/**");
	return [
		...required.filter((path) => !files.has(path)).map((path) => `Missing ${path}`),
		...inputs.filter((input) => !task.paths.includes(input)).map((input) => `[tests.${key}] paths must include ${input}`),
	];
}

function attributeProblems(files, name, isOsFacing) {
	const roots = ["lib", "main"].map((root) => `rattle/${name}/src/${root}.rt`);
	// An OS-facing crate may be only a library or only a binary.
	const required = isOsFacing && roots.some((path) => files.has(path)) ? roots.filter((path) => files.has(path)) : roots;
	const attributes = isOsFacing ? ["never_panics"] : ["never_panics", "total"];
	return required.flatMap((path) => {
		if (!files.has(path)) return [`Missing ${path}`];
		const lines = files.get(path).split("\n").map((line) => line.replace(/\/\/.*/, "").trim());
		return attributes.filter((name) => !lines.includes(`#![${name}]`)).map((name) => `${path} must declare #![${name}]`);
	});
}

function readmeProblems(files, name) {
	const path = `rattle/${name}/README.md`;
	const block = /<!-- proven -->([\s\S]*?)<!-- \/proven -->/.exec(files.get(path) ?? "")?.[1] ?? "";
	// A header alone documents nothing, so look for a row below the delimiter.
	if (/^\|[ :|-]*-[ :|-]*\|[ \t]*\n\|.*\w/m.test(block)) return [];
	return [`${path} must have a <!-- proven --> table with at least one row`];
}

function withoutComments(text) {
	return text.replace(/--.*/g, "");
}

function allowanceList(text) {
	return /^allowances\s*=\s*\[([\s\S]*)\]\s*$/m.exec(withoutComments(text))?.[1];
}

function allowanceProblems(path, text, { holdsLocks, lacksDefault, hasModules }) {
	const list = allowanceList(text);
	// Reject anything unexpected, so no other spelling can slip past the checks below.
	const entry = holdsLocks
		? /\(\s*"([^"]*)"\s*,\s*(no_more|fallible_allocations|allocations)\s*\)/g
		: /\(\s*"([^"]*)"\s*,\s*(no_more|fallible_allocations)\s*\)/g;
	if (list === undefined || !/^(\s*E\s*(,|$))*\s*$/.test(list.replace(entry, "E"))) {
		return [`${path} must list only ("name", no_more) and ("name", fallible_allocations)`];
	}
	const entries = [...list.matchAll(entry)].map(([, prefix, allowance]) => ({ prefix, allowance }));
	if (holdsLocks && !entries.some(({ allowance }) => allowance === "allocations")) {
		return [`${path} needs no allocations. Remove its crate from holdsLocks in tests/crates.mjs`];
	}
	const defaults = entries.filter(({ prefix }) => prefix === "").map(({ allowance }) => allowance);
	const isClosed = defaults.length === 1 && defaults[0] === "no_more";
	if (lacksDefault) {
		return isClosed ? [`${path} is fail-closed. Remove its crate from withoutNoMoreDefault in tests/crates.mjs`] : [];
	}
	const found = isClosed ? [] : [`${path} must have ("", no_more) as its only default`];
	const modules = entries
		.filter(({ prefix, allowance }) => prefix !== "" && allowance !== "no_more" && !/::./.test(prefix))
		.map(({ prefix }) => prefix);
	if (hasModules && modules.length === 0) {
		found.push(`${path} names every function. Remove its crate from withModuleAllowances in tests/crates.mjs`);
	} else if (!hasModules) {
		found.push(...modules.map((prefix) => `${path} must name functions, not all of "${prefix}", as able to allocate`));
	}
	return found;
}

function repositoryProblems(files) {
	const found = [];
	if (files.has("Cargo.toml")) found.push("Remove the root Cargo.toml. Rust is generated from rattle/");
	// A shebang runs, so it is not a comment.
	const recipes = (files.get("justfile") ?? "").replace(/^\s*#(?!!).*/gm, "");
	for (const [, name] of recipes.matchAll(/^@?(test-[\w-]+)(?!\s*:=)(?=[\s:])/gm)) {
		if (name !== "test-crate") found.push(`Remove the justfile recipe ${name}. Use just test-crate`);
	}
	if (/\bnix\s+(-.*\s)?build\b|\bnixpkgs#/.test(recipes)) {
		found.push("justfile must not run nix build or nixpkgs#. Pin the tool in flake.nix");
	}
	return found;
}

function selfTest() {
	const lists = { osFacing: ["metrics_os"], holdsLocks: ["metrics_locks"], withoutNoMoreDefault: ["metrics_open"], withModuleAllowances: ["metrics_mods"] };
	const allows = (entries) => `mod Allows where\nallowances = [\n${entries}\n]\n`;
	const allowances = {
		metrics_pure: allows('  ("", no_more), -- unrestricted\n  ("a::f", fallible_allocations),\n  ("b", no_more),'),
		metrics_open: 'allowances = [("", fallible_allocations)]\n',
		metrics_mods: allows('("", no_more),\n("a", fallible_allocations)'),
		metrics_locks: allows('("", no_more),\n("a::f", allocations)'),
		metrics_os: allows('("", calls_named ["read"])'),
	};
	const valid = new Map([["justfile", "# nix build nixpkgs#x\ntest:\n    just test-crate a a\n\ntest-crate crate:\n    nix develop --command just build\n"]]);
	let tasks = "";
	for (const [name, text] of Object.entries(allowances)) {
		const short = name.replace("metrics_", "");
		valid.set(`rattle/${name}/snek.toml`, name === "metrics_pure" ? 'deps = ["metrics_open"]\n' : "");
		valid.set(`rattle/${name}/specs/Allows.antt`, text);
		valid.set(`rattle/${name}/README.md`, "<!-- proven -->\n| Claim | Evidence |\n| --- | --- |\n| Ends | MIR |\n<!-- /proven -->\n");
		for (const root of ["lib", "main"]) valid.set(`rattle/${name}/src/${root}.rt`, "#![never_panics]\n#![total]\n");
		valid.set(`tests/${short}.rs`, 'include!("common/mod.rs");\n');
		valid.set(`tests/${short}.mjs`, "");
		const paths = [`rattle/${name}/**`, "rattle/metrics_open/**", `tests/${short}.rs`, `tests/${short}.mjs`, "tests/common/**"];
		tasks += `[tests.test-${short}]\ntier = "gate"\ntags = ["crate"]\nrun = "just test-crate ${name} ${short} "\npaths = ${JSON.stringify(paths)}\n`;
	}
	valid.set("quest.toml", tasks);
	valid.set("rattle/metrics_os/src/lib.rt", "#![never_panics]\n");
	valid.delete("rattle/metrics_os/src/main.rt");

	const pure = "rattle/metrics_pure";
	const edit = (path, from, to) => (files) => {
		if (!files.get(path).includes(from)) throw new Error(`Self-test fixture ${path} lacks ${from}`);
		files.set(path, files.get(path).replace(from, to));
	};
	const append = (path, text) => (files) => files.set(path, (files.get(path) ?? "") + text);
	const remove = (path) => (files) => files.delete(path);
	const cases = [
		[edit("quest.toml", "[tests.test-pure]", "[tests.other]"), "Missing gate task [tests.test-pure]"],
		[edit("quest.toml", '"rattle/metrics_pure/**",', ""), "paths must include rattle/metrics_pure/**"],
		[edit("quest.toml", '"rattle/metrics_open/**",', ""), "[tests.test-pure] paths must include rattle/metrics_open/**"],
		[edit("quest.toml", '"tests/pure.rs",', ""), "paths must include tests/pure.rs"],
		[edit("quest.toml", '"tests/pure.mjs",', ""), "paths must include tests/pure.mjs"],
		[edit("quest.toml", ',"tests/common/**"', ""), "paths must include tests/common/**"],
		[remove("tests/pure.mjs"), "Missing tests/pure.mjs"],
		[
			edit(`${pure}/snek.toml`, "metrics_open", "metrics_gone"),
			"Missing rattle/metrics_gone/snek.toml",
			"paths must include rattle/metrics_gone/**",
		],
		[append(`${pure}/specs/Allows.antt`, "alias = unrestricted\n"), "must not use unrestricted"],
		[edit("rattle/metrics_os/specs/Allows.antt", "]\n", ', ("b", unrestricted)]\n'), "must not use unrestricted"],
		[edit("rattle/metrics_open/specs/Allows.antt", "allowances", "from M use unrestricted\nallowances"), "must not use unrestricted"],
		[edit("rattle/metrics_os/specs/Allows.antt", 'calls_named ["read"]', "no_more"), "must declare calls_named"],
		[remove(`${pure}/specs/Allows.antt`), "Missing rattle/metrics_pure/specs/Allows.antt"],
		[edit(`${pure}/specs/Allows.antt`, '("", no_more)', '("", fallible_allocations)'), 'must have ("", no_more)'],
		[edit(`${pure}/specs/Allows.antt`, '("", no_more)', '-- ("", no_more)'), 'must have ("", no_more)'],
		[edit("rattle/metrics_mods/specs/Allows.antt", '("a"', '(""'), 'must have ("", no_more)', "names every function"],
		[edit(`${pure}/specs/Allows.antt`, '("b", no_more)', '("b", may_allocate)'), "must list only"],
		[edit(`${pure}/specs/Allows.antt`, '("b", no_more)', '{- ("b", no_more) -}'), "must list only"],
		[edit(`${pure}/specs/Allows.antt`, '"a::f", fallible_allocations', '"a::f", allocations'), "must list only"],
		[edit("rattle/metrics_locks/specs/Allows.antt", '("", no_more)', '("", allocations)'), 'must have ("", no_more)'],
		[edit("rattle/metrics_locks/specs/Allows.antt", '"a::f"', '"a"'), 'not all of "a"'],
		[edit("rattle/metrics_locks/specs/Allows.antt", '("a::f", allocations)', '("a::f", no_more)'), "from holdsLocks"],
		[edit("rattle/metrics_locks/src/lib.rt", "#![total]", ""), "lib.rt must declare #![total]"],
		[edit("rattle/metrics_open/specs/Allows.antt", "fallible_allocations", "no_more"), "from withoutNoMoreDefault"],
		[edit(`${pure}/specs/Allows.antt`, '"a::f"', '"a"'), 'not all of "a"'],
		[edit(`${pure}/specs/Allows.antt`, '"a::f"', '"a::"'), 'not all of "a::"'],
		[edit("rattle/metrics_mods/specs/Allows.antt", '"a"', '"a::f"'), "from withModuleAllowances"],
		[edit(`${pure}/src/lib.rt`, "#![never_panics]", ""), "lib.rt must declare #![never_panics]"],
		[edit(`${pure}/src/lib.rt`, "#![total]", "// #![total]"), "lib.rt must declare #![total]"],
		[edit(`${pure}/src/main.rt`, "#![never_panics]", ""), "main.rt must declare #![never_panics]"],
		[edit(`${pure}/src/main.rt`, "#![total]", ""), "main.rt must declare #![total]"],
		[remove(`${pure}/src/main.rt`), "Missing rattle/metrics_pure/src/main.rt"],
		[edit("rattle/metrics_os/src/lib.rt", "#![never_panics]", ""), "must declare #![never_panics]"],
		[remove("rattle/metrics_os/src/lib.rt"), "Missing rattle/metrics_os/src/lib.rt", "Missing rattle/metrics_os/src/main.rt"],
		[remove(`${pure}/README.md`), "must have a <!-- proven --> table"],
		[edit(`${pure}/README.md`, "<!-- /proven -->", ""), "must have a <!-- proven --> table"],
		[edit(`${pure}/README.md`, "| Ends | MIR |\n", ""), "must have a <!-- proven --> table"],
		[append("Cargo.toml", ""), "Remove the root Cargo.toml"],
		[append("justfile", "test-pure:\n    true\n"), "Remove the justfile recipe test-pure"],
		[append("justfile", '@test-pure mode="a":\n    true\n'), "Remove the justfile recipe test-pure"],
		[append("justfile", "tool:\n    nix build .#tool\n"), "must not run nix build"],
		[append("justfile", "tool:\n    nix --option a 'b c' build github:a/b\n"), "must not run nix build"],
		[append("justfile", "tool:\n    nix run nixpkgs#tool\n"), "must not run nix build"],
		[append("justfile", "tool:\n    #!/usr/bin/env -S nix shell nixpkgs#tool\n"), "must not run nix build"],
		...Object.entries(lists).map(([list]) => [
			(_, lists) => lists[list].push("metrics_gone"),
			`metrics_gone no longer exists. Remove it from ${list}`,
		]),
	];

	const unexpected = problems(valid, lists);
	if (unexpected.length) throw new Error(`Self-test: the valid repository failed:\n${unexpected.join("\n")}`);
	for (const [breakIt, ...expected] of cases) {
		const files = new Map(valid);
		const changed = structuredClone(lists);
		breakIt(files, changed);
		const found = problems(files, changed);
		if (found.length !== expected.length || !expected.every((text) => found.some((problem) => problem.includes(text)))) {
			throw new Error(`Self-test: expected ${JSON.stringify(expected)}, found ${JSON.stringify(found)}`);
		}
	}
	console.log(`${cases.length} broken repositories rejected`);
}

if (process.argv[2] === "--self-test") {
	selfTest();
} else {
	const files = new Map(globSync(INPUTS).map((path) => [path, readFileSync(path, "utf8")]));
	const found = problems(files, {
		osFacing: OS_FACING,
		holdsLocks: HOLDS_LOCKS,
		withoutNoMoreDefault: WITHOUT_NO_MORE_DEFAULT,
		withModuleAllowances: WITH_MODULE_ALLOWANCES,
	});
	if (found.length) {
		console.error(found.join("\n"));
		process.exit(1);
	}
}

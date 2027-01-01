// Checks repository rules that need no toolchain. `--self-test` breaks a small valid repository once per rule.
import { execFileSync } from "node:child_process";
import { existsSync, globSync, readFileSync, statSync } from "node:fs";
import path from "node:path";

// Crates that touch the OS declare syscalls with calls_named instead of defaulting to no_more.
const OS_FACING = ["metrics_server"];
// Crates whose functions hold a std::sync lock, which the standard library promises nothing tighter of than allocations.
// They pass every other rule. Shrink-only as well: drop a crate once the pinned Rattle bounds its locks.
const HOLDS_LOCKS = ["metrics_store_linux"];
// Crates audited to hold unavoidable OS, crypto, compression, or network FFI seams (`ffi/` or `native_ffi/`).
// Remove a crate once Rattle's stdlib absorbs its seam.
const WITH_NATIVE_FFI = ["metrics_block", "metrics_server", "metrics_store"];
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
	"rattle/*/mir/cases.txt",
	"rattle/*/src/*.rt",
	"rattle/*/ffi/**",
	"rattle/*/native_ffi/**",
	"tests/*.{mjs,rs}",
];

const parsed = new Map();
function toml(text) {
	if (!parsed.has(text)) parsed.set(text, JSON.parse(execFileSync("taplo", ["get", "-o", "json"], { input: text })));
	return parsed.get(text);
}

// Returns every problem in a repository given as a map from path to text.
function problems(
	files,
	{ osFacing, holdsLocks, withNativeFfi, withoutNoMoreDefault, withModuleAllowances },
	exists = (target) => files.has(target) || [...files.keys()].some((key) => key.startsWith(`${target}/`)),
) {
	const found = [];
	const crates = [...files.keys()].flatMap((p) => /^rattle\/([^/]+)\/snek\.toml$/.exec(p)?.[1] ?? []);

	for (const [list, names] of Object.entries({ osFacing, holdsLocks, withNativeFfi, withoutNoMoreDefault, withModuleAllowances })) {
		for (const name of names) {
			if (!crates.includes(name)) found.push(`${name} no longer exists. Remove it from ${list} in tests/crates.mjs`);
		}
	}
	for (const name of crates) {
		const isOsFacing = osFacing.includes(name);
		found.push(...gateProblems(files, name));
		found.push(...attributeProblems(files, name, isOsFacing));
		found.push(...readmeProblems(files, name, exists));
		found.push(...casesProblems(files, name));
		found.push(...sourceProblems(files, name, isOsFacing));
	}
	found.push(...ffiProblems(files, crates, withNativeFfi));
	for (const [p, text] of files) {
		if (/^rattle\/[^/]+\/specs\/Allows\.antt$/.test(p) && /\bunrestricted\b/.test(withoutComments(text))) {
			found.push(`${p} must not use unrestricted`);
		}
	}
	for (const name of crates) {
		const p = `rattle/${name}/specs/Allows.antt`;
		const text = files.get(p);
		if (text === undefined) {
			found.push(`Missing ${p}`);
		} else if (osFacing.includes(name)) {
			found.push(...osProblems(files, name, p, allowanceList(text) ?? ""));
		} else {
			found.push(
				...allowanceProblems(p, text, {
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
		...required.filter((p) => !files.has(p)).map((p) => `Missing ${p}`),
		...inputs.filter((input) => !task.paths.includes(input)).map((input) => `[tests.${key}] paths must include ${input}`),
	];
}

function attributeProblems(files, name, isOsFacing) {
	const roots = ["lib", "main"].map((root) => `rattle/${name}/src/${root}.rt`);
	// An OS-facing crate may be only a library or only a binary.
	const required = isOsFacing && roots.some((p) => files.has(p)) ? roots.filter((p) => files.has(p)) : roots;
	const attributes = isOsFacing ? ["never_panics"] : ["never_panics", "total"];
	return required.flatMap((p) => {
		if (!files.has(p)) return [`Missing ${p}`];
		const lines = files.get(p).split("\n").map((line) => line.replace(/\/\/.*/, "").trim());
		return attributes.filter((attr) => !lines.includes(`#![${attr}]`)).map((attr) => `${p} must declare #![${attr}]`);
	});
}

function readmeProblems(files, name, exists) {
	const p = `rattle/${name}/README.md`;
	const block = /<!-- proven -->([\s\S]*?)<!-- \/proven -->/.exec(files.get(p) ?? "")?.[1] ?? "";
	// A header alone documents nothing, so look for a row below the delimiter.
	if (!/^\|[ :|-]*-[ :|-]*\|[ \t]*\n\|.*\w/m.test(block)) {
		return [`${p} must have a <!-- proven --> table with at least one row`];
	}
	const found = [];
	for (const [, rawTarget] of block.matchAll(/\[[^\]]*\]\(([^)]+)\)/g)) {
		if (/^(?:https?:|mailto:|#)/.test(rawTarget)) continue;
		const rel = rawTarget.split("#")[0];
		if (!rel) continue;
		const resolved = path.posix.normalize(`rattle/${name}/${rel}`);
		if (!exists(resolved)) found.push(`${p} <!-- proven --> links missing path "${rawTarget}"`);
	}
	return found;
}

function casesProblems(files, name) {
	const p = `rattle/${name}/mir/cases.txt`;
	const text = files.get(p);
	if (text === undefined) return [];
	const hasMiri = new Map();
	for (const raw of text.split("\n")) {
		const parts = raw.trim().split(/\s+/).filter(Boolean);
		if (parts.length === 0) continue;
		const fn = parts[0];
		if (!hasMiri.has(fn)) hasMiri.set(fn, false);
		if (parts.at(-1) === "miri") hasMiri.set(fn, true);
	}
	return [...hasMiri.entries()]
		.filter(([, ok]) => !ok)
		.map(([fn]) => `${p}: function "${fn}" needs one line ending with " miri"`);
}

function stripRtNoise(text) {
	return text.replace(/\/\*[\s\S]*?\*\/|\/\/.*|b?'(?:\\.|[^'\\])'|b?"(?:\\.|[^"\\])*"/g, (match) =>
		match.endsWith('"') ? '""' : match.endsWith("'") ? "''" : " ",
	);
}

const BTREE_SAFE_METHODS = new Set(["new", "get", "get_mut", "contains", "contains_key", "try_put", "len", "is_empty"]);

function sourceProblems(files, name, isOsFacing) {
	const found = [];
	const prefix = `rattle/${name}/src/`;
	for (const [p, raw] of files) {
		if (!p.startsWith(prefix) || !p.endsWith(".rt")) continue;
		const code = stripRtNoise(raw);
		const file = p.slice(prefix.length);
		if (name !== "metrics_core" && file !== "cases.rt" && /\b(?:DefaultHasher|SipHasher)\b/.test(code)) {
			found.push(`${p} must use metrics_core::SeededState instead of std::hash::DefaultHasher/SipHasher`);
		}
		if (!isOsFacing && /\bBTree(?:Map|Set)\b/.test(code)) {
			let btreeErr = null;
			for (const [, method] of code.matchAll(/\bBTree(?:Map|Set)\s*::\s*(\w+)\s*(?:::<[^>]*>)?\s*\(/g)) {
				if (!BTREE_SAFE_METHODS.has(method)) {
					btreeErr = `${p} uses BTreeMap/BTreeSet::${method}, which is not OOM-safe in pinned Rattle (kixel-ai/rattle#109, #142)`;
					break;
				}
			}
			if (btreeErr) {
				found.push(btreeErr);
				continue;
			}
			const fields = new Set();
			for (const [block] of code.matchAll(/\bstruct\b[^{;]*\{[^}]*\}/g)) {
				for (const [, id] of block.matchAll(/\b(\w+)\s*:\s*(?:std::collections::)?BTree(?:Map|Set)\b/g)) fields.add(id);
			}
			const locals = new Set();
			for (const [sig] of code.matchAll(/\bfn\b[^{;]*\([^)]*\)/g)) {
				for (const [, id] of sig.matchAll(/\b(\w+)\s*:\s*(?:&(?:'\w+\s+)?(?:mut\s+)?)?(?:std::collections::)?BTree(?:Map|Set)\b/g)) {
					locals.add(id);
				}
			}
			for (const [, id] of code.matchAll(/\blet\s+(?:mut\s+)?(\w+)\s*(?::[^=;]+)?=\s*(?:std::collections::)?BTree(?:Map|Set)::/g)) {
				locals.add(id);
			}
			const targets = [
				...[...fields].map((id) => ({ id, ref: `\\.\\s*${id}` })),
				...[...locals].map((id) => ({ id, ref: `\\b${id}` })),
			];
			for (const { id, ref } of targets) {
				const forLoop = new RegExp(`\\bfor\\b[^{;]*\\bin\\s+(?:&(?:mut\\s+)?)?(?:[\\w.]+)?${ref}\\b`);
				if (forLoop.test(code)) {
					btreeErr = `${p} iterates over BTreeMap/BTreeSet "${id}", which is not OOM-safe in pinned Rattle (kixel-ai/rattle#109, #142)`;
					break;
				}
				const methodCall = new RegExp(`${ref}\\s*\\.\\s*(\\w+)\\s*(?:::<[^>]*>)?\\s*\\(`, "g");
				for (const [, method] of code.matchAll(methodCall)) {
					if (!BTREE_SAFE_METHODS.has(method)) {
						btreeErr = `${p} calls "${id}.${method}", which is not OOM-safe on BTreeMap/BTreeSet in pinned Rattle (kixel-ai/rattle#109, #142)`;
						break;
					}
				}
				if (btreeErr) break;
			}
			if (btreeErr) found.push(btreeErr);
		}
	}
	return found;
}

function ffiProblems(files, crates, withNativeFfi) {
	const found = [];
	const actual = new Set();
	for (const p of files.keys()) {
		const m = /^rattle\/([^/]+)\/(?:ffi|native_ffi)\//.exec(p);
		if (m && crates.includes(m[1])) actual.add(m[1]);
	}
	for (const name of actual) {
		if (!withNativeFfi.includes(name)) {
			found.push(`${name} has ffi/native_ffi files. Keep core logic in Rattle or add ${name} to WITH_NATIVE_FFI in tests/crates.mjs`);
		}
	}
	for (const name of withNativeFfi) {
		if (crates.includes(name) && !actual.has(name)) {
			found.push(`${name} has no ffi/native_ffi files. Remove it from withNativeFfi in tests/crates.mjs`);
		}
	}
	return found;
}

function withoutComments(text) {
	return text.replace(/--.*/g, "");
}

function allowanceList(text) {
	return /^allowances\s*=\s*\[([\s\S]*)\]\s*$/m.exec(withoutComments(text))?.[1];
}

// A binary can have no default, as no list allows the start of a thread. So each module but the roots needs its own.
function osProblems(files, name, p, list) {
	const found = /\bcalls_named\b/.test(list) ? [] : [`${p} must declare calls_named`];
	const named = new Set([...list.matchAll(/\(\s*"([^"]*)"\s*,/g)].map(([, prefix]) => prefix));
	for (const source of files.keys()) {
		const module = new RegExp(`^rattle/${name}/src/([^/]+)\\.rt$`).exec(source)?.[1];
		if (!module || module === "lib" || module === "main" || named.has("") || named.has(module)) continue;
		found.push(`${p} must limit all of "${module}"`);
	}
	return found;
}

function allowanceProblems(p, text, { holdsLocks, lacksDefault, hasModules }) {
	const list = allowanceList(text);
	// Reject anything unexpected, so no other spelling can slip past the checks below.
	const entry = holdsLocks
		? /\(\s*"([^"]*)"\s*,\s*(no_more|fallible_allocations|allocations)\s*\)/g
		: /\(\s*"([^"]*)"\s*,\s*(no_more|fallible_allocations)\s*\)/g;
	if (list === undefined || !/^(\s*E\s*(,|$))*\s*$/.test(list.replace(entry, "E"))) {
		return [`${p} must list only ("name", no_more) and ("name", fallible_allocations)`];
	}
	const entries = [...list.matchAll(entry)].map(([, prefix, allowance]) => ({ prefix, allowance }));
	if (holdsLocks && !entries.some(({ allowance }) => allowance === "allocations")) {
		return [`${p} needs no allocations. Remove its crate from holdsLocks in tests/crates.mjs`];
	}
	const defaults = entries.filter(({ prefix }) => prefix === "").map(({ allowance }) => allowance);
	const isClosed = defaults.length === 1 && defaults[0] === "no_more";
	if (lacksDefault) {
		return isClosed ? [`${p} is fail-closed. Remove its crate from withoutNoMoreDefault in tests/crates.mjs`] : [];
	}
	const found = isClosed ? [] : [`${p} must have ("", no_more) as its only default`];
	const modules = entries
		.filter(({ prefix, allowance }) => prefix !== "" && allowance !== "no_more" && !/::./.test(prefix))
		.map(({ prefix }) => prefix);
	if (hasModules && modules.length === 0) {
		found.push(`${p} names every function. Remove its crate from withModuleAllowances in tests/crates.mjs`);
	} else if (!hasModules) {
		found.push(...modules.map((prefix) => `${p} must name functions, not all of "${prefix}", as able to allocate`));
	}
	return found;
}

function repositoryProblems(files) {
	const found = [];
	// The snek pin selects the MIR format and both code generators.
	for (const [key, task] of Object.entries(toml(files.get("quest.toml")).tests)) {
		if (key !== "prove" && key !== "published" && !key.startsWith("test-")) continue;
		if (!task.paths?.includes("flake.lock")) found.push(`[tests.${key}] paths must include flake.lock`);
	}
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
	const lists = {
		osFacing: ["metrics_os"],
		holdsLocks: ["metrics_locks"],
		withNativeFfi: ["metrics_pure"],
		withoutNoMoreDefault: ["metrics_open"],
		withModuleAllowances: ["metrics_mods"],
	};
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
		valid.set(
			`rattle/${name}/README.md`,
			"<!-- proven -->\n| Claim | Evidence |\n| --- | --- |\n| Ends | [Allows](specs/Allows.antt) in [src](src) |\n<!-- /proven -->\n",
		);
		for (const root of ["lib", "main"]) valid.set(`rattle/${name}/src/${root}.rt`, "#![never_panics]\n#![total]\n");
		valid.set(`tests/${short}.rs`, 'include!("common/mod.rs");\n');
		valid.set(`tests/${short}.mjs`, "");
		const paths = ["flake.lock", `rattle/${name}/**`, "rattle/metrics_open/**", `tests/${short}.rs`, `tests/${short}.mjs`, "tests/common/**"];
		tasks += `[tests.test-${short}]\ntier = "gate"\ntags = ["crate"]\nrun = "just test-crate ${name} ${short} "\npaths = ${JSON.stringify(paths)}\n`;
	}
	valid.set("quest.toml", tasks);
	valid.set("rattle/metrics_pure/ffi/zstd.rs", "");
	valid.set("rattle/metrics_pure/mir/cases.txt", "golden 00 1 miri\ngolden 01 2\n");
	valid.set(
		"rattle/metrics_pure/src/table.rt",
		"struct T { map: BTreeMap<u64, usize>, items: Vec<u64> }\nfn f(t: &T, map: &[u64]) { let _ = t.items.iter(); for _ in map {} }\n",
	);
	valid.set("rattle/metrics_pure/src/cases.rt", "use std::hash::DefaultHasher;\n");
	valid.set("rattle/metrics_os/src/lib.rt", "#![never_panics]\n");
	valid.delete("rattle/metrics_os/src/main.rt");

	const pure = "rattle/metrics_pure";
	const edit = (p, from, to) => (files) => {
		if (!files.get(p).includes(from)) throw new Error(`Self-test fixture ${p} lacks ${from}`);
		files.set(p, files.get(p).replace(from, to));
	};
	const append = (p, text) => (files) => files.set(p, (files.get(p) ?? "") + text);
	const remove = (p) => (files) => files.delete(p);
	const cases = [
		[edit("quest.toml", "[tests.test-pure]", "[tests.other]"), "Missing gate task [tests.test-pure]"],
		[edit("quest.toml", '"flake.lock",', ""), "[tests.test-pure] paths must include flake.lock"],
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
		[
			(files) => {
				edit("rattle/metrics_os/specs/Allows.antt", '""', '"a"')(files);
				for (const module of ["a", "b"]) files.set(`rattle/metrics_os/src/${module}.rt`, "");
			},
			'must limit all of "b"',
		],
		[remove(`${pure}/specs/Allows.antt`), "Missing rattle/metrics_pure/specs/Allows.antt", 'links missing path "specs/Allows.antt"'],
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
		[remove("rattle/metrics_os/src/lib.rt"), "Missing rattle/metrics_os/src/lib.rt", "Missing rattle/metrics_os/src/main.rt", 'links missing path "src"'],
		[remove(`${pure}/README.md`), "must have a <!-- proven --> table"],
		[edit(`${pure}/README.md`, "<!-- /proven -->", ""), "must have a <!-- proven --> table"],
		[edit(`${pure}/README.md`, "| Ends | [Allows](specs/Allows.antt) in [src](src) |\n", ""), "must have a <!-- proven --> table"],
		[edit(`${pure}/README.md`, "specs/Allows.antt", "specs/Missing.antt"), 'links missing path "specs/Missing.antt"'],
		[edit(`${pure}/mir/cases.txt`, " miri", ""), 'function "golden" needs one line ending with " miri"'],
		[append(`${pure}/src/lib.rt`, "use std::hash::DefaultHasher;\n"), "must use metrics_core::SeededState"],
		[append(`${pure}/src/lib.rt`, 'const Q: u8 = b\'"\';\nuse std::hash::DefaultHasher;\nconst S: &str = "http://x";\n'), "must use metrics_core::SeededState"],
		[append(`${pure}/src/table.rt`, "fn g(t: &mut T) { t.map.remove(&1); }\n"), 'calls "map.remove"'],
		[append(`${pure}/src/table.rt`, "fn g(t: &T) { let _ = t.map\n    .keys(); }\n"), 'calls "map.keys"'],
		[append(`${pure}/src/table.rt`, "fn g(t: &T) { for _ in &t.map {} }\n"), 'iterates over BTreeMap/BTreeSet "map"'],
		[append(`${pure}/src/table.rt`, "fn g(m: &mut BTreeMap<u64, u64>) { m.retain(|_, _| true); }\n"), 'calls "m.retain"'],
		[append(`${pure}/src/table.rt`, "fn g(m: &mut BTreeMap<u64, u64>) { BTreeMap::iter(m); }\n"), "uses BTreeMap/BTreeSet::iter"],
		[append("rattle/metrics_open/native_ffi/disk.rs", ""), "metrics_open has ffi/native_ffi files"],
		[remove(`${pure}/ffi/zstd.rs`), "metrics_pure has no ffi/native_ffi files"],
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
	const files = new Map(
		globSync(INPUTS)
			.filter((p) => statSync(p).isFile())
			.map((p) => [p, readFileSync(p, "utf8")]),
	);
	const found = problems(
		files,
		{
			osFacing: OS_FACING,
			holdsLocks: HOLDS_LOCKS,
			withNativeFfi: WITH_NATIVE_FFI,
			withoutNoMoreDefault: WITHOUT_NO_MORE_DEFAULT,
			withModuleAllowances: WITH_MODULE_ALLOWANCES,
		},
		(target) => existsSync(target),
	);
	if (found.length) {
		console.error(found.join("\n"));
		process.exit(1);
	}
}

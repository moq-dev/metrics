// Checks repository rules that need no toolchain. `--self-test` breaks a small valid repository once per rule.
import { execFileSync } from "node:child_process";
import { existsSync, globSync, lstatSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";

// Crates that touch the OS declare syscalls with calls_named instead of defaulting to no_more. Each lists what was reviewed:
// `allocations` may abort without memory, as std::sync promises nothing tighter of its locks. `modules` have one allowance
// for all of their functions, and `roots` are functions of lib.rt and main.rt that Allows.antt doesn't limit. Shrink-only:
// drop a name in the change that makes it unneeded.
const OS_FACING = {
	metrics_server: {
		allocations: [
			"jobs::impl-Drop-for-Pool",
			"jobs::impl-Pool::completed",
			"jobs::impl-Pool::release",
			"jobs::impl-Pool::stop",
			"jobs::impl-Pool::submit",
			"store::impl-Store::health",
		],
		modules: ["compaction", "jobs", "serve", "soak", "store", "upkeep", "zstd"],
		roots: [
			"Given::impl-Drop", "Refused::impl-Drop", "impl-Drop-for-Open",
			"address", "given", "main", "open", "or_give_up", "prepare", "run", "sessions",
		],
	},
};
// Crates audited to hold unavoidable OS, crypto, compression, or network FFI seams (`ffi/` or `native_ffi/`).
// Remove a crate once Rattle's stdlib absorbs its seam.
// The number of foreign axioms may only shrink. Lower it in the change that removes one.
const WITH_NATIVE_FFI = {
	metrics_server: { directory: "native_ffi", axioms: 10 },
};

// Rattle also names specializations with an underscore, as in accept4_no_address.
const FORBIDDEN_SYSCALL = /^(?:execve|execveat|fork|vfork|clone|clone3|ptrace|mount|umount2|setuid|setgid|setresuid|setresgid|unshare|setns|chroot|pivot_root)(?:_|$)/;
// Shrink-only: drop a crate in the change that makes it pass. Never add one.
const WITHOUT_NO_MORE_DEFAULT = [];
const WITH_MODULE_ALLOWANCES = [];

// Axiom filenames come from manifests. Walk the whole tree, including hidden directories, so a new
// source can't escape the audit by living outside a known directory or behind a symlink.
function repositoryFiles() {
	const files = new Map();
	function visit(p) {
		const stat = lstatSync(p);
		if (stat.isDirectory()) {
			for (const child of readdirSync(p)) visit(path.join(p, child));
		} else if (stat.isFile()) {
			files.set(p, readFileSync(p, "utf8"));
		} else {
			throw new Error(`${p} must be a regular file or directory`);
		}
	}
	for (const p of globSync(["snek.toml", "quest.toml", "justfile", "Cargo.toml", "rattle", "tests/*.{mjs,rs}"])) visit(p);
	return files;
}

const parsed = new Map();
function toml(text) {
	if (!parsed.has(text)) parsed.set(text, JSON.parse(execFileSync("taplo", ["get", "-o", "json"], { input: text })));
	return parsed.get(text);
}

// Returns every problem in a repository given as a map from path to text.
function problems(
	files,
	{ osFacing, withNativeFfi, withoutNoMoreDefault, withModuleAllowances },
	exists = (target) => files.has(target) || [...files.keys()].some((key) => key.startsWith(`${target}/`)),
) {
	const found = [];
	const crates = [...files.keys()].flatMap((p) => /^rattle\/([^/]+)\/snek\.toml$/.exec(p)?.[1] ?? []);

	const lists = {
		osFacing: Object.keys(osFacing),
		withNativeFfi: Object.keys(withNativeFfi),
		withoutNoMoreDefault,
		withModuleAllowances,
	};
	for (const [list, names] of Object.entries(lists)) {
		for (const name of names) {
			if (!crates.includes(name)) found.push(`${name} no longer exists. Remove it from ${list} in tests/crates.mjs`);
		}
	}
	for (const name of crates) {
		const isOsFacing = Object.hasOwn(osFacing, name);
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
		} else if (Object.hasOwn(osFacing, name)) {
			found.push(...osProblems(files, name, p, text, osFacing[name]));
		} else {
			found.push(
				...allowanceProblems(p, text, {
					lacksDefault: withoutNoMoreDefault.includes(name),
					hasModules: withModuleAllowances.includes(name),
				}),
			);
		}
	}
	found.push(...repositoryProblems(files));
	return found;
}

// Each gate task must track every crate that contributes to its MIR or its test.
function closure(files, roots) {
	const crates = new Set(roots);
	for (const name of crates) {
		for (const dep of toml(files.get(`rattle/${name}/snek.toml`) ?? "").deps ?? []) crates.add(dep);
	}
	return crates;
}

// The crates that `just test-crate` links beside the one under test.
const OTHERS = /^[ \t]*(\w+|\*)\)[ \t]*others=\(([\w ]*)\)[ \t]*;;[ \t]*$/gm;

function othersOf(files, name) {
	const lines = [...(files.get("justfile") ?? "").matchAll(OTHERS)];
	return lines.filter(([, crate]) => crate === name).flatMap(([, , others]) => others.split(" ").filter(Boolean));
}

function gateProblems(files, name) {
	const key = `test-${name.replace(/^metrics_/, "").replaceAll("_", "-")}`;
	const task = toml(files.get("quest.toml")).tests[key];
	if (task?.tier !== "gate" || !task.tags?.includes("crate") || !task.run.startsWith(`just test-crate ${name} `)) {
		return [`Missing gate task [tests.${key}] for ${name}`];
	}
	const suite = task.run.split(" ")[3];
	const script = `tests/${suite}.mjs`;
	// A native-only suite has no wasm32 half, so it has a script only if the task runs one itself.
	const hasScript = !task.run.includes(" --native-only") || task.run.includes(script);
	const sources = [`tests/${suite}.rs`, ...(hasScript ? [script] : [])];
	const crates = [...closure(files, [name, ...othersOf(files, name)])];
	const external = toml(files.get("snek.toml") ?? "").external ?? {};
	const manifest = (dep) => Object.hasOwn(external, dep) ? "snek.toml" : `rattle/${dep}/snek.toml`;
	const required = [...crates.map(manifest), ...sources];
	const inputs = [...crates.map((dep) => manifest(dep).replace("/snek.toml", "/**")), ...sources];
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

// snek replays each function of `interpreted` on its lines in cases.txt, so neither may have one that the other lacks.
function casesProblems(files, name) {
	const p = `rattle/${name}/mir/cases.txt`;
	const interpreted = new Set(
		(toml(files.get(`rattle/${name}/snek.toml`)).rs?.interpreted ?? []).map((item) => item.split("::").at(-1)),
	);
	const hasMiri = new Map();
	for (const raw of (files.get(p) ?? "").split("\n")) {
		const parts = raw.trim().split(/\s+/).filter(Boolean);
		if (parts.length === 0) continue;
		const fn = parts[0];
		if (!hasMiri.has(fn)) hasMiri.set(fn, false);
		if (parts.at(-1) === "miri") hasMiri.set(fn, true);
	}
	const found = [];
	for (const [fn, ok] of hasMiri) {
		if (!ok) found.push(`${p}: function "${fn}" needs one line ending with " miri"`);
		if (!interpreted.has(fn)) found.push(`${p}: function "${fn}" isn't in interpreted of rattle/${name}/snek.toml`);
	}
	for (const fn of interpreted) {
		if (!hasMiri.has(fn)) found.push(`${p} has no line for the interpreted function "${fn}"`);
	}
	// Only these modes replay the cases, or have no wasm32 build to replay them on.
	const run = Object.values(toml(files.get("quest.toml")).tests).find((task) => task.run?.startsWith(`just test-crate ${name} `))?.run;
	if (interpreted.size > 0 && run && !/ --(?:include-tests|native-only)\b/.test(run)) {
		found.push(`The gate task of ${name} must pass --include-tests to replay its interpreted functions`);
	}
	return found;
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
		if (!p.startsWith("rattle/")) continue;
		const [, name, directory] = p.split("/");
		if (directory === "ffi" || directory === "native_ffi") actual.add(name);
		if (/\.(rs|c)$/.test(p) && (!Object.hasOwn(withNativeFfi, name) || directory !== withNativeFfi[name].directory)) {
			found.push(`${p} is outside a reviewed FFI directory`);
		}
	}
	for (const name of crates) {
		const manifest = `rattle/${name}/snek.toml`;
		const { foreign } = toml(files.get(manifest));
		const reviewed = withNativeFfi[name];
		if (foreign === undefined) {
			if (reviewed?.axioms !== undefined) found.push(`${manifest} no longer needs an axiom ceiling`);
			continue;
		}
		actual.add(name);
		// Foreign code anywhere else would escape the audit of these folders.
		for (const source of [foreign.image, ...(foreign.sources ?? [])].filter((source) => source !== undefined)) {
			if (!reviewed || path.posix.normalize(source) !== source || !source.startsWith(`rattle/${name}/${reviewed.directory}/`)) {
				found.push(`${manifest} [foreign] has ${source}, which isn't in the reviewed FFI directory of ${name}`);
			} else if (!files.has(source) && (source === foreign.image || ![...files.keys()].some((p) => p.startsWith(`${source}/`)))) {
				found.push(`${manifest} [foreign] names missing ${source}`);
			}
		}
		// Unlike image and sources, snek resolves axioms relative to the crate.
		const { axioms } = foreign;
		const file = `rattle/${name}/${axioms}`;
		if (typeof axioms !== "string" || !axioms || path.posix.normalize(file) !== file) {
			found.push(`${manifest} [foreign].axioms must name a file inside the crate`);
		} else if (!files.has(file)) {
			found.push(`${manifest} [foreign].axioms names missing ${file}`);
		} else {
			const count = files.get(file).match(/^[ \t]*axiom\b/gm)?.length ?? 0;
			const ceiling = reviewed?.axioms ?? 0;
			if (count > ceiling) found.push(`${file} exceeds the reviewed axiom ceiling of ${ceiling} (found ${count})`);
			if (count < ceiling) found.push(`${file} has ${count} axioms. Lower the ceiling of ${ceiling} in tests/crates.mjs`);
		}
	}
	for (const name of actual) {
		if (!Object.hasOwn(withNativeFfi, name)) {
			found.push(`${name} has foreign code. Keep core logic in Rattle or add ${name} to WITH_NATIVE_FFI in tests/crates.mjs`);
		}
	}
	for (const name of Object.keys(withNativeFfi)) {
		if (crates.includes(name) && !actual.has(name)) {
			found.push(`${name} has no foreign code. Remove it from withNativeFfi in tests/crates.mjs`);
		}
	}
	return found;
}

function withoutComments(text) {
	return text.replace(/--.*/g, "");
}

// Consume the entire list, including separators. Skipping an unknown entry could hide a syscall.
function allowanceEntries(text) {
	const list = /(?:^|\n)allowances\s*=\s*\[([\s\S]*)\]\s*$/.exec(withoutComments(text))?.[1].trim();
	if (list === undefined) return;
	const entry = /\(\s*"([^"]*)"\s*,\s*(?:(no_more|fallible_allocations|allocations)|calls_named\s*\[\s*("\w+"(?:\s*,\s*"\w+")*)\s*\])\s*\)\s*(?:,\s*|$)/y;
	const entries = [];
	while (entry.lastIndex < list.length) {
		const match = entry.exec(list);
		if (!match) return;
		const [, prefix, plain, calls] = match;
		entries.push({ prefix, allowance: plain ?? "calls_named", calls: calls?.match(/\w+/g) ?? [] });
	}
	return entries;
}

// Each function of a source file, named as Allows.antt does, with where it starts in `code`, which has no comments.
function functionsOf(code) {
	const found = [];
	const impls = [];
	let depth = 0;
	const item = /\bimpl\b([^{;]*)\{|\bfn\s+(\w+)|((?:#\s*\[[^\]]*\]\s*)+)(?:pub(?:\s*\([^)]*\))?\s+)?(?:struct|enum)\s+(\w+)|[{}]/g;
	for (const match of code.matchAll(item)) {
		const [text, header, fn, attributes, type] = match;
		if (attributes !== undefined) {
			if (/\[\s*derive\s*\([^)]*\bDrop\b/.test(attributes)) found.push({ name: `${type}::impl-Drop`, start: match.index });
		} else if (header !== undefined) {
			const words = header.replace(/<[^<>]*>/g, "").replace(/\bwhere\b[\s\S]*/, "").trim().split(/\s+for\s+/);
			impls.push({ depth, type: words.at(-1).split("::").at(-1), trait: words.length > 1 ? words[0].split("::").at(-1) : undefined });
			depth += 1;
		} else if (fn !== undefined) {
			const owner = impls.at(-1);
			const name = !owner ? fn : owner.trait ? `impl-${owner.trait}-for-${owner.type}` : `impl-${owner.type}::${fn}`;
			found.push({ name, start: match.index });
		} else {
			depth += text === "{" ? 1 : -1;
			if (impls.at(-1)?.depth === depth) impls.pop();
		}
	}
	return found;
}

// A binary can have no default but no_more, as no list allows the start of a thread. So each module needs its own, and each
// function of the roots is limited or reviewed.
function osProblems(files, name, p, text, reviewed) {
	const entries = allowanceEntries(text);
	if (!entries) return [`${p} must list only no_more, fallible_allocations, allocations and calls_named with names`];
	const named = new Set(entries.map(({ prefix }) => prefix));
	const sources = new Map();
	for (const [source, text] of files) {
		const module = new RegExp(`^rattle/${name}/src/(.+)\\.rt$`).exec(source)?.[1];
		if (module) sources.set(module.replace(/\/mod$/, "").replaceAll("/", "::"), stripRtNoise(text));
	}
	const roots = ["lib", "main"].filter((root) => sources.has(root));
	const modules = [...sources.keys()].filter((module) => !roots.includes(module));

	const found = entries.some(({ allowance }) => allowance === "calls_named") ? [] : [`${p} must declare calls_named`];
	for (const { prefix, calls } of entries) {
		for (const syscall of calls) {
			if (FORBIDDEN_SYSCALL.test(syscall)) found.push(`${p} must not allow forbidden syscall "${syscall}" for "${prefix}"`);
		}
	}
	for (const module of modules) {
		const parents = module.split("::").map((_, at, parts) => parts.slice(0, at + 1).join("::"));
		if (!named.has("") && !parents.some((parent) => named.has(parent))) found.push(`${p} must limit all of "${module}"`);
	}
	const uses = {
		allocations: entries.filter(({ allowance }) => allowance === "allocations").map(({ prefix }) => prefix),
		modules: entries
			.filter(({ prefix, allowance }) => allowance !== "no_more" && (modules.includes(prefix) || prefix === "" || prefix.endsWith("::")))
			.map(({ prefix }) => prefix),
		roots: [...new Set(roots.flatMap((root) => functionsOf(sources.get(root)).map((fn) => fn.name)))].filter((fn) => !named.has(fn)),
	};
	const wants = {
		allocations: (prefix) => `${p} must not let "${prefix}" abort without memory. Use fallible_allocations`,
		modules: (prefix) => `${p} must limit functions of "${prefix}", not all of it at once`,
		roots: (fn) => `${p} must limit "${fn}" of the crate's root`,
	};
	for (const [kind, used] of Object.entries(uses)) {
		found.push(...used.filter((item) => !reviewed[kind].includes(item)).map(wants[kind]));
		for (const item of reviewed[kind]) {
			if (!used.includes(item)) found.push(`${p} doesn't need "${item}" any more. Remove it from ${kind} of ${name} in tests/crates.mjs`);
		}
	}
	if (sources.has("main") && !isConfined(sources)) {
		found.push(`rattle/${name}/src/main.rt must reach the call of landlock_restrict_self from main`);
	}
	return found;
}

// Whether `main`, or a function of main.rt that it reaches, gives up its rights with Landlock or calls a module's function
// that does.
function isConfined(sources) {
	const textsOf = (code) => functionsOf(code).map(({ name, start }, at, all) => ({ name, text: code.slice(start, all[at + 1]?.start) }));
	const calls = (text, name) => new RegExp(`\\b${name}\\s*\\(`).test(text);
	const confining = [...sources]
		.filter(([module]) => module !== "main")
		.flatMap(([module, code]) => textsOf(code).filter(({ text }) => calls(text, "landlock_restrict_self")).map(({ name }) => `${module}::${name}`));
	const functions = textsOf(sources.get("main"));
	const reached = new Set(functions.filter(({ name }) => name === "main"));
	for (const { text } of reached) {
		if (["landlock_restrict_self", ...confining].some((name) => calls(text, name))) return true;
		// The text of a function starts with its own name.
		const body = text.slice(text.indexOf("{"));
		for (const fn of functions) if (calls(body, fn.name)) reached.add(fn);
	}
	return false;
}

function allowanceProblems(p, text, { lacksDefault, hasModules }) {
	const entries = allowanceEntries(text);
	if (!entries || entries.some(({ allowance }) => allowance !== "no_more" && allowance !== "fallible_allocations")) {
		return [`${p} must list only ("name", no_more) and ("name", fallible_allocations)`];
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
	// The queue runs every task on ARM64, and those with this tag on x86-64. A task that neither takes would land untested.
	const { repo, tests } = toml(files.get("quest.toml"));
	for (const [key, task] of Object.entries(tests)) {
		if (task.tier !== "gate") continue;
		if (task.os || task.arch) found.push(`[tests.${key}] must select hosts with platforms, not os or arch`);
		const platforms = task.platforms ?? repo?.platforms ?? ["linux/aarch64"];
		const isTagged = task.tags?.includes("x86_64") ?? false;
		if (key === "test-sdk") {
			if (!isTagged || !platforms.includes("linux/aarch64") || !platforms.includes("linux/x86_64")) {
				found.push("[tests.test-sdk] must run on both Linux queue runners with the x86_64 tag");
			}
		} else if (platforms.includes("linux/aarch64")) {
			if (isTagged) found.push(`[tests.${key}] runs on ARM64 in the queue. Remove its x86_64 tag`);
		} else if (!isTagged || !platforms.includes("linux/x86_64")) {
			found.push(`[tests.${key}] must run on linux/aarch64, or on linux/x86_64 with the x86_64 tag, to gate the queue`);
		}
	}
	if (files.has("Cargo.toml")) found.push("Remove the root Cargo.toml. Rust is generated from rattle/");
	// A shebang runs, so it is not a comment.
	const recipes = (files.get("justfile") ?? "").replace(/^\s*#(?!!).*/gm, "");
	for (const [, name] of recipes.matchAll(/^@?(test-[\w-]+)(?!\s*:=)(?=[\s:])/gm)) {
		if (name !== "test-crate") found.push(`Remove the justfile recipe ${name}. Use just test-crate`);
	}
	// gateProblems reads these lines, so one that it can't read would hide a crate from it.
	if ((recipes.match(/\bothers\+?=/g) ?? []).length !== [...recipes.matchAll(OTHERS)].length) {
		found.push("justfile must write each case of others as `crate) others=(crates) ;;` on one line");
	}
	for (const [, name, others] of recipes.matchAll(OTHERS)) {
		if (name === "*" && others.trim()) found.push("justfile must name the crate of each nonempty others, not *");
		if (name !== "*" && !files.has(`rattle/${name}/snek.toml`)) found.push(`${name} no longer exists. Remove its others from justfile`);
	}
	if (/\bnix\s+(-.*\s)?build\b|\bnixpkgs#/.test(recipes)) {
		found.push("justfile must not run nix build or nixpkgs#. Pin the tool in flake.nix");
	}
	return found;
}

function selfTest() {
	const lists = {
		osFacing: { metrics_os: { allocations: ["a::key"], modules: ["b"], roots: ["impl-Drop-for-Open", "main"] } },
		withNativeFfi: { metrics_pure: { directory: "ffi" }, metrics_os: { directory: "native_ffi", axioms: 1 } },
		withoutNoMoreDefault: ["metrics_open"],
		withModuleAllowances: ["metrics_mods"],
	};
	const allows = (entries) => `mod Allows where\nallowances = [\n${entries}\n]\n`;
	const allowances = {
		metrics_pure: allows('  ("", no_more), -- unrestricted\n  ("a::f", fallible_allocations),\n  ("b", no_more),'),
		metrics_open: 'allowances = [("", fallible_allocations)]\n',
		metrics_mods: allows('("", no_more),\n("a", fallible_allocations)'),
		metrics_os: allows(
			'("a", no_more),\n("a::confine", calls_named [ "landlock_restrict_self", "close" ]),\n("a::key", allocations),\n("b", calls_named ["read"]),\n("add", fallible_allocations),\n("start", no_more),\n("Owned::impl-Drop", fallible_allocations)',
		),
	};
	const valid = new Map([
		[
			"justfile",
			"# nix build nixpkgs#x\ntest:\n    just test-crate a a\n\ntest-crate crate:\n    nix develop --command just build\n        metrics_open) others=(metrics_mods) ;;\n        *) others=() ;;\n",
		],
	]);
	const modes = { metrics_pure: " --include-tests", metrics_mods: " --native-only" };
	let tasks = "";
	for (const [name, text] of Object.entries(allowances)) {
		const short = name.replace("metrics_", "");
		valid.set(`rattle/${name}/snek.toml`, "");
		valid.set(`rattle/${name}/specs/Allows.antt`, text);
		valid.set(
			`rattle/${name}/README.md`,
			"<!-- proven -->\n| Claim | Evidence |\n| --- | --- |\n| Ends | [Allows](specs/Allows.antt) in [src](src) |\n<!-- /proven -->\n",
		);
		for (const root of ["lib", "main"]) valid.set(`rattle/${name}/src/${root}.rt`, "#![never_panics]\n#![total]\n");
		valid.set(`tests/${short}.rs`, 'include!("common/mod.rs");\n');
		const scripts = name === "metrics_mods" ? [] : [`tests/${short}.mjs`];
		for (const script of scripts) valid.set(script, "");
		const other = name === "metrics_open" ? "rattle/metrics_mods/**" : "rattle/metrics_open/**";
		const paths = ["flake.lock", "snek.toml", `rattle/${name}/**`, other, `tests/${short}.rs`, ...scripts, "tests/common/**"];
		const host = name === "metrics_os" ? 'tags = ["crate","x86_64"]\nplatforms = ["linux/x86_64"]' : 'tags = ["crate"]';
		tasks += `[tests.test-${short}]\ntier = "gate"\n${host}\nrun = "just test-crate ${name} ${short}${modes[name] ?? ""}"\npaths = ${JSON.stringify(paths)}\n`;
	}
	valid.set("quest.toml", tasks);
	valid.set("snek.toml", '[external.shared]\npath = "rattle/shared"\n');
	valid.set("rattle/metrics_pure/ffi/zstd.rs", "");
	valid.set("rattle/metrics_pure/mir/cases.txt", "golden 00 1 miri\ngolden 01 2\n");
	valid.set(
		"rattle/metrics_pure/src/table.rt",
		"struct T { map: BTreeMap<u64, usize>, items: Vec<u64> }\nfn f(t: &T, map: &[u64]) { let _ = t.items.iter(); for _ in map {} }\n",
	);
	valid.set("rattle/metrics_pure/src/cases.rt", "use std::hash::DefaultHasher;\n");
	const pure = "rattle/metrics_pure";
	const os = "rattle/metrics_os";
	valid.set(`${pure}/snek.toml`, 'deps = ["metrics_open", "shared"]\n[rs]\ninterpreted = ["metrics_pure::cases::golden"]\n');
	valid.set(`${os}/snek.toml`, `[foreign]\naxioms = "review/verdict.axioms"\nimage = "${os}/native_ffi/image.sh"\nsources = ["${os}/native_ffi/seam.c", "${os}/native_ffi/deps"]\n`);
	const verdict = `${os}/review/verdict.axioms`;
	valid.set(verdict, "axiom metrics_os::foreign::read, of the symbol `read`\n  // axiom explanation\n");
	for (const source of ["image.sh", "seam.c", "deps/a.c"]) valid.set(`${os}/native_ffi/${source}`, "");
	valid.delete(`${os}/src/lib.rt`);
	valid.set(
		`${os}/src/main.rt`,
		"#![never_panics]\nmod a;\nmod b;\n#[derive(Clone, Drop)]\npub struct Owned {}\nstruct Open { a: u8 }\nimpl Drop for Open { fn drop(&mut self); }\nfn add() { if true {} }\nfn main() { start(); }\nfn start() { a::confine(); }\n",
	);
	valid.set(`${os}/src/a.rt`, "pub fn confine() { linux::landlock_restrict_self(0, 0); }\nfn key() {}\n");
	valid.set(`${os}/src/b/mod.rt`, "");
	valid.set(`${os}/src/b/c.rt`, "");

	const edit = (p, from, to) => (files) => {
		if (!files.get(p).includes(from)) throw new Error(`Self-test fixture ${p} lacks ${from}`);
		files.set(p, files.get(p).replace(from, to));
	};
	const editTask = (key, from, to) => (files) => {
		const [before, after] = files.get("quest.toml").split(`[tests.${key}]`);
		if (!after?.includes(from)) throw new Error(`Self-test fixture [tests.${key}] lacks ${from}`);
		files.set("quest.toml", `${before}[tests.${key}]${after.replace(from, to)}`);
	};
	const append = (p, text) => (files) => files.set(p, (files.get(p) ?? "") + text);
	const remove = (p) => (files) => files.delete(p);
	const cases = [
		[edit("quest.toml", '"snek.toml",', ""), "[tests.test-pure] paths must include snek.toml"],
		[edit("quest.toml", "[tests.test-pure]", "[tests.other]"), "Missing gate task [tests.test-pure]"],
		[edit("quest.toml", '"flake.lock",', ""), "[tests.test-pure] paths must include flake.lock"],
		[edit("quest.toml", '"rattle/metrics_pure/**",', ""), "paths must include rattle/metrics_pure/**"],
		[edit("quest.toml", '"rattle/metrics_open/**",', ""), "[tests.test-pure] paths must include rattle/metrics_open/**"],
		[edit("quest.toml", '"tests/pure.rs",', ""), "paths must include tests/pure.rs"],
		[edit("quest.toml", '"tests/pure.mjs",', ""), "paths must include tests/pure.mjs"],
		[edit("quest.toml", ',"tests/common/**"', ""), "paths must include tests/common/**"],
		[remove("tests/pure.mjs"), "Missing tests/pure.mjs"],
		[editTask("test-mods", " --native-only", ""), "Missing tests/mods.mjs", "paths must include tests/mods.mjs"],
		[editTask("test-mods", " --native-only", " --native-only && node tests/mods.mjs"), "Missing tests/mods.mjs", "paths must include tests/mods.mjs"],
		[editTask("test-open", '"rattle/metrics_mods/**",', ""), "[tests.test-open] paths must include rattle/metrics_mods/**"],
		[edit("justfile", "others=(metrics_mods) ;;", "others=(metrics_mods); echo ;;"), "must write each case of others"],
		[edit("justfile", "others=() ;;", "others=() ;;\n    others+=(metrics_os)"), "must write each case of others"],
		[edit("justfile", "*) others=()", "*) others=(metrics_os)"), "must name the crate of each nonempty others"],
		[edit("justfile", "metrics_open) others", "metrics_gone) others"), "metrics_gone no longer exists. Remove its others"],
		[editTask("test-pure", 'tags = ["crate"]', 'tags = ["crate"]\nplatforms = ["linux/x86_64"]'), "[tests.test-pure] must run on linux/aarch64"],
		[(files) => files.set("quest.toml", `[repo]\nplatforms = ["linux/x86_64"]\n${files.get("quest.toml")}`), ...["pure", "open", "mods"].map((name) => `[tests.test-${name}] must run on linux/aarch64`)],
		[editTask("test-pure", 'tags = ["crate"]', 'tags = ["crate"]\nos = ["linux"]\narch = ["x86_64"]'), "must select hosts with platforms"],
		[append("quest.toml", '[tests.test-sdk]\ntier = "gate"\npaths = ["flake.lock"]\n'), "must run on both Linux queue runners"],
		[editTask("test-os", '"crate","x86_64"', '"crate"'), "[tests.test-os] must run on linux/aarch64"],
		[editTask("test-os", 'platforms = ["linux/x86_64"]', 'platforms = ["macos/aarch64"]'), "[tests.test-os] must run on linux/aarch64"],
		[editTask("test-os", 'platforms = ["linux/x86_64"]', ""), "[tests.test-os] runs on ARM64 in the queue"],
		[
			edit(`${pure}/snek.toml`, "metrics_open", "metrics_gone"),
			"Missing rattle/metrics_gone/snek.toml",
			"paths must include rattle/metrics_gone/**",
		],
		[append(`${pure}/specs/Allows.antt`, "alias = unrestricted\n"), "must not use unrestricted", "must list only"],
		[edit(`${os}/specs/Allows.antt`, "\n]\n", ', ("c", unrestricted)\n]\n'), "must not use unrestricted", "must list only"],
		[edit("rattle/metrics_open/specs/Allows.antt", "allowances", "from M use unrestricted\nallowances"), "must not use unrestricted"],
		[edit(`${os}/specs/Allows.antt`, "\n]\n", ", E\n]\n"), "must list only"],
		[append(`${os}/specs/Allows.antt`, "  ++ more_calls\n"), "must list only"],
		[edit(`${os}/specs/Allows.antt`, '["read"]', '["read"])'), "must list only"],
		[edit(`${os}/specs/Allows.antt`, '"read"', '"*"'), "must list only"],
		...[
			"execve", "execveat", "fork", "vfork", "clone", "clone3", "clone_thread", "ptrace", "mount", "umount2",
			"setuid", "setgid", "setresuid", "setresgid", "unshare", "setns", "chroot", "pivot_root", "pivot_root_at",
		].map((name) => [
			edit(`${os}/specs/Allows.antt`, '"read"', `"read", -- comment\n "${name}", "close"`),
			`forbidden syscall "${name}" for "b"`,
		]),
		[edit(`${os}/specs/Allows.antt`, 'calls_named ["read"]', "calls_named []"), "must list only"],
		[edit(`${os}/specs/Allows.antt`, 'calls_named ["read"]', "may_call"), "must list only"],
		[
			(files) => {
				edit(`${os}/specs/Allows.antt`, 'calls_named ["read"]', "fallible_allocations")(files);
				edit(`${os}/specs/Allows.antt`, 'calls_named [ "landlock_restrict_self", "close" ]', "no_more")(files);
			},
			"must declare calls_named",
		],
		[edit(`${os}/specs/Allows.antt`, '("a", no_more),', ""), 'must limit all of "a"'],
		[append(`${os}/src/c.rt`, ""), 'must limit all of "c"'],
		[append(`${os}/src/c/d.rt`, ""), 'must limit all of "c::d"'],
		[edit(`${os}/specs/Allows.antt`, '("b", calls_named', '("b::c", calls_named'), 'must limit all of "b"', 'must limit functions of "b::c"', 'need "b" any more'],
		[edit(`${os}/specs/Allows.antt`, '("a", no_more)', '("a", fallible_allocations)'), 'must limit functions of "a"'],
		[edit(`${os}/specs/Allows.antt`, '("a", no_more)', '("", calls_named ["read"])'), 'must limit functions of ""'],
		[edit(`${os}/specs/Allows.antt`, '("b", calls_named ["read"])', '("b", no_more)'), 'need "b" any more'],
		[edit(`${os}/specs/Allows.antt`, '"a::confine", calls_named [ "landlock_restrict_self", "close" ]', '"a::confine", allocations'), 'must not let "a::confine" abort'],
		[edit(`${os}/specs/Allows.antt`, '("a::key", allocations)', '("a::key", fallible_allocations)'), 'need "a::key" any more'],
		[append(`${os}/src/main.rt`, "impl Drop for Handle { fn drop(&mut self); }\n"), 'must limit "impl-Drop-for-Handle"'],
		[append(`${os}/src/main.rt`, "impl core::fmt::Debug for Thing { fn fmt() {} }\n"), 'must limit "impl-Debug-for-Thing"'],
		[edit(`${os}/specs/Allows.antt`, "Owned::impl-Drop", "impl-Drop-for-Owned"), 'must limit "Owned::impl-Drop"'],
		[append(`${os}/src/main.rt`, "#[derive(Drop)]\n#[repr(u8)]\npub(crate) enum Other { A }\n"), 'must limit "Other::impl-Drop"'],
		[append(`${os}/src/main.rt`, "fn more() {}\n"), 'must limit "more"'],
		[append(`${os}/src/main.rt`, "impl<T> Wide<T> { fn more() {} }\nfn add() {}\n"), 'must limit "impl-Wide::more"'],
		[edit(`${os}/specs/Allows.antt`, '("add", fallible_allocations)', '("add", fallible_allocations), ("main", no_more)'), 'need "main" any more'],
		[edit(`${os}/src/main.rt`, "a::confine();", "// a::confine();\n"), "must reach the call of landlock_restrict_self from main"],
		[edit(`${os}/src/a.rt`, "linux::landlock_restrict_self(0, 0);", '"landlock_restrict_self(";'), "must reach the call of landlock_restrict_self from main"],
		[edit(`${os}/src/main.rt`, "start(); }", "}"), "must reach the call of landlock_restrict_self from main"],
		[
			edit(`${os}/src/main.rt`, "a::confine(); }", "}\nfn add() { linux::landlock_restrict_self(0, 0); }"),
			"must reach the call of landlock_restrict_self from main",
		],
		[edit(`${os}/src/a.rt`, "{ linux::", "{}\nfn unused() { linux::"), "must reach the call of landlock_restrict_self from main"],
		[remove(`${pure}/specs/Allows.antt`), "Missing rattle/metrics_pure/specs/Allows.antt", 'links missing path "specs/Allows.antt"'],
		[edit(`${pure}/specs/Allows.antt`, '("", no_more)', '("", fallible_allocations)'), 'must have ("", no_more)'],
		[edit(`${pure}/specs/Allows.antt`, '("", no_more)', '-- ("", no_more)'), 'must have ("", no_more)'],
		[edit("rattle/metrics_mods/specs/Allows.antt", '("a"', '(""'), 'must have ("", no_more)', "names every function"],
		[edit(`${pure}/specs/Allows.antt`, '("b", no_more)', '("b", may_allocate)'), "must list only"],
		[edit(`${pure}/specs/Allows.antt`, '("b", no_more)', '{- ("b", no_more) -}'), "must list only"],
		[edit(`${pure}/specs/Allows.antt`, '"a::f", fallible_allocations', '"a::f", allocations'), "must list only"],
		[edit("rattle/metrics_open/specs/Allows.antt", "fallible_allocations", "no_more"), "from withoutNoMoreDefault"],
		[edit(`${pure}/specs/Allows.antt`, '"a::f"', '"a"'), 'not all of "a"'],
		[edit(`${pure}/specs/Allows.antt`, '"a::f"', '"a::"'), 'not all of "a::"'],
		[edit("rattle/metrics_mods/specs/Allows.antt", '"a"', '"a::f"'), "from withModuleAllowances"],
		[edit(`${pure}/src/lib.rt`, "#![never_panics]", ""), "lib.rt must declare #![never_panics]"],
		[edit(`${pure}/src/lib.rt`, "#![total]", "// #![total]"), "lib.rt must declare #![total]"],
		[edit(`${pure}/src/main.rt`, "#![never_panics]", ""), "main.rt must declare #![never_panics]"],
		[edit(`${pure}/src/main.rt`, "#![total]", ""), "main.rt must declare #![total]"],
		[remove(`${pure}/src/main.rt`), "Missing rattle/metrics_pure/src/main.rt"],
		[edit(`${os}/src/main.rt`, "#![never_panics]", ""), "must declare #![never_panics]"],
		[
			remove(`${os}/src/main.rt`),
			"Missing rattle/metrics_os/src/lib.rt",
			"Missing rattle/metrics_os/src/main.rt",
			'need "main" any more',
			'need "impl-Drop-for-Open" any more',
		],
		[remove(`${pure}/README.md`), "must have a <!-- proven --> table"],
		[edit(`${pure}/README.md`, "<!-- /proven -->", ""), "must have a <!-- proven --> table"],
		[edit(`${pure}/README.md`, "| Ends | [Allows](specs/Allows.antt) in [src](src) |\n", ""), "must have a <!-- proven --> table"],
		[edit(`${pure}/README.md`, "specs/Allows.antt", "specs/Missing.antt"), 'links missing path "specs/Missing.antt"'],
		[edit(`${pure}/mir/cases.txt`, " miri", ""), 'function "golden" needs one line ending with " miri"'],
		[append(`${pure}/mir/cases.txt`, "extra 00 1 miri\n"), 'function "extra" isn\'t in interpreted'],
		[edit(`${pure}/snek.toml`, "::golden", "::golden\", \"metrics_pure::cases::gone"), 'no line for the interpreted function "gone"'],
		[remove(`${pure}/mir/cases.txt`), 'no line for the interpreted function "golden"'],
		[editTask("test-pure", " --include-tests", ""), "must pass --include-tests"],
		[append(`${pure}/src/lib.rt`, "use std::hash::DefaultHasher;\n"), "must use metrics_core::SeededState"],
		[append(`${pure}/src/deep/er.rt`, "use std::hash::DefaultHasher;\n"), "deep/er.rt must use metrics_core::SeededState"],
		[append(`${pure}/src/lib.rt`, 'const Q: u8 = b\'"\';\nuse std::hash::DefaultHasher;\nconst S: &str = "http://x";\n'), "must use metrics_core::SeededState"],
		[append(`${pure}/src/table.rt`, "fn g(t: &mut T) { t.map.remove(&1); }\n"), 'calls "map.remove"'],
		[append(`${pure}/src/table.rt`, "fn g(t: &T) { let _ = t.map\n    .keys(); }\n"), 'calls "map.keys"'],
		[append(`${pure}/src/table.rt`, "fn g(t: &T) { for _ in &t.map {} }\n"), 'iterates over BTreeMap/BTreeSet "map"'],
		[append(`${pure}/src/table.rt`, "fn g(m: &mut BTreeMap<u64, u64>) { m.retain(|_, _| true); }\n"), 'calls "m.retain"'],
		[append(`${pure}/src/table.rt`, "fn g(m: &mut BTreeMap<u64, u64>) { BTreeMap::iter(m); }\n"), "uses BTreeMap/BTreeSet::iter"],
		[append("rattle/metrics_open/native_ffi/disk.rs", ""), "metrics_open has foreign code", "outside a reviewed FFI directory"],
		[remove(`${pure}/ffi/zstd.rs`), "metrics_pure has no foreign code"],
		[append("rattle/metrics_open/snek.toml", "[foreign]\nstack = 1\n"), "metrics_open has foreign code", "must name a file inside the crate"],
		[append(`${pure}/src/stray.rs`, ""), "stray.rs is outside a reviewed FFI directory"],
		[append(`${os}/.hidden/ffi/stray.c`, ""), "stray.c is outside a reviewed FFI directory"],
		[append(`${os}/ffi/other.rs`, ""), "other.rs is outside a reviewed FFI directory"],
		[append("rattle/stray.c", ""), "stray.c is outside a reviewed FFI directory"],
		[edit(`${os}/snek.toml`, '[foreign]', '[retired]'), "no longer needs an axiom ceiling"],
		[remove(verdict), `[foreign].axioms names missing ${verdict}`],
		[edit(`${os}/snek.toml`, "review/verdict.axioms", "../metrics_pure/ffi/zstd.rs"), "must name a file inside the crate"],
		[edit(`${os}/snek.toml`, "review/verdict.axioms", "/tmp/outside"), "must name a file inside the crate"],
		[append(verdict, "  axiom metrics_os::foreign::extra\n"), "exceeds the reviewed axiom ceiling of 1 (found 2)"],
		[edit(verdict, "axiom metrics_os", "// axiom metrics_os"), "0 axioms. Lower the ceiling of 1"],
		[(_, lists) => delete lists.withNativeFfi.metrics_os.axioms, "exceeds the reviewed axiom ceiling of 0 (found 1)"],
		[edit(`${os}/snek.toml`, "native_ffi/seam.c", "src/seam.c"), "isn't in the reviewed FFI directory"],
		[edit(`${os}/snek.toml`, "native_ffi/seam.c", "native_ffi/../seam.c"), "isn't in the reviewed FFI directory"],
		[remove(`${os}/native_ffi/image.sh`), "names missing rattle/metrics_os/native_ffi/image.sh"],
		[remove(`${os}/native_ffi/deps/a.c`), "names missing rattle/metrics_os/native_ffi/deps"],
		[append("Cargo.toml", ""), "Remove the root Cargo.toml"],
		[append("justfile", "test-pure:\n    true\n"), "Remove the justfile recipe test-pure"],
		[append("justfile", '@test-pure mode="a":\n    true\n'), "Remove the justfile recipe test-pure"],
		[append("justfile", "tool:\n    nix build .#tool\n"), "must not run nix build"],
		[append("justfile", "tool:\n    nix --option a 'b c' build github:a/b\n"), "must not run nix build"],
		[append("justfile", "tool:\n    nix run nixpkgs#tool\n"), "must not run nix build"],
		[append("justfile", "tool:\n    #!/usr/bin/env -S nix shell nixpkgs#tool\n"), "must not run nix build"],
		...Object.keys(lists).map((list) => [
			(_, lists) => {
				if (list === "osFacing" || list === "withNativeFfi") lists[list].metrics_gone = {};
				else lists[list].push("metrics_gone");
			},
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
	const found = problems(
		repositoryFiles(),
		{
			osFacing: OS_FACING,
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

// Trace the production binary under Landlock. Separate threads' traces so an
// unrelated directory sync cannot satisfy the writer's durability barrier.
import assert from "node:assert/strict";
import { once } from "node:events";
import { existsSync, linkSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, watch, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { CERTS, LEVELS, answer, fresh, load, run, start, stop } from "./host.mjs";

const segment = "00000000000000000001.log";
const stage = "00000000000000000000.tmp";

function put(data, directory, name, bytes = "") {
	mkdirSync(join(data, directory), { recursive: true });
	writeFileSync(join(data, directory, name), bytes);
}

function rawBlock(data) {
	// BlockBuilder, Codec::Raw, one GaugeInt load=42 at soak0/node,
	// cursor and epoch 1, no labels. Keep this independent of the server's zstd writer.
	const name = "0000001700000000000-0000001700000000100-fa433ee00ad42c503c33f28290805d65397fc7b004c361cf935b204c470ee4ab.blk";
	const bytes = Buffer.from("TUIwNAEEAYCgq/75YgAAAwFUAAAAAIDQlf+8MeTQlf+8MQEAAQEBAAACBGxvYWQKc29hazAvbm9kZQABAQAAAASA0JX/vDGA0JX/vDEBAAABARAQHhBN6PEY1xocDAa8E/EQkl/rHJrI5IY3zaoY8VL4mahgAAAA+kM+4ArULFA8M/KCkIBdZTl/x7AEw2HPk1sgTEcO5KtNQjA0", "base64");
	put(data, "blocks/soak0/raw", name, bytes);
	return join(data, "blocks/soak0/raw", name);
}

function args(data, command = "serve") {
	return [command, "--listen", "127.0.0.1:0", "--data-dir", data, "--cert-dir", CERTS, "--durability", "frame-log"];
}

function tracedPid(server) {
	const pid = server.child.pid;
	const child = Number(readFileSync(`/proc/${pid}/task/${pid}/children`, "utf8").trim());
	assert.ok(Number.isSafeInteger(child) && child > 1);
	return child;
}

async function recover(data, by) {
	const server = await run(args(data), data, by);
	process.kill(tracedPid(server), "SIGTERM");
	const { code, said } = await server.ended;
	assert.equal(code, 0, said);
}

// A regression that reaches readiness must fail immediately, even though
// a successful server would normally keep running until signalled.
async function refused(data, by, reason) {
	await assert.rejects(recover(data, by), (error) => {
		assert.match(error.message, /ended with 1:/);
		assert.match(error.message, reason);
		return true;
	});
}

async function trace(data, inject = [], beforeFlush) {
	const logs = fresh("trace");
	mkdirSync(logs);
	const soak = [...args(data, "soak"), ...load({ series: 1, tenants: 1, every: 10 }, 0)];
	const server = await run(soak, data, ["strace", "--kill-on-exit", "-ff", "-y", "-s", "256", "-o", join(logs, "calls"), "-e", "trace=openat,write,fsync,fdatasync,renameat,linkat,unlinkat,mkdirat", ...inject]);
	// The only child of strace is the server. Finish the one-tick soak and
	// let SIGTERM flush it, then wait for strace to finish writing every file.
	const child = tracedPid(server);
	await Promise.race([server.ended.then(({ said }) => assert.fail(said)), new Promise((done) => {
		const check = () => { if (server.said.includes("soak: done:")) done(); };
		server.child.stdout.on("data", check);
		check();
	})]);
	beforeFlush?.();
	process.kill(child, "SIGTERM");
	const { code, said } = await server.ended;
	assert.equal(code, 0, said);
	assert.match(said, /done: samples=1 /);
	return tracesOf(logs, data);
}

function tracesOf(logs, data) {
	return readdirSync(logs).map((file) => readFileSync(join(logs, file), "utf8").replaceAll(data, "").trim().split("\n"));
}

function ordered(traces, ...steps) {
	const lines = traces.find((lines) => lines.some((line) => steps[0].test(line)));
	assert.ok(lines, `missing ${steps[0]} in ${traces.flat().join("\n")}`);
	let at = 0;
	for (const step of steps) {
		while (at < lines.length && !step.test(lines[at])) at++;
		assert.ok(at < lines.length, `missing ${step} in order in ${lines.join("\n")}`);
		at++;
	}
}

export function storage() {
	test("a reopened segment is durable before the first append", async () => {
		const data = fresh("reopen");
		put(data, "log", segment);
		// Leave an empty segment in place despite recovery's best-effort cleanup.
		const traces = await trace(data, ["-e", "inject=unlinkat:error=EIO:when=1"]);
		ordered(traces, /unlinkat.*\.log".*EIO/);
		ordered(traces, /openat.*\.log".*O_APPEND.* = \d+/, /fsync\(\d+<\/log>\) += 0/, /write\(\d+<\/log\/.*\.log>/, /fdatasync.*\.log>\) += 0/);
	});

	test("staging cleanup and segment retirement sync their own parents", async () => {
		const data = fresh("cleanup");
		put(data, "log", "checkpoint.tmp");
		put(data, "blocks/soak0/raw", stage);
		const traces = await trace(data);
		for (const thread of traces) {
			for (const [at, line] of thread.entries()) {
				const removed = /^unlinkat\((\d+<[^>]+>), .* = 0$/.exec(line);
				if (removed) assert.ok(thread[at + 1]?.startsWith(`fsync(${removed[1]})`) && thread[at + 1].endsWith("= 0"), thread.slice(at, at + 2).join("\n"));
			}
		}
		ordered(traces, /unlinkat.*\/raw>.*\.tmp".* = 0/, /unlinkat.*checkpoint\.tmp".* = 0/);
		ordered(traces, /unlinkat.*\.log".* = 0/);
	});

	test("a log staging name left after failed cleanup cannot block the next flush", async () => {
		const data = fresh("leftover");
		const previous = fresh("old-inode");
		writeFileSync(previous, "incomplete");
		const stage = join(data, "log/checkpoint.tmp");
		// Leave a staging name *after* startup cleanup. A hard link lets us
		// distinguish unlink + exclusive create from truncating the old inode.
		const traces = await trace(data, [], () => linkSync(previous, stage));
		ordered(traces, /openat.*"checkpoint\.tmp".*EEXIST/, /unlinkat.*"checkpoint\.tmp".* = 0/, /fsync.*\/log>\) += 0/, /openat.*"checkpoint\.tmp".*O_EXCL.* = \d+/, /renameat.*"checkpoint".* = 0/);
		assert.equal(readFileSync(previous, "utf8"), "incomplete");
		assert.ok(!existsSync(stage) && existsSync(join(data, "log/checkpoint")));
	});

	test("upgrade preallocates every missing expiry record and rejects two damaged slots", async () => {
		const data = fresh("upgrade");
		for (const tenant of ["soak0", "%root"]) mkdirSync(join(data, "blocks", tenant, "raw"), { recursive: true });
		const calls = fresh("allocation");
		const trace = ["strace", "--kill-on-exit", "-y", "-s", "64", "-o", calls, "-e", "trace=write,fsync,linkat"];
		await recover(data, trace);
		const lines = readFileSync(calls, "utf8").split("\n");
		const writes = lines.filter((line) => line.startsWith("write("));
		const at = writes.findIndex((line) => /blocks\/[^/]+\/\d+\.expired\.tmp>.*8192\) += 8192/.test(line)) + 1;
		assert.ok(at > 0, writes.join("\n"));
		const file = join(data, "blocks/soak0/expired");
		for (const name of [file, join(data, "blocks/%root/expired")]) {
			assert.equal(statSync(name).size, 8192);
			assert.ok(statSync(name).blocks >= 16);
			rmSync(name);
		}
		await refused(data, [...trace, "-e", `inject=write:error=ENOSPC:when=${at}`], /expired .*8192 bytes.*Free 16384 bytes/);
		await recover(data, trace);
		// A process may have died between writing a valid slot and syncing it.
		// The next start must finish that sync before relying on the slot.
		await recover(data, trace);
		const syncs = readFileSync(calls, "utf8").split("\n").filter((line) => line.startsWith("fsync("));
		const sync = syncs.findIndex((line) => line.includes("/expired>")) + 1;
		assert.ok(sync > 0, syncs.join("\n"));
		await refused(data, [...trace, "-e", `inject=fsync:error=EIO:when=${sync}`], /cannot read blocks\/.*\/expired/);
		const bytes = readFileSync(file);
		bytes[12] ^= 1;
		writeFileSync(file, bytes);
		await recover(data, trace);
		bytes[4096 + 12] ^= 1;
		writeFileSync(file, bytes);
		await refused(data, trace, /blocks\/soak0\/expired .*8192 bytes.*remove a damaged file/);
		assert.deepEqual(readFileSync(file), bytes);
	});

	test("expiration syncs the tier containing the deleted block", async () => {
		const data = fresh("expire");
		// The newest block stays even after its retention horizon, so give
		// compaction both a current block and one older than every tier.
		await trace(data);
		const old = rawBlock(data);
		const events = watch(old);
		const gone = once(events, "change");
		const logs = fresh("expiration");
		mkdirSync(logs);
		const by = ["strace", "--kill-on-exit", "-ff", "-y", "-s", "256", "-o", join(logs, "calls"), "-e", "trace=write,unlinkat,fsync"];
		try {
			const server = await run([...args(data), "--compact-every-ms", "10"], data, by);
			await Promise.race([gone, server.ended.then(({ said }) => assert.fail(said))]);
			process.kill(tracedPid(server), "SIGTERM");
			assert.equal((await server.ended).code, 0);
			assert.ok(!existsSync(old));
			ordered(tracesOf(logs, data), /write.*\/expired>.* = 4096$/, /fsync.*\/expired>\) += 0/, /unlinkat.*\/raw>.*\.blk".* = 0/, /fsync.*\/raw>\) += 0/);
		} finally {
			events.close();
		}
	});

	test("immutable publication syncs existing ancestors and links without replacing", async () => {
		const data = fresh("publish");
		mkdirSync(join(data, "blocks/soak0/raw"), { recursive: true });
		const traces = await trace(data);
		ordered(traces, /fsync\(\d+<\/blocks>\) += 0/, /fsync\(\d+<\/blocks\/soak0>\) += 0/, /fsync.*\/raw\/.*\.tmp>\) += 0/, /linkat.*\.tmp".*\.blk".* = 0/, /unlinkat.*\/raw>.*\.tmp".* = 0/, /fsync.*\/raw>\) += 0/, /renameat.*"checkpoint".* = 0/);
	});

	test("an existing directory does not hide a failed parent sync", async () => {
		const data = fresh("parent");
		mkdirSync(data);
		await refused(data, ["strace", "-o", fresh("calls"), "-e", "inject=fsync:error=EIO:when=1"], /can't open data-dir: .*errno 5/);
	});

	test("recovery never replaces a concurrent publisher or loses the original error", async () => {
		const data = fresh("conflict");
		await trace(data);
		const tier = join(data, "blocks/soak0/raw");
		const block = join(tier, readdirSync(tier).find((name) => name.endsWith(".blk")));
		const checkpoint = join(data, "log/checkpoint");
		const bytes = readFileSync(block);
		rmSync(checkpoint);
		// Hide the existing name on the initial lookup, as if it had appeared
		// between lookup and publication. The real linkat must then lose.
		const log = fresh("race");
		const by = ["strace", "--kill-on-exit", "-y", "-s", "256", "-o", log, "-e", "trace=openat,linkat,fsync,renameat"];
		await recover(data, by);
		const replay = readFileSync(log, "utf8").split("\n");
		const opens = replay.filter((line) => line.startsWith("openat("));
		const lookup = opens.findIndex((line) => line.endsWith(`<${block}>`)) + 1;
		assert.ok(lookup > 0);
		ordered([replay], /openat.*\.blk"/, /fsync.*\/raw>\) += 0/, /renameat.*"checkpoint"/);
		rmSync(checkpoint);
		const race = [...by, "-e", `inject=openat:error=ENOENT:when=${lookup}`];
		writeFileSync(block, "different");
		await refused(data, race, /another's name/);
		assert.match(readFileSync(log, "utf8"), /linkat.*EEXIST/);
		assert.equal(readFileSync(block, "utf8"), "different");
		assert.ok(!existsSync(checkpoint) && !existsSync(join(tier, stage)));
		writeFileSync(block, bytes);
		const inode = statSync(block).ino;
		await recover(data, race);
		assert.match(readFileSync(log, "utf8"), /linkat.*EEXIST/);
		assert.equal(statSync(block).ino, inode);
		assert.ok(existsSync(checkpoint) && !existsSync(join(tier, stage)));

		rmSync(checkpoint);
		rmSync(block);
		const errors = ["strace", "-o", log, "-e", "inject=linkat:error=EIO", "-e", "inject=unlinkat:error=ENOSPC"];
		await refused(data, errors, /errno 5/);
		assert.ok(!existsSync(checkpoint) && existsSync(join(tier, stage)));
		await stop(await start("serve", data));
		assert.deepEqual(readFileSync(block), bytes);
		assert.ok(existsSync(checkpoint) && !existsSync(join(tier, stage)));
	});

	test("raw MB04 pages on cache miss and hit", async () => {
		const data = fresh("raw");
		rawBlock(data);
		for (const budget of [1, 1 << 20]) {
			const server = await start("serve", data, "--cache-bytes", String(budget), "--raw-ms", "2000000000000", "--minute-ms", "3000000000000", "--hour-ms", "4000000000000");
			try {
				const at = 1700000000000;
				const body = await answer(server, LEVELS, at, at + 100);
				assert.deepEqual(body.series.flatMap((s) => s.points), [[at, 42]]);
			} finally {
				await stop(server);
			}
		}
	});
}

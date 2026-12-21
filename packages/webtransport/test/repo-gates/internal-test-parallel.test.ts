import { expect, test } from "bun:test";
import {
	ChildProcess,
	type ChildProcessByStdio,
	spawnSync,
} from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { PassThrough } from "node:stream";
import {
	liveness,
	terminateCommandProcessTree,
} from "../../../../scripts/process-tree.ts";
import { runAttempt } from "../../../../scripts/test-attempt.ts";

const runner = resolve(import.meta.dir, "../../../../scripts/test-parallel.ts");
function pool(body: string) {
	const dir = mkdtempSync(join(tmpdir(), "pool-deadline-"));
	try {
		writeFileSync(
			join(dir, "probe.test.ts"),
			`import {test, expect} from "bun:test";
        test("probe",()=>{${body}});`,
		);
		return spawnSync(
			process.execPath,
			[runner, ".", "--workers", "1", "--timeout-ms", "1500"],
			{
				cwd: dir,
				encoding: "utf8",
				timeout: 14000,
				env: {
					...process.env,
					GITHUB_ACTIONS: "true",
					GITHUB_SERVER_URL: "https://github.com",
					GITHUB_REPOSITORY: "fixture/project",
					GITHUB_RUN_ID: "12345",
					GITHUB_SHA: "a".repeat(40),
				},
			},
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
}

test("the pool preserves a successful child test count", () => {
	const result = pool("expect(42).toBe(42);");
	expect(result.status, result.stderr).toBe(0);
	expect(result.stdout).toContain(
		"test-parallel: 1 passed, 0 skipped, 0 todo, 0 failed cases, 0 failed jobs in 1 files",
	);
	expect(result.stderr).not.toContain("test-parallel: timeout");
}, 16000);

test("timeout exposes a running process and remains fatal after a passing retry", () => {
	const result = pool(`
        if (!require("node:fs").existsSync("marker")) {
            require("node:fs").writeFileSync("marker","1");
            console.error("entered blocking fixture");
            Bun.sleepSync(20000);
        }
        expect(true).toBe(true);
    `);
	expect(result.status, result.stderr).toBe(1);
	expect(result.stderr).toMatch(
		/outstanding .*probe\.test\.ts pid=\d+ elapsed=\d+ms exit=pending/,
	);
	expect(result.stdout).toContain("entered blocking fixture");
	expect(result.stdout).toContain("test-parallel: timeout");
	expect(result.stdout).toContain("passed alone, failed in the pool");
	expect(result.stdout.trimEnd().endsWith(", failed")).toBe(true);
}, 16000);

if (process.platform !== "win32")
	test("an exited parent cannot hold the pool hostage through inherited pipes", async () => {
		const result = await runAttempt(
			[
				process.execPath,
				"-e",
				`
        const child = Bun.spawn(["/bin/sleep","20"],{stdout:"inherit",stderr:"inherit"});
        console.log("holder="+child.pid); child.unref();
    `,
			],
			"pipe-owner",
			1500,
			new AbortController(),
		);
		expect(result.code).toBe(1);
		expect(result.output).toContain("timeout pipe-owner");
		expect(result.output).toContain("exit=0 stdout=open stderr=open");
		const pid = Number(/holder=(\d+)/.exec(result.output)?.[1]);
		expect(pid).toBeGreaterThan(0);
		expect(liveness(pid)).toBe(false);
		expect(result.unsafeToContinue).toBe(false);
	}, 10000);

test("missing child executable fails as a spawn error", async () => {
	const result = await runAttempt(
		[join(tmpdir(), "nonexistent-pool-binary-7784")],
		"missing",
		1500,
		new AbortController(),
	);
	expect(result.code).toBe(1);
	expect(result.output).toContain("spawn");
}, 6000);

test("unproven tree cleanup stops further scheduling", async () => {
	const pool = new AbortController();
	const result = await runAttempt(
		[process.execPath, "-e", "Bun.sleepSync(20000)"],
		"cleanup",
		600,
		pool,
		async (...args) => {
			await terminateCommandProcessTree(...args);
			return { kind: "unproven", detail: "fixture cannot establish exit" };
		},
	);
	expect(result.code).toBe(1);
	expect(result.output).toContain("fixture cannot establish exit");
	expect(result.unsafeToContinue).toBe(true);
	expect(pool.signal.aborted).toBe(true);
	const next = await runAttempt(
		[process.execPath, "-e", "process.exit(0)"],
		"next",
		1000,
		pool,
	);
	expect(next.code).toBe(1);
	expect(next.output).toContain("pool stopped");
}, 10000);

test("failure diagnostics retain the most recent output within a fixed budget", async () => {
	const result = await runAttempt(
		[
			process.execPath,
			"-e",
			'console.log("discard-me" + "x".repeat(200000) + "tail-marker");process.exitCode=2',
		],
		"verbose",
		5000,
		new AbortController(),
	);
	expect(result.code).toBe(2);
	expect(result.output.length).toBeLessThanOrEqual(128 * 1024);
	expect(result.output).not.toContain("discard-me");
	expect(result.output).toContain("tail-marker");
}, 10000);

test("every grouped file needs a result even when a nested summary looks successful", () => {
	const dir = mkdtempSync(join(tmpdir(), "pool-completion-"));
	try {
		const run = () =>
			spawnSync(
				process.execPath,
				[
					runner,
					".",
					"--together",
					".",
					"--workers",
					"1",
					"--timeout-ms",
					"3000",
				],
				{ cwd: dir, encoding: "utf8", timeout: 10000 },
			);
		writeFileSync(
			join(dir, "a.test.ts"),
			'import {describe,test} from "bun:test";describe("nested",()=>test("ok",()=>{}));',
		);
		const second = join(dir, "b.test.ts");
		for (const body of [
			"export {};",
			'console.error(" 1 pass\\n 0 fail\\nRan 1 test across 1 file.");process.exit(0)',
		]) {
			writeFileSync(second, body);
			const bad = run();
			expect(bad.status, bad.stderr).toBe(1);
			expect(bad.stdout).toContain(
				"Missing or invalid per-file Bun test results",
			);
		}
		writeFileSync(
			second,
			'import {test} from "bun:test";test.skip("conditional",()=>{});test.todo("pending");',
		);
		const mixed = run();
		expect(mixed.status, mixed.stderr).toBe(0);
		expect(mixed.stdout).toContain(
			"1 passed, 1 skipped, 1 todo, 0 failed cases",
		);
		writeFileSync(
			join(dir, "a.test.ts"),
			'import {test} from "bun:test";test.skip("skipped",()=>{});',
		);
		const unexecuted = run();
		expect(unexecuted.status, unexecuted.stderr).toBe(1);
		expect(unexecuted.stderr).toContain("no tests executed");
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
}, 35000);

for (const last of ["stdout", "stderr", "exit"] as const) {
	test(`successful attempt waits for final ${last}`, async () => {
		const stdout = new PassThrough(),
			stderr = new PassThrough();
		const child = Object.defineProperties(new ChildProcess(), {
			stdout: { value: stdout },
			stderr: { value: stderr },
			stdin: { value: null },
		}) as ChildProcessByStdio<null, PassThrough, PassThrough>;
		const done = runAttempt(
			["fixture"],
			"controlled EOF",
			2000,
			new AbortController(),
			undefined,
			() => child,
		);
		let settled = false;
		void done.then(() => {
			settled = true;
		});
		const events = {
			exit: () => child.emit("exit", 0, null),
			stdout: () => {
				stdout.emit("data", "late-out");
				stdout.emit("end");
			},
			stderr: () => {
				stderr.emit("data", "late-err");
				stderr.emit("end");
			},
		};
		for (const name of ["exit", "stdout", "stderr"] as const) {
			if (name === last) continue;
			events[name]();
			await Promise.resolve();
			expect(settled, `premature completion before ${last}`).toBe(false);
		}
		events[last]();
		expect(await done).toEqual({
			code: 0,
			output: "late-outlate-err",
			unsafeToContinue: false,
		});
	});
}

test("R5E32 cleanup requires proven absence despite errors and wall clock changes", () => {
	const probe = resolve(import.meta.dir, "../../../../scripts/process-tree.ts");
	const result = spawnSync(
		process.execPath,
		[
			"-e",
			`
 import {waitForExit} from ${JSON.stringify(probe.replaceAll("\\", "/"))};
 let code;
 process.kill=()=>{if(code==="live") return true; throw Object.assign(Error("probe"),{code});};
 const original=Date.now;
 let reads=0;
 Date.now=()=>{reads++;return Math.floor(performance.now())+(reads%2);};
 const outcomes=[];
 for(code of ["ESRCH","EPERM","EIO",undefined,"live"]){
 outcomes.push(await waitForExit(123,0));
 }
 code="live";
 const expired=await waitForExit(123,1);
 Date.now=original;
 console.log(JSON.stringify({outcomes,expired,reads}));
 `,
		],
		{ encoding: "utf8", timeout: 5000 },
	);
	expect(result.status, result.stderr).toBe(0);
	const report = JSON.parse(result.stdout);
	expect(report.outcomes[0], "verified ESRCH").toBe(true);
	expect(report.outcomes[1], "permission denial is not absence").toBe(false);
	expect(report.outcomes[2], "failed liveness probe is not absence").toBe(
		false,
	);
	expect(report.outcomes[3], "untyped liveness error is not absence").toBe(
		false,
	);
	expect(report.outcomes[4], "live process remains unresolved").toBe(false);
	expect(report.expired).toBe(false);
	expect(report.reads, "bounded cleanup uses monotonic elapsed time").toBe(0);
});

test("the immediate UDP rebind runs before other pool listeners", () => {
	const dir = mkdtempSync(join(tmpdir(), "pool-rebind-"));
	try {
		const server = join(dir, "packages/webtransport/test/native/server");
		mkdirSync(server, { recursive: true });
		// With one worker lexical order puts the competing listener first
		// unless the runner actually places the rebind in its own phase.
		writeFileSync(
			join(dir, "packages/a.test.ts"),
			`
			import {test, expect} from "bun:test";
			test("listener", () => expect(require("node:fs").readFileSync("order","utf8")).toBe("closed"));
		`,
		);
		writeFileSync(
			join(server, "server-close-socket-release.test.ts"),
			`
			import {test} from "bun:test";
			test("rebind", () => require("node:fs").writeFileSync("order","closed",{flag:"wx"}));
		`,
		);
		const result = spawnSync(
			process.execPath,
			[runner, "packages", "--workers", "1"],
			{
				cwd: dir,
				encoding: "utf8",
				timeout: 14000,
			},
		);
		expect(result.status, result.stdout + result.stderr).toBe(0);
		expect(result.stdout).toContain("test-parallel: 2 passed");
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
}, 16000);

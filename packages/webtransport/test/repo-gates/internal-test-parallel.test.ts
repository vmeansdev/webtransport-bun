import { expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { runAttempt } from "../../../../scripts/test-attempt.ts";
import {
	liveness,
	terminateCommandProcessTree,
} from "../../../../scripts/process-tree.ts";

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
			{ cwd: dir, encoding: "utf8", timeout: 14000 },
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
}

test("a successful child closes both streams and preserves its test count", () => {
	const result = pool("expect(42).toBe(42);");
	expect(result.status, result.stderr).toBe(0);
	expect(result.stdout).toContain("test-parallel: 1 tests in 1 files");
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
	expect(result.stdout).toContain("failed");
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

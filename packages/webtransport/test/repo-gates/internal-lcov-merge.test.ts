import { expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import {
	copyFileSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { mergeLcov } from "../../../../scripts/lcov-merge.ts";

function record(source: string, hits: number, functions: number) {
	return [
		"TN:",
		`SF:${source}`,
		`FNF:${functions}`,
		`FNH:${functions}`,
		`DA:1,${hits}`,
		"LF:1",
		"LH:1",
		"end_of_record",
	].join("\n");
}

test("merges absolute and relative project sources and drops whole external fixture records", () => {
	const root = "/work/checkout";
	const source = "packages/a.ts";
	const reports = [
		[
			record(`${root}/${source}`, 2, 1),
			record("../../tmp/fixture/packages/a.ts", 99, 99),
			record("/work/checkout-copy/packages/a.ts", 99, 99),
			record("C:\\runner\\fixture\\a.ts", 99, 99),
		].join("\n"),
		record("./src/../a.ts", 3, 2),
	];
	expect(mergeLcov(reports, root, `${root}/packages`)).toBe(
		`${record(source, 5, 2)}\n`,
	);
});

test("uses the producer's Windows checkout and emits slash-separated LCOV paths", () => {
	const root = "C:\\work\\checkout";
	const raw = [
		record("C:\\work\\checkout\\packages\\a.ts", 2, 1),
		record("c:/work/checkout/packages/./a.ts", 3, 2),
		record("..\\fixture\\packages\\a.ts", 99, 99),
		record("D:\\fixture\\packages\\a.ts", 99, 99),
		record("\\\\runner\\share\\packages\\a.ts", 99, 99),
	]
		.join("\n")
		.replaceAll("\n", "\r\n");
	expect(mergeLcov([raw], root)).toBe(`${record("packages/a.ts", 5, 2)}\n`);
});

test("a passing retry preserves the failure and only its own coverage", () => {
	const fixture = mkdtempSync(join(tmpdir(), "wt-runner-retry-"));
	try {
		const checkout = join(fixture, "checkout");
		const alias = join(fixture, "linked-checkout");
		mkdirSync(checkout);
		symlinkSync(checkout, alias, "junction");
		const scripts = join(checkout, "scripts");
		mkdirSync(join(scripts, "packaging", "parity-evidence"), {
			recursive: true,
		});
		for (const file of [
			"test-parallel.ts",
			"lcov-merge.ts",
			"packaging/parity-evidence/junit.ts",
			"process-tree.ts",
			"test-attempt.ts",
		]) {
			copyFileSync(
				resolve(import.meta.dir, "../../../../scripts", file),
				join(scripts, file),
			);
		}
		const tests = join(checkout, "tests");
		mkdirSync(tests);
		writeFileSync(join(tests, "first-only.ts"), "export const result = 1;");
		writeFileSync(join(tests, "retry-only.ts"), "export const result = 2;");
		writeFileSync(join(fixture, "outside.ts"), "export const result = 3;");
		writeFileSync(
			join(tests, "retry.test.ts"),
			`
import { expect, test } from "bun:test";
import { existsSync, writeFileSync } from "node:fs";
if (existsSync("attempted")) {
    const { result } = await import("./retry-only.ts");
    const outside = await import("../../outside.ts");
    test("retry", () => expect(result).toBe(2));
    test("second assertion", () => expect(result + 1).toBe(outside.result));
} else {
    writeFileSync("attempted", "1");
    const { result } = await import("./first-only.ts");
    test("first attempt", () => expect(result).toBe(0));
}
`,
		);
		const run = spawnSync(
			process.execPath,
			[
				"scripts/test-parallel.ts",
				"tests",
				"--workers",
				"1",
				"--coverage-dir",
				"coverage",
			],
			{
				cwd: alias,
				encoding: "utf8",
				timeout: 15_000,
			},
		);
		expect(run.status, run.stderr).toBe(1);
		expect(run.stdout).toContain("first attempt");
		expect(run.stdout).toContain("passed alone, failed in the pool");
		expect(run.stdout).toMatch(/coverage: merged 1 reports?\b/);
		expect(run.stdout).toMatch(
			/test-parallel: 0 passed, 0 skipped, 0 todo, 1 failed cases, 1 failed jobs in 1 files?\b/,
		);
		const lcov = readFileSync(join(checkout, "coverage", "lcov.info"), "utf8");
		expect(lcov).toContain("SF:tests/retry-only.ts");
		expect(lcov).not.toContain("first-only.ts");
		expect(lcov).not.toContain("outside.ts");
	} finally {
		rmSync(fixture, { recursive: true, force: true });
	}
});

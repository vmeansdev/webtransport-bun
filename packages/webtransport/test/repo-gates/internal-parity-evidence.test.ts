import { describe, expect, it } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	type Backend,
	type BackendRun,
	backendEvidence,
	MIN_PARITY_SUITES,
	parityEvidence,
	parityTestFiles,
	parseJunit,
	runBackend,
} from "../../../../scripts/parity-evidence.ts";
import {
	JSON_SCHEMAS,
	schemaProblems,
} from "../../../../scripts/release-evidence-content.ts";
import { wasmAvailable } from "../helpers/wasm-availability.js";

const ROOT = join(import.meta.dir, "..", "..", "..", "..");
const SUITES = Array.from(
	{ length: MIN_PARITY_SUITES },
	(_, i) => `packages/webtransport/test/parity-s${i}.test.ts`,
);

type CaseKind = "pass" | "fail" | "skip" | "todo";

function junit(files: Record<string, CaseKind[]>): string {
	const body = Object.entries(files)
		.map(([file, cases]) => {
			const tcs = cases
				.map((kind, i) => {
					const open = `<testcase name="case ${i} &lt;&amp;&gt;" classname="x &amp;gt; y" time="0.0015" file="${file}" line="${i + 3}" assertions="1"`;
					if (kind === "pass") return `${open} />`;
					const inner =
						kind === "fail"
							? `<failure type="AssertionError" />`
							: kind === "todo"
								? `<skipped message="TODO" />`
								: "<skipped />";
					return `${open}>\n${inner}\n</testcase>`;
				})
				.join("\n");
			return `<testsuite name="${file}" file="${file}" tests="${cases.length}" time="0.25" hostname="build-host.example">
<testsuite name="describe [native]" file="${file}" line="2" tests="${cases.length}" hostname="build-host.example">
${tcs}
</testsuite>
</testsuite>`;
		})
		.join("\n");
	return `<?xml version="1.0" encoding="UTF-8"?>\n<testsuites name="bun test">\n${body}\n</testsuites>\n`;
}

function run(
	backend: Backend,
	files: Record<string, CaseKind[]>,
	exitCode = 0,
): BackendRun {
	return {
		backend,
		command: ["bun", "test", "--reporter=junit", ...Object.keys(files)],
		env: {
			WEBTRANSPORT_PARITY_BACKEND: backend,
			WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1",
		},
		exitCode,
		startedAt: "2026-11-19T10:00:00.000Z",
		finishedAt: "2026-11-19T10:00:07.500Z",
		report: junit(files),
	};
}

const allPass = () =>
	Object.fromEntries(SUITES.map((s) => [s, ["pass", "pass"] as CaseKind[]]));

function evidence(
	runs: BackendRun[],
	backends: Backend[] = runs.map((r) => r.backend),
	expectedSuites: string[] = SUITES,
) {
	return parityEvidence({
		backends,
		runs,
		expectedSuites,
		commit: "a".repeat(40),
		ref: "v1.0.0-rc.6",
		generatedAt: "2026-11-19T10:00:08.000Z",
		platform: { os: "linux", arch: "x64", runtime: "bun" },
		bunVersion: "1.3.14",
	});
}

describe("parity evidence", () => {
	it("parses Bun's JUnit report into per-suite, per-test results", () => {
		const [suite] = parseJunit(
			junit({ "a.test.ts": ["pass", "fail", "skip", "todo"] }),
		);
		expect(suite?.file).toBe("a.test.ts");
		expect(suite?.durationMs).toBe(6);
		expect([
			suite?.tests,
			suite?.passed,
			suite?.failed,
			suite?.skipped,
		]).toEqual([4, 1, 1, 2]);
		expect(suite?.cases.map((c) => c.status)).toEqual([
			"passed",
			"failed",
			"skipped",
			"todo",
		]);
		expect(suite?.cases[0]).toEqual({
			describe: ["describe [native]"],
			name: "case 0 <&>",
			status: "passed",
			line: 3,
			durationMs: 1.5,
		});
	});

	it("refuses an unbalanced report", () => {
		expect(() => parseJunit("<testsuites><testsuite file='x'>")).toThrow(
			"unbalanced",
		);
	});

	it("R5E34 rejects unbalanced or conflicting JUnit before parity promotion", () => {
		const healthy = run("native", allPass());
		const xml = healthy.report;
		const file = SUITES[0] as string;
		const valid = backendEvidence(healthy, SUITES);
		expect(valid.passed).toBe(true);
		const reject = (change: string, cause: string, control: string) => {
			expect(change, control).not.toBe(xml);
			const result = backendEvidence({ ...healthy, report: change }, SUITES);
			expect(result.passed, control).toBe(false);
			expect(result.problems[0], control).toContain(
				`report did not parse: junit: ${cause}`,
			);
		};
		reject(
			xml.replace("</testsuites>", ""),
			"unbalanced document",
			"missing root close",
		);
		reject(
			xml.replace(" />", ">"),
			"unbalanced testcase",
			"missing case close",
		);
		reject(
			xml.replace(" />", " /></testcase>"),
			"unbalanced element",
			"surplus case close",
		);
		reject(
			xml.replace(
				"</testsuites>",
				`<testsuite file="${file}" tests="1"><testcase name="duplicate" /></testsuite></testsuites>`,
			),
			"missing or duplicate file",
			"duplicate file report",
		);
		reject(
			xml.replace('tests="2"', 'tests="2" failures="1"'),
			"contradictory failures",
			"reported failure not reflected in cases",
		);
		reject(
			xml.replace('tests="2"', 'tests="3"'),
			"contradictory tests",
			"missing declared test",
		);
		reject(
			xml.replace('tests="2"', 'tests="2" skipped="1"'),
			"contradictory skipped",
			"unreported skipped test",
		);
		reject(
			xml.replace(" />", "><failure/><skipped/></testcase>"),
			"invalid or repeated case outcome",
			"failure hidden by skip",
		);
		reject(
			xml.replace(" />", "><skipped/><error/></testcase>"),
			"invalid or repeated case outcome",
			"duplicate outcome",
		);
		reject(
			xml.replace('tests="2"', 'tests="1" tests="2"'),
			"duplicate attribute",
			"ambiguous count",
		);
		reject(
			xml.replace('tests="2"', 'tests="2" errors="1"'),
			"reported errors",
			"unaccounted suite error",
		);
		reject(
			xml.replace("</testsuites>", "</testsuites><testsuites/>"),
			"duplicate root",
			"second report",
		);
		reject(
			xml.replace("</testsuites>", "<failure/></testsuites>"),
			"invalid or repeated case outcome",
			"failure outside case",
		);
		reject(
			xml.replace("</testsuites>", "</testsuites>extra"),
			"unbalanced document",
			"trailing content",
		);
		reject(
			xml.replace('name="bun test"', 'name="bun test" tests="0"'),
			"contradictory tests",
			"root count",
		);
	});
	it("Bun Actions properties carry metadata only at suite level", () => {
		const metadata =
			'<properties><property name="ci" value="https://github.com/fixture/project/actions/runs/12345" /><property name="commit" value="abc" /></properties>';
		const xml = `<testsuites tests="1"><testsuite file="a.test.ts" tests="1" failures="0" skipped="0">${metadata}<testcase name="ok" /></testsuite></testsuites>`;
		expect(
			parseJunit(xml, true)[0]?.passed,
			"CI metadata preserves case totals",
		).toBe(1);
		expect(() =>
			parseJunit(
				xml
					.replace(metadata, "")
					.replace("<testsuite file", metadata + "<testsuite file"),
				true,
			),
		).toThrow("misplaced properties");
		expect(() =>
			parseJunit(
				xml.replace(metadata, '<property name="ci" value="abc"/>'),
				true,
			),
		).toThrow("invalid property");
		expect(() =>
			parseJunit(
				xml.replace(
					metadata,
					'<properties><property name="ci" value="abc"></property></properties>',
				),
				true,
			),
		).toThrow("invalid property");
		expect(() =>
			parseJunit(xml.replace("</properties>", "<failure/></properties>"), true),
		).toThrow("invalid or repeated case outcome");
		expect(() =>
			parseJunit(xml.replace('tests="1"', 'tests="2"'), true),
		).toThrow("contradictory tests count");
	});

	it("R5E34 pool requires explicit file counts and actual cases", () => {
		const xml =
			'<testsuites><testsuite file="a.test.ts" tests="1" failures="0" skipped="0"><testcase name="case" /></testsuite></testsuites>';
		expect(parseJunit(xml, true)[0]?.passed).toBe(1);
		expect(
			() => parseJunit(xml.replace(' skipped="0"', ""), true),
			"pool missing counts",
		).toThrow("missing file counts");
		expect(
			() => parseJunit(xml.replace('<testcase name="case" />', ""), true),
			"pool missing case",
		).toThrow("contradictory tests");
	});

	it("passes when every backend ran every suite green, and the record satisfies its content schema", () => {
		const native = run("native", allPass());
		native.report = native.report.replace("case 0", "écho 0");
		const ev = evidence([native, run("wasm", allPass())]);
		expect(ev.passed).toBe(true);
		expect(ev.backends.map((b) => [b.backend, b.passed, b.problems])).toEqual([
			["native", true, []],
			["wasm", true, []],
		]);
		expect(ev.backends[0]?.totals).toEqual({
			tests: 2 * MIN_PARITY_SUITES,
			passed: 2 * MIN_PARITY_SUITES,
			failed: 0,
			skipped: 0,
		});
		expect(ev.backends[0]?.reporter, "UTF-8 reporter identity").toEqual({
			format: "junit",
			bytes: Buffer.byteLength(native.report),
			sha256: new Bun.CryptoHasher("sha256")
				.update(native.report)
				.digest("hex"),
		});
		expect(ev.backends[0]?.durationMs).toBe(7500);
		expect(
			schemaProblems(ev, JSON_SCHEMAS["parity-evidence"] as never),
		).toEqual([]);
		// The raw report carries the host name; only its digest is published.
		expect(JSON.stringify(ev)).not.toContain("build-host");
	});

	it("fails a run that reported zero tests", () => {
		const ev = evidence([run("native", {})]);
		expect(ev.passed).toBe(false);
		expect(ev.backends[0]?.problems).toContain("no tests were reported");
	});

	it("fails when a parity suite is missing from the report", () => {
		const files = allPass();
		delete files[SUITES[3] as string];
		const ev = evidence([run("native", files)]);
		expect(ev.passed).toBe(false);
		expect(ev.backends[0]?.problems).toContain(
			`${SUITES[3]}: not in the report`,
		);
	});

	it("fails on a failed test even if the exit code says otherwise", () => {
		const files = allPass();
		files[SUITES[0] as string] = ["pass", "fail"];
		const ev = evidence([run("native", files, 0)]);
		expect(ev.passed).toBe(false);
		expect(ev.backends[0]?.problems).toContain("1 test(s) failed");
	});

	it("fails a suite that only skipped (soft-skipped backend)", () => {
		const files = allPass();
		files[SUITES[1] as string] = ["skip", "todo"];
		const ev = evidence([run("wasm", files)]);
		expect(ev.passed).toBe(false);
		expect(ev.backends[0]?.problems).toContain(`${SUITES[1]}: no passing test`);
	});

	it("fails on a non-zero exit with an otherwise clean report", () => {
		const ev = evidence([run("native", allPass(), 1)]);
		expect(ev.passed).toBe(false);
		expect(ev.backends[0]?.problems).toContain("bun test exited 1");
	});

	it("distinguishes backend identity, counts and exit values", () => {
		const native = run("native", allPass());
		expect(
			evidence([native, native], ["native", "wasm"]).passed,
			"duplicate native cannot stand in for wasm",
		).toBe(false);
		const files = allPass();
		files[SUITES[1] as string] = ["fail", "pass", "fail"];
		const measured = backendEvidence(run("native", files, 17), SUITES);
		expect(measured.problems, "aggregate failure count").toContain(
			"2 test(s) failed",
		);
		expect(measured.problems, "actual process code").toContain(
			"bun test exited 17",
		);
		const eight = SUITES.slice(0, 8);
		expect(
			backendEvidence(
				run(
					"native",
					Object.fromEntries(eight.map((s) => [s, ["pass"] as CaseKind[]])),
				),
				eight,
			).problems,
			"one below discovery floor",
		).toContain("only 8 parity suites in the checkout (expected at least 9)");
	});
	it("fails when a requested backend has no run", () => {
		const ev = evidence([run("native", allPass())], ["native", "wasm"]);
		expect(ev.backends[0]?.passed).toBe(true);
		expect(ev.passed).toBe(false);
	});

	it("fails when the checkout lost parity suites", () => {
		const few = SUITES.slice(0, 2);
		const files = Object.fromEntries(
			few.map((s) => [s, ["pass"] as CaseKind[]]),
		);
		const ev = evidence([run("native", files)], ["native"], few);
		expect(ev.passed).toBe(false);
		expect(ev.backends[0]?.problems.join("\n")).toContain(
			"only 2 parity suites",
		);
	});

	it("finds at least the minimum number of parity suites in the checkout", () => {
		const files = parityTestFiles(ROOT);
		expect(MIN_PARITY_SUITES).toBe(9);
		const dir = "packages/webtransport/test/parity";
		const inventory = readdirSync(join(ROOT, dir))
			.filter((name) => name.startsWith("parity-") && name.endsWith(".test.ts"))
			.map((name) => `${dir}/${name}`)
			.sort();
		expect([...files].sort(), "complete checkout inventory").toEqual(inventory);
		expect(files.length).toBeGreaterThanOrEqual(MIN_PARITY_SUITES);
		for (const file of files)
			expect(file).toMatch(
				/^packages\/webtransport\/test\/parity\/parity-.+\.test\.ts$/,
			);
	});

	it("rejects bad CLI arguments without running anything", () => {
		const cwd = mkdtempSync(join(tmpdir(), "parity-cli-"));
		try {
			for (const [label, args] of [
				[
					"unsupported backend",
					["--backend", "browser", "--out", "result.json"],
				],
				["missing output", ["--backend", "native"]],
				[
					"duplicate backend",
					[
						"--backend",
						"native",
						"--backend",
						"native",
						"--out",
						"result.json",
					],
				],
				["missing backend", ["--out", "result.json"]],
			] as const) {
				const result = spawnSync(
					process.execPath,
					[join(ROOT, "scripts/parity-evidence.ts"), ...args],
					{ cwd, encoding: "utf8", timeout: 30000 },
				);
				expect(result.status, `${label} usage exit`).toBe(2);
				expect(result.stderr, `${label} help`).toContain("usage:");
				expect(
					existsSync(join(cwd, ".release-evidence")),
					`${label} before runner setup`,
				).toBe(false);
				expect(readdirSync(cwd), `${label} creates no output`).toEqual([]);
			}
		} finally {
			rmSync(cwd, { recursive: true, force: true });
		}
	});
});

// `bun run test` runs the parity suites on native only (the backend selector
// defaults to it), so this is the full suite's run of the release job's wasm
// leg: same command, same env, same verdict. Without it the release parity
// runner went red on wasm while the full suite stayed green.
describe.skipIf(!wasmAvailable)("parity runner, wasm backend", () => {
	it("passes every parity suite on wasm", async () => {
		const reportDir = mkdtempSync(join(tmpdir(), "parity-wasm-"));
		try {
			const files = parityTestFiles(ROOT);
			const run = await runBackend("wasm", files, {
				reportDir,
				cwd: ROOT,
				timeoutMs: 150_000,
			});
			const evidence = backendEvidence(run, files);
			expect(evidence.problems).toEqual([]);
			expect(evidence.totals.failed).toBe(0);
			expect(evidence.passed).toBe(true);
		} finally {
			rmSync(reportDir, { recursive: true, force: true });
		}
	}, 180_000);
});

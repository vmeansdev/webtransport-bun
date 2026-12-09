import { createHash } from "node:crypto";
import { parseJunit } from "./junit.ts";
import { MIN_PARITY_SUITES } from "./suites.ts";
import type {
	Backend,
	BackendEvidence,
	BackendRun,
	ParityEvidence,
	ParitySuite,
} from "./types.ts";

// ---------------------------------------------------------------------------
// Evidence

export function backendEvidence(
	run: BackendRun,
	expectedSuites: readonly string[],
): BackendEvidence {
	const problems: string[] = [];
	let suites: ParitySuite[] = [];
	try {
		suites = parseJunit(run.report);
	} catch (error) {
		problems.push(`report did not parse: ${(error as Error).message}`);
	}
	const totals = {
		tests: suites.reduce((n, s) => n + s.tests, 0),
		passed: suites.reduce((n, s) => n + s.passed, 0),
		failed: suites.reduce((n, s) => n + s.failed, 0),
		skipped: suites.reduce((n, s) => n + s.skipped, 0),
	};
	if (run.exitCode !== 0) problems.push(`bun test exited ${run.exitCode}`);
	if (totals.tests === 0) problems.push("no tests were reported");
	if (totals.failed > 0) problems.push(`${totals.failed} test(s) failed`);
	if (expectedSuites.length < MIN_PARITY_SUITES)
		problems.push(
			`only ${expectedSuites.length} parity suites in the checkout (expected at least ${MIN_PARITY_SUITES})`,
		);
	const reported = new Map(suites.map((s) => [s.file, s]));
	for (const expected of expectedSuites) {
		const suite = reported.get(expected);
		if (!suite) problems.push(`${expected}: not in the report`);
		else if (suite.passed === 0) problems.push(`${expected}: no passing test`);
	}
	for (const suite of suites)
		if (!expectedSuites.includes(suite.file))
			problems.push(`${suite.file}: reported but not a parity suite`);
	const report = Buffer.from(run.report);
	return {
		backend: run.backend,
		passed: problems.length === 0,
		problems,
		command: run.command,
		env: run.env,
		exitCode: run.exitCode,
		startedAt: run.startedAt,
		finishedAt: run.finishedAt,
		durationMs: Date.parse(run.finishedAt) - Date.parse(run.startedAt),
		reporter: {
			format: "junit",
			bytes: report.byteLength,
			sha256: createHash("sha256").update(report).digest("hex"),
		},
		totals,
		suites,
	};
}

export function parityEvidence(input: {
	backends: readonly Backend[];
	runs: readonly BackendRun[];
	expectedSuites: readonly string[];
	commit: string;
	ref: string;
	generatedAt: string;
	platform: ParityEvidence["platform"];
	bunVersion: string;
}): ParityEvidence {
	const backends = input.runs.map((run) =>
		backendEvidence(run, input.expectedSuites),
	);
	const ran = new Set(backends.map((b) => b.backend));
	const passed =
		input.backends.length > 0 &&
		input.backends.every((b) => ran.has(b)) &&
		backends.length === input.backends.length &&
		backends.every((b) => b.passed);
	return {
		schemaVersion: 1,
		suite: "parity",
		passed,
		commit: input.commit,
		ref: input.ref,
		generatedAt: input.generatedAt,
		platform: input.platform,
		toolchain: { name: "bun", version: input.bunVersion },
		expectedSuites: [...input.expectedSuites],
		backends,
	};
}

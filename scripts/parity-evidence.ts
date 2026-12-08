#!/usr/bin/env bun
/**
 * Run the W3C facade parity suites against each requested backend and write
 * `parity-evidence.json` from what the runs actually reported.
 *
 *   bun scripts/parity-evidence.ts --backend native [--backend wasm] --out parity-evidence.json
 *
 * Each backend is one `bun test` run over every `parity-*.test.ts` file with
 * the JUnit reporter. The evidence carries the exact command, its exit code,
 * per-suite and per-test results parsed from the report, and the sha256 of the
 * raw report. The report itself is not published: Bun writes the host name
 * into it.
 *
 * `passed` is computed, never stated: a backend passes only when its command
 * exited 0, it reported at least one test, no test failed, and every parity
 * suite in the checkout reported at least one passing test (a suite that only
 * skipped, or that never loaded, fails the run). The file is written either
 * way; the process exits 1 unless the whole record passed.
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { arch, platform } from "node:os";
import { parityEvidence } from "./packaging/parity-evidence/evidence.ts";
import {
	currentRef,
	headCommit,
	REPORT_DIR,
	runBackend,
} from "./packaging/parity-evidence/runner.ts";
import { parityTestFiles } from "./packaging/parity-evidence/suites.ts";
import type { Backend, BackendRun } from "./packaging/parity-evidence/types.ts";

export {
	backendEvidence,
	parityEvidence,
} from "./packaging/parity-evidence/evidence.ts";
export { parseJunit } from "./packaging/parity-evidence/junit.ts";
export { runBackend } from "./packaging/parity-evidence/runner.ts";
export {
	MIN_PARITY_SUITES,
	PARITY_TEST_DIR,
	parityTestFiles,
} from "./packaging/parity-evidence/suites.ts";
export type * from "./packaging/parity-evidence/types.ts";

function usage(): never {
	console.error(
		"usage: bun scripts/parity-evidence.ts --backend <native|wasm> [--backend ...] --out <file>",
	);
	process.exit(2);
}

async function main(argv: string[]): Promise<number> {
	const backends: Backend[] = [];
	let out: string | undefined;
	for (let i = 0; i < argv.length; i += 1) {
		const arg = argv[i];
		const value = argv[i + 1];
		if (arg === "--backend" && (value === "native" || value === "wasm")) {
			if (backends.includes(value)) usage();
			backends.push(value);
			i += 1;
		} else if (arg === "--out" && value) {
			out = value;
			i += 1;
		} else usage();
	}
	if (backends.length === 0 || !out) usage();

	mkdirSync(REPORT_DIR, { recursive: true });
	const expectedSuites = parityTestFiles();
	const runs: BackendRun[] = [];
	for (const backend of backends)
		runs.push(await runBackend(backend, expectedSuites));
	const evidence = parityEvidence({
		backends,
		runs,
		expectedSuites,
		commit: headCommit(),
		ref: currentRef(),
		generatedAt: new Date().toISOString(),
		platform: { os: platform(), arch: arch(), runtime: "bun" },
		bunVersion: Bun.version,
	});
	writeFileSync(out, `${JSON.stringify(evidence, null, 2)}\n`);
	for (const b of evidence.backends) {
		const { tests, passed, failed, skipped } = b.totals;
		console.error(
			`parity-evidence: ${b.backend}: ${b.passed ? "PASS" : "FAIL"} ` +
				`(${b.suites.length} suites, ${tests} tests: ${passed} passed, ${failed} failed, ${skipped} skipped)`,
		);
		for (const problem of b.problems)
			console.error(`parity-evidence: ${b.backend}: ${problem}`);
	}
	console.error(
		`parity-evidence: ${evidence.passed ? "passed" : "FAILED"}; wrote ${out}`,
	);
	return evidence.passed ? 0 : 1;
}

if (import.meta.main) process.exit(await main(Bun.argv.slice(2)));

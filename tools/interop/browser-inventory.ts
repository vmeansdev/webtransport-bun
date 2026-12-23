import { spawnSync } from "node:child_process";
import { basename } from "node:path";
import { browserCases } from "../../scripts/release-evidence/claims/browser-cases.ts";
import { isObject } from "../../scripts/release-evidence/claims/proof-helpers.ts";

// These are the three existing --interop producers. Each installs its own
// locked Playwright first. Other privacy-only consumers need no browser tools.
const reports = new Map([
	["interop-evidence.json", "chromium-native-interop"],
	["interop-evidence-wasm.json", "chromium-wasm-interop"],
	["fault-matrix-report.json", "fault-matrix"],
]);

function discover(config: string): unknown {
	const env = { ...process.env };
	// Discovery must never replace a report from the actual execution.
	for (const name of [
		"INTEROP_EVIDENCE",
		"PLAYWRIGHT_JSON_OUTPUT_NAME",
		"PLAYWRIGHT_JSON_OUTPUT_DIR",
		"PLAYWRIGHT_JSON_OUTPUT_FILE",
	])
		delete env[name];
	const result = spawnSync(
		process.execPath,
		[
			"./node_modules/@playwright/test/cli.js",
			"test",
			"--config",
			config,
			"--list",
			"--reporter=json",
		],
		{
			cwd: import.meta.dir,
			env,
			timeout: 30_000,
			killSignal: "SIGKILL",
			maxBuffer: 4 * 1024 * 1024,
			encoding: "utf8",
		},
	);
	if (result.error || result.status !== 0)
		throw new Error("Playwright discovery failed");
	try {
		return JSON.parse(result.stdout);
	} catch {
		throw new Error("Invalid Playwright discovery JSON");
	}
}

export function checkBrowserInventory(
	path: string,
	list: (config: string) => unknown = discover,
) {
	const id = reports.get(basename(path));
	if (!id) return;
	const lane = browserCases.get(id);
	if (!lane) throw new Error("Missing registered Playwright inventory");
	const report = list(lane.config);
	if (
		!isObject(report) ||
		!Array.isArray(report.errors) ||
		report.errors.length ||
		!isObject(report.config) ||
		!Array.isArray(report.config.projects) ||
		report.config.projects.length !== 1
	)
		throw new Error("Invalid Playwright discovery report");
	const [project] = report.config.projects;
	if (
		!isObject(project) ||
		project.id !== lane.project ||
		project.name !== lane.project
	)
		throw new Error("Unexpected Playwright discovery project");
	const identities = new Map<string, string>();
	const remaining = new Set(lane.cases.map((pair) => JSON.stringify(pair)));
	if (remaining.size !== lane.cases.length)
		throw new Error("Duplicate pinned Playwright case");
	function visit(suites: unknown) {
		if (!Array.isArray(suites))
			throw new Error("Invalid Playwright discovery suites");
		for (const suite of suites) {
			if (!isObject(suite) || !Array.isArray(suite.specs))
				throw new Error("Invalid Playwright discovery suite");
			if (suite.suites !== undefined) visit(suite.suites);
			for (const spec of suite.specs) {
				if (
					!isObject(spec) ||
					spec.ok !== true ||
					!Array.isArray(spec.tests) ||
					spec.tests.length !== 1
				)
					throw new Error("Unexpected Playwright discovery multiplicity");
				const [test] = spec.tests;
				if (
					!isObject(test) ||
					test.projectId !== project.id ||
					test.projectName !== project.name ||
					test.expectedStatus !== "passed" ||
					!Array.isArray(test.results) ||
					test.results.length !== 0
				)
					throw new Error("Unexpected Playwright discovery status or project");
				identities.set(
					JSON.stringify([spec.file, spec.title]),
					JSON.stringify([spec.id, spec.line, spec.column]),
				);
				if (!remaining.delete(JSON.stringify([spec.file, spec.title])))
					throw new Error("Unexpected or duplicate discovered Playwright case");
			}
		}
	}
	visit(report.suites);
	if (remaining.size !== 0)
		throw new Error("Missing discovered Playwright case");
	return { id, identities };
}

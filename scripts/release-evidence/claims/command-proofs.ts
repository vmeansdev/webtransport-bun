import { browserCases, validBrowserConfig } from "./browser-cases.ts";
import {
	isObject,
	parsedJson,
	positiveInt,
	requireProvenance,
} from "./proof-helpers.ts";
import type { ProofContext, ProofSpec } from "./types.ts";

// ---------------------------------------------------------------------------
// validators

import {
	checkMatrix,
	type RecordFile,
	summaryMatches,
} from "./command-matrix.ts";
export function commandRecords(
	ctx: ProofContext,
	spec: Extract<ProofSpec, { kind: "command-records" }>,
	id: string,
): string[] {
	const problems: string[] = [];
	const docs = parsedJson(ctx.members);
	const records = docs.filter(
		(d) => isObject(d.doc) && d.doc.kind === "command",
	) as RecordFile[];
	problems.push(...checkMatrix(id, records, ctx.tag));
	const minRecords = spec.minRecords ?? 1;
	if (records.length < minRecords)
		problems.push(
			`expected at least ${minRecords} command record(s) (scripts/generate-release-evidence.ts), found ${records.length}`,
		);
	for (const { name, doc } of records) {
		if (doc.schemaVersion !== 1)
			problems.push(`${name}: schemaVersion must be 1`);
		if (doc.commit !== ctx.commit)
			problems.push(
				`${name}: records commit ${String(doc.commit)}, not the candidate`,
			);
		if (doc.exitCode !== 0)
			problems.push(`${name}: exitCode ${String(doc.exitCode)}`);
		if (!Array.isArray(doc.command) || doc.command.length === 0)
			problems.push(`${name}: no command`);
	}
	for (const { name, doc } of docs) {
		if (!isObject(doc) || doc.kind !== "summary") continue;
		if (doc.commit !== ctx.commit)
			problems.push(`${name}: summary records another commit`);
		if (!summaryMatches(name, doc.records, records))
			problems.push(`${name}: summary does not match command identities`);
		if (doc.recordCount !== records.length)
			problems.push(
				`${name}: summary recordCount does not match the bundled records`,
			);
	}
	const commands = records.map(({ doc }) => doc.command).filter(Array.isArray);
	for (const expected of spec.requiredCommands ?? []) {
		if (
			!commands.some(
				(argv) =>
					argv.length === expected.length &&
					argv.every((arg, index) => arg === expected[index]),
			)
		)
			problems.push(`no command record runs ${JSON.stringify(expected)}`);
	}
	const joined = commands.map((argv) => argv.join(" "));
	for (const pattern of spec.commandPatterns ?? []) {
		if (!joined.some((command) => command.includes(pattern)))
			problems.push(`no command record runs ${JSON.stringify(pattern)}`);
	}
	for (const os of spec.platforms ?? []) {
		if (!records.some((r) => r.doc.platform?.os === os))
			problems.push(`no command record from platform ${os}`);
	}
	return problems;
}

type Spec = {
	file?: unknown;
	id?: unknown;
	title?: unknown;
	line?: unknown;
	column?: unknown;
	ok?: unknown;
	specs?: unknown;
	suites?: unknown;
	tests?: unknown;
};

function collectSpecs(suites: unknown, into: Spec[]): void {
	if (!Array.isArray(suites)) return;
	for (const suite of suites) {
		if (!isObject(suite)) continue;
		if (Array.isArray(suite.specs))
			for (const spec of suite.specs) if (isObject(spec)) into.push(spec);
		collectSpecs(suite.suites, into);
	}
}

export function playwrightReport(
	ctx: ProofContext,
	spec: Extract<ProofSpec, { kind: "playwright-report" }>,
	claimId: string,
): string[] {
	const reports = parsedJson(ctx.members).filter(
		(d) =>
			isObject(d.doc) && isObject(d.doc.stats) && Array.isArray(d.doc.suites),
	);
	if (reports.length === 0)
		return ["no Playwright JSON report (config/suites/stats)"];
	return [
		...requireProvenance(ctx, "a Playwright report"),
		...browserExecutionProblems(claimId, reports, spec.minExpected),
	];
}

// Used at upload with a fresh --list inventory and at promotion with the
// reviewed registry. Only promotion has the Actions provenance envelope.
export function browserExecutionProblems(
	claimId: string,
	reports: { name: string; doc: unknown }[],
	minExpected = 1,
	discovered?: ReadonlyMap<string, string>,
): string[] {
	const problems: string[] = [];
	const lane = browserCases.get(claimId);
	if (!lane || reports.length !== 1)
		return ["expected exactly one registered browser report"];
	const remaining = new Set(lane.cases.map((item) => JSON.stringify(item)));
	for (const { name, doc } of reports) {
		if (!isObject(doc) || !isObject(doc.stats) || !Array.isArray(doc.suites))
			return ["missing Playwright execution report"];
		const report = doc;
		if (!validBrowserConfig(claimId, report.config))
			problems.push(`${name}: incorrect browser or server configuration`);
		const stats = report.stats as Record<string, unknown>;

		if (
			!positiveInt(stats.expected) ||
			(stats.expected as number) < minExpected
		)
			problems.push(`${name}: stats.expected must be at least ${minExpected}`);
		if (stats.unexpected !== 0)
			problems.push(`${name}: stats.unexpected is not 0`);
		if (stats.flaky !== 0) problems.push(`${name}: stats.flaky is not 0`);
		if (!Array.isArray(report.errors) || report.errors.length > 0)
			problems.push(`${name}: reporter recorded errors`);
		const specs: Spec[] = [];
		collectSpecs(report.suites, specs);
		if (specs.length === 0) problems.push(`${name}: no test specs`);
		const identities = new Set<string>();
		let passed = 0,
			skipped = 0;
		for (const spec of specs) {
			if (
				typeof spec.id !== "string" ||
				!spec.id ||
				!Array.isArray(spec.tests) ||
				!spec.tests.length
			) {
				problems.push(`${name}: missing Playwright spec identity or tests`);
				continue;
			}
			for (const test of spec.tests) {
				if (
					!isObject(test) ||
					!Array.isArray(test.results) ||
					test.results.length !== 1 ||
					!isObject(test.results[0])
				) {
					problems.push(`${name}: missing or retried Playwright execution`);
					continue;
				}
				const identity = JSON.stringify([spec.id, test.projectId]);
				if (identities.has(identity))
					problems.push(`${name}: duplicate Playwright execution`);
				identities.add(identity);
				const result = test.results[0];
				if (
					discovered &&
					discovered.get(JSON.stringify([spec.file, spec.title])) !==
						JSON.stringify([spec.id, spec.line, spec.column])
				)
					problems.push(
						`${name}: execution does not match discovered Playwright identity`,
					);
				if (
					!Number.isSafeInteger(result.workerIndex) ||
					(result.workerIndex as number) < 0 ||
					!Number.isSafeInteger(result.parallelIndex) ||
					(result.parallelIndex as number) < 0 ||
					typeof result.duration !== "number" ||
					!Number.isFinite(result.duration) ||
					result.duration < 0
				)
					problems.push(`${name}: invalid Playwright worker or duration`);
				if (
					test.projectId !== lane.project ||
					test.projectName !== lane.project ||
					!remaining.delete(JSON.stringify([spec.file, spec.title]))
				)
					problems.push(`${name}: unexpected browser case or project`);
				if (
					result.error !== undefined ||
					result.errorLocation !== undefined ||
					result.retry !== 0 ||
					!Array.isArray(result.errors) ||
					result.errors.length !== 0
				)
					problems.push(`${name}: contradictory browser result`);
				if (
					test.status === "skipped" &&
					test.expectedStatus === "skipped" &&
					result.status === "skipped" &&
					spec.title === "getStats returns connection stats when available" &&
					[test.annotations, result.annotations].every(
						(entries) =>
							Array.isArray(entries) &&
							entries.length === 1 &&
							isObject(entries[0]) &&
							entries[0].type === "skip" &&
							entries[0].description ===
								"Browser does not implement WebTransport.getStats",
					)
				) {
					skipped++;
					continue;
				}
				if (
					[test.annotations, result.annotations].some(
						(entries) =>
							!Array.isArray(entries) ||
							entries.some(
								(entry) =>
									isObject(entry) &&
									["skip", "fixme", "fail"].includes(String(entry.type)),
							),
					) ||
					test.status !== "expected" ||
					test.expectedStatus !== "passed" ||
					result.status !== "passed"
				) {
					problems.push(`${name}: required Playwright case did not pass`);
					continue;
				}
				passed++;
			}
		}
		if (remaining.size) problems.push(`${name}: incomplete browser suite`);
		if (stats.expected !== passed || stats.skipped !== skipped)
			problems.push(`${name}: Playwright totals disagree with executions`);
		if (specs.some((s) => s.ok !== true))
			problems.push(`${name}: a spec is not ok`);
	}
	return problems;
}

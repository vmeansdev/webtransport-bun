import { isDeepStrictEqual } from "node:util";
import { RELEASE_FAULT_PROFILES } from "../../../tools/interop/udp-fault-proxy.ts";
import {
	browserCases,
	consistentPackets,
	validBrowserConfig,
} from "./browser-cases.ts";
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
	const problems = requireProvenance(ctx, "a Playwright report");
	const lane = browserCases.get(claimId);
	if (!lane || reports.length !== 1)
		return ["expected exactly one registered browser report"];
	const remaining = new Set(lane.cases.map((item) => JSON.stringify(item)));
	for (const { name, doc } of reports) {
		const report = doc as Record<string, unknown>;
		if (!validBrowserConfig(claimId, report.config))
			problems.push(`${name}: incorrect browser or server configuration`);
		const stats = report.stats as Record<string, unknown>;
		const minExpected = spec.minExpected ?? 1;
		if (
			!positiveInt(stats.expected) ||
			(stats.expected as number) < minExpected
		)
			problems.push(`${name}: stats.expected must be at least ${minExpected}`);
		if (stats.unexpected !== 0)
			problems.push(`${name}: stats.unexpected is not 0`);
		if (stats.flaky !== 0) problems.push(`${name}: stats.flaky is not 0`);
		if (Array.isArray(report.errors) && report.errors.length > 0)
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
					spec.title === "getStats returns connection stats when available"
				) {
					skipped++;
					continue;
				}
				if (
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

/**
 * The seeded UDP fault matrix (tools/interop/tests/fault-matrix.spec.ts):
 * its own evidence record must show every registered profile ran, recovered
 * (the bidi payload round-tripped) and actually injected its fault, bound to
 * the candidate; the run's Playwright report must show the case passed.
 */
export function faultMatrix(
	ctx: ProofContext,
	spec: Extract<ProofSpec, { kind: "fault-matrix" }>,
): string[] {
	const docs = parsedJson(ctx.members);
	const records = docs.filter(
		(d) =>
			isObject(d.doc) &&
			Array.isArray((d.doc as Record<string, unknown>).scenarios),
	);
	if (records.length !== 1)
		return ["expected exactly one fault-matrix evidence record"];
	const report = playwrightReport(
		{ ...ctx, members: ctx.members.filter((m) => m.name !== records[0]?.name) },
		{ kind: "playwright-report", minExpected: 1, files: [] },
		"fault-matrix",
	);
	const problems = report.map((problem) => `report: ${problem}`);
	const record = records[0]?.doc as Record<string, unknown>;
	if (record.schemaVersion !== 1)
		problems.push("unexpected fault matrix schema");
	if (record.error !== undefined)
		problems.push("passed fault matrix records an error");
	const timestamp = (value: unknown) => {
		if (typeof value !== "string") return Number.NaN;
		const ms = Date.parse(value);
		return Number.isFinite(ms) && new Date(ms).toISOString() === value
			? ms
			: Number.NaN;
	};
	const interval = timestamp(record.finishedAt) - timestamp(record.startedAt);
	if (!Number.isFinite(interval) || interval <= 0)
		problems.push("fault matrix missing a valid completion interval");
	let elapsed = 0;
	if (record.status !== "passed")
		problems.push("fault matrix status is not passed");
	if (record.sourceCommit !== ctx.commit)
		problems.push("fault matrix sourceCommit is not the candidate");
	const scenarios = record.scenarios as unknown[];
	if (!scenarios.every(isObject))
		return [...problems, "fault matrix contains a malformed scenario"];
	const names = scenarios.map((s) =>
		isObject(s.profile) ? s.profile.name : undefined,
	);
	if (JSON.stringify(names) !== JSON.stringify(spec.profiles))
		problems.push(
			`fault matrix scenarios are not exactly ${spec.profiles.join(", ")}`,
		);
	for (const scenario of scenarios) {
		// Evidence must never select the counters used to validate itself.
		const submitted = scenario.profile;
		const name =
			isObject(submitted) && typeof submitted.name === "string"
				? submitted.name
				: "unknown";
		const profile = RELEASE_FAULT_PROFILES.find((p) => p.name === name);
		if (!profile || !isDeepStrictEqual(submitted, profile))
			problems.push(
				`${name}: fault profile does not match the registered configuration`,
			);
		if (!profile) continue;
		const duration = scenario.durationMs;
		if (
			typeof duration !== "number" ||
			!Number.isSafeInteger(duration) ||
			duration <= 0
		)
			problems.push(`${name}: invalid scenario duration`);
		else {
			elapsed += duration;
			if (
				profile.blackHole &&
				duration < profile.blackHole.startMs + profile.blackHole.durationMs
			)
				problems.push(`${name}: scenario stopped before black-hole recovery`);
		}
		const stats = isObject(scenario.stats) ? scenario.stats : {};
		if (!consistentPackets(profile, stats))
			problems.push(`${name}: inconsistent packet accounting`);
		if (scenario.payload !== `fault-matrix-${name}`)
			problems.push(`${name}: payload did not round-trip`);
		const injected = (key: string) => positiveInt(stats[key]);
		if (profile.lossRate && !injected("dropped"))
			problems.push(`${name}: no loss injected`);
		if (profile.duplicateRate && !injected("duplicated"))
			problems.push(`${name}: no duplication injected`);
		if (profile.reorderRate && !injected("reordered"))
			problems.push(`${name}: no reordering injected`);
		if ((profile.delayMs || profile.jitterMs) && !injected("delayed"))
			problems.push(`${name}: no delay injected`);
		if (profile.burstLoss && !injected("burstDropped"))
			problems.push(`${name}: no burst loss injected`);
		if (profile.blackHole && !injected("blackHoled"))
			problems.push(`${name}: no black hole injected`);
		if (!injected("forwarded")) problems.push(`${name}: nothing was forwarded`);
	}
	if (elapsed > interval)
		problems.push("fault matrix scenarios exceed the reported interval");
	return problems;
}

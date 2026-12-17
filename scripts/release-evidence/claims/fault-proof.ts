import { isDeepStrictEqual } from "node:util";
import { RELEASE_FAULT_PROFILES } from "../../../tools/interop/udp-fault-proxy.ts";
import { consistentPackets } from "./browser-cases.ts";
import { playwrightReport } from "./command-proofs.ts";
import { isObject, parsedJson, positiveInt } from "./proof-helpers.ts";
import type { ProofContext, ProofSpec } from "./types.ts";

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

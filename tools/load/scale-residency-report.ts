import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { partition, residencyGrowth } from "./linux-residency.ts";
import {
	type Campaign,
	freezeLimits,
	type Limits,
	profile,
	recoveryWithinBudget,
	withinLimits,
	workloadFailures,
} from "./scale-residency.ts";

function topology(a: Campaign) {
	return JSON.stringify([
		a.config.clientLaunches?.[0]?.urlHost,
		[...a.summary.sourceIdentityProof.identities].sort(),
	]);
}

// A shadow report can invalidate a proposed calibration. It never grants
// release credit, even when the supplied campaigns are internally consistent.
export function assess(a: Campaign, first: Campaign = a, limits?: Limits) {
	const s = a.summary,
		m = s.memory,
		start = first.summary.memory;
	const cold = start.coldStart.linuxRollup,
		ready = start.serviceReady.linuxRollup;
	const post = m.postClose.linuxRollup;
	const previous = partition(start.postClose.linuxRollup),
		current = partition(post);
	const failures = workloadFailures(a);
	if (
		first !== a &&
		(topology(a) !== topology(first) ||
			a.source.sha !== first.source.sha ||
			a.residencyHost?.pid !== first.residencyHost?.pid ||
			!(
				Number(m.coldStart.linuxRollup?.atMs) >
				Number(start.postClose.linuxRollup?.atMs)
			))
	)
		failures.push("continuity");
	if (!previous || !current || current.charged * 100 > previous.charged * 105)
		failures.push("accumulation");
	if (!recoveryWithinBudget(ready, post)) failures.push("fixed recovery");
	if (limits && !withinLimits(cold, post, limits)) failures.push("components");
	return {
		profile,
		sha: a.source.sha,
		pid: a.residencyHost?.pid,
		legacyReview: s.reviewRequired,
		legacyFailures: s.failures,
		failures,
		fixedGrowthKiB: residencyGrowth(cold, post),
		fixedReadyKiB: partition(ready)?.charged,
		postKiB: current?.charged,
		peakMiB: s.peakRssMb,
		eligibleForPromotion: false as const,
	};
}

export function proposal(campaigns: Campaign[]) {
	const reports = campaigns.map((a) => assess(a));
	if (
		reports.length !== 3 ||
		new Set(campaigns.map(topology)).size !== 1 ||
		reports.some((r) => r.failures.length || !r.fixedGrowthKiB) ||
		new Set(reports.map((r) => r.sha)).size !== 1 ||
		new Set(reports.map((r) => r.pid)).size !== 3
	)
		throw new Error(
			"three independent passing campaigns on one revision required",
		);
	return freezeLimits(
		reports.map((r) => {
			if (!r.fixedGrowthKiB) throw new Error("missing rollup");
			return r.fixedGrowthKiB;
		}),
	);
}

if (import.meta.main) {
	const [mode, ...paths] = Bun.argv.slice(2);
	if ((mode !== "fresh" && mode !== "cycles") || paths.length !== 3)
		throw new Error("expected fresh|cycles and three ordered artifacts");
	const data = paths.map((p) => readFileSync(p));
	const campaigns = data.map((d) => JSON.parse(d.toString()) as Campaign);
	const reports = data.map((bytes, i) => ({
		sha256: createHash("sha256").update(bytes).digest("hex"),
		...assess(
			campaigns[i] as Campaign,
			mode === "cycles" ? campaigns[0] : undefined,
		),
	}));
	let proposedKiB: Limits | null = null;
	const errors: string[] = [];
	if (mode === "fresh") {
		try {
			proposedKiB = proposal(campaigns);
		} catch (e) {
			errors.push(String(e));
		}
	} else
		for (let i = 1; i < campaigns.length; i++) {
			const before = campaigns[i - 1]?.summary.memory.postClose.linuxRollup;
			const after = campaigns[i]?.summary.memory.coldStart.linuxRollup;
			if (!before || !after || before.atMs >= after.atMs)
				errors.push("cycles out of order");
		}
	console.log(
		JSON.stringify(
			{
				mode,
				reports,
				proposedKiB,
				errors,
				requiresIndependentObservation: true,
			},
			null,
			2,
		),
	);
	if (errors.length || reports.some((r) => r.failures.length))
		process.exitCode = 1;
}

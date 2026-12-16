import type { HistogramSnapshot } from "../../packages/webtransport/src/shared/metrics-types.ts";

export function latencyEvidence(snapshot?: HistogramSnapshot | null) {
	if (!snapshot) return { status: "absent" } as const;
	const { le, cumulativeCount, count, sumSecs } = snapshot;
	if (
		!Number.isSafeInteger(count) ||
		count < 0 ||
		!Number.isFinite(sumSecs) ||
		sumSecs < 0 ||
		!Array.isArray(le) ||
		!Array.isArray(cumulativeCount) ||
		!le.length ||
		le.length !== cumulativeCount.length
	)
		return { status: "invalid" } as const;
	let bound = 0,
		previous = 0;
	for (let i = 0; i < le.length; i++) {
		const edge = le[i],
			n = cumulativeCount[i];
		if (
			edge === undefined ||
			!Number.isFinite(edge) ||
			edge <= bound ||
			n === undefined ||
			!Number.isSafeInteger(n) ||
			n < previous ||
			n > count
		)
			return { status: "invalid" } as const;
		bound = edge;
		previous = n;
	}
	if (count === 0)
		return { status: sumSecs === 0 ? "empty" : "invalid", count } as const;
	// Integer ranks avoid rounding a percentile down or interpolating a pass.
	function upper(perThousand: number) {
		const rank = Number((BigInt(count) * BigInt(perThousand) + 999n) / 1000n);
		const edge = le[cumulativeCount.findIndex((n) => n >= rank)];
		return edge === undefined ? null : edge * 1000;
	}
	const p99Ms = upper(990);
	return {
		status: p99Ms === null ? "overflow" : "observed",
		count,
		overflow: count - previous,
		p50Ms: upper(500),
		p95Ms: upper(950),
		p99Ms,
		p999Ms: upper(999),
	} as const;
}

export function portLatency(
	ports: number[],
	snapshots: (HistogramSnapshot | null | undefined)[],
) {
	if (
		ports.length === 0 ||
		ports.length !== snapshots.length ||
		new Set(ports).size !== ports.length
	)
		throw new Error("expected one histogram per distinct server port");
	const evidence = ports.map((port, i) => ({
		port,
		...latencyEvidence(snapshots[i]),
	}));
	let worst: number | null = 0;
	for (const entry of evidence) {
		if (entry.status !== "observed" || entry.p99Ms === null) {
			worst = null;
			break;
		}
		worst = Math.max(worst, entry.p99Ms);
	}
	return { evidence, worst };
}

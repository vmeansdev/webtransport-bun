import type { HistogramSnapshot } from "../../packages/webtransport/src/shared/metrics-types.ts";

// Native exports u128 nanoseconds as f64, then divides by 1e9. The
// inverse multiplication can round the other way. Fall back to the
// monotone forward conversion when the nearest integer misses.
function nativeSumExists(seconds: number) {
	const nearest = Math.round(seconds * 1e9);
	if (nearest / 1e9 === seconds) return true;
	let low = 0n,
		high = (1n << 128n) - 1n;
	while (low <= high) {
		const mid = (low + high) >> 1n;
		const exported = Number(mid) / 1e9;
		if (exported === seconds) return true;
		if (exported < seconds) low = mid + 1n;
		else high = mid - 1n;
	}
	return false;
}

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
	let minNs = 0n,
		maxNs = 0n,
		lastNs = 0n;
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
		const ns = Math.round(edge * 1e9);
		if (!Number.isSafeInteger(ns) || ns / 1e9 !== edge)
			return { status: "invalid" } as const;
		const population = BigInt(n - previous);
		minNs += population * (i === 0 ? 0n : lastNs + 1n);
		lastNs = BigInt(ns);
		maxNs += population * lastNs;
		bound = edge;
		previous = n;
	}
	if (count === 0)
		return { status: sumSecs === 0 ? "empty" : "invalid", count } as const;
	// Durations are integer nanoseconds. Compare in the same float conversion
	// order as the native exporter. Overflow observations exceed the last edge.
	minNs += BigInt(count - previous) * (lastNs + 1n);
	maxNs += BigInt(count - previous) * ((1n << 64n) - 1n);

	if (
		(sumSecs > 0 && !nativeSumExists(sumSecs)) ||
		sumSecs < Number(minNs) / 1e9 ||
		sumSecs > Number(maxNs) / 1e9
	)
		return { status: "invalid" } as const;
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

import { expect, test } from "bun:test";
import { evaluateTrendAndRecovery, type Sample } from "./soak-addon.ts";
import { type Observation, observeCampaign } from "./soak-sampler.ts";

const abort = (reason: string): never => {
	throw new Error(reason);
};
function row(seconds: number, committedMb = 80): Sample {
	return {
		ts_ms: seconds * 1000,
		phase: "baseline",
		rss: 80,
		heapUsedMb: 5,
		fd: 3,
		sockets: 1,
		sessions: 0,
		streams: 0,
		sessionTasks: 0,
		streamTasks: 0,
		queued: 0,
		committedMb,
	};
}
const late = {
	name: "cert-rotation",
	startedAtMs: 405000,
	endedAtMs: 450000,
	pass: true,
	notes: [],
};
const scheduled = Array.from({ length: 16 }, (_, i) => row(30 * i));

test("an overload-only timeline cannot represent late rotation or recovery", () => {
	const truncated = evaluateTrendAndRecovery(
		scheduled.slice(0, 7),
		[late],
		1e6,
	);
	expect(truncated.failures).toContain(
		"phase cert-rotation missing observation",
	);
	expect(truncated.failures).toContain(
		"phase cert-rotation missing recovery observation",
	);
	const noRecovery = evaluateTrendAndRecovery(
		[...scheduled, { ...row(455), observation: "drain" }],
		[late],
		1e6,
	);
	expect(noRecovery.failures).toEqual([
		"phase cert-rotation missing recovery observation",
	]);
	const complete = evaluateTrendAndRecovery(
		[...scheduled, { ...row(455), observation: "recovery" }],
		[late],
		1e6,
	);
	expect(complete.failures).toEqual([]);
	expect(complete.phaseMedians["cert-rotation"]?.count).toBe(2);
	expect(complete.phaseMedians["cert-rotation:recovery"]?.count).toBe(1);
});

test("boundary observations cannot hide sustained drift and shutdown peaks still fail", () => {
	const growing = scheduled.map((r, i) =>
		i >= 13 ? { ...r, committedMb: 120 } : r,
	);
	const drained = Array.from({ length: 10 }, (_, i) => ({
		...row(451 + i, 30),
		observation: "drain" as const,
	}));
	const drift = evaluateTrendAndRecovery([...growing, ...drained], [], 1e6);
	expect(drift.failures).toContainEqual(
		expect.stringContaining("committed memory drift"),
	);
	for (const observation of ["boundary", "drain"] as const) {
		const peak = evaluateTrendAndRecovery(
			[...scheduled, { ...row(455), observation, rss: 1e9 }],
			[],
			1e6,
		);
		expect(peak.failures).toContainEqual(
			expect.stringContaining("peak charged memory"),
		);
	}
});

test("phase failure awaits serialized observations and stops new captures", async () => {
	const seen: Observation[] = [];
	let active = 0,
		peak = 0;
	let after: (kind: Observation) => Promise<void> = () => Promise.resolve();
	const task = observeCampaign(
		30000,
		2000,
		async (kind) => {
			peak = Math.max(peak, ++active);
			await Promise.resolve();
			seen.push(kind);
			active--;
		},
		async (capture) => {
			after = capture;
			await Promise.all([capture("boundary"), capture("recovery")]);
			void capture("drain");
			throw new Error("phase refused");
		},
		abort,
	);
	await expect(task).rejects.toThrow("phase refused");
	expect(seen).toEqual(["periodic", "boundary", "recovery", "drain"]);
	expect(peak).toBe(1);
	await expect(after("boundary")).rejects.toThrow("sampler stopped");
});

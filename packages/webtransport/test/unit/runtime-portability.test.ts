import { afterEach, describe, expect, it } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
	createMonotonicDeadline,
	sleep,
	withDeadline,
} from "../../src/shared/deadline.js";

describe("runtime-portable deadline helpers", () => {
	const srcRoot = fileURLToPath(new URL("../../src/", import.meta.url));
	const originalSetTimeout = globalThis.setTimeout;
	const originalClearTimeout = globalThis.clearTimeout;

	const pendingTimers = new Set<ReturnType<typeof setTimeout>>();
	const clearedTimers = new Set<ReturnType<typeof setTimeout>>();
	// Only clears of timers the spy created count: leftovers from earlier
	// suites in the same process also call clearTimeout while a spy is live.
	const spiedTimers = new Set<ReturnType<typeof setTimeout>>();

	function listSourceFiles(dir: string): string[] {
		return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
			const path = `${dir}${entry.name}`;
			if (entry.isDirectory()) {
				return listSourceFiles(`${path}/`);
			}
			return entry.isFile() && path.endsWith(".ts") ? [path] : [];
		});
	}

	afterEach(() => {
		for (const timer of pendingTimers) {
			originalClearTimeout(timer);
		}
		pendingTimers.clear();
		clearedTimers.clear();
		spiedTimers.clear();
		globalThis.setTimeout = originalSetTimeout;
		globalThis.clearTimeout = originalClearTimeout;
	});

	// These helpers schedule synchronously. Restore setTimeout before the first
	// await so unrelated jobs cannot add to this test's timer inventory.
	function trackTimers<T>(start: () => T): T {
		globalThis.setTimeout = ((
			handler: Parameters<typeof setTimeout>[0],
			timeout?: number,
		) => {
			const timer = originalSetTimeout(() => {
				pendingTimers.delete(timer);
				if (typeof handler === "function") {
					handler();
				}
			}, timeout);
			pendingTimers.add(timer);
			spiedTimers.add(timer);
			return timer;
		}) as typeof setTimeout;

		globalThis.clearTimeout = ((timer: ReturnType<typeof setTimeout>) => {
			if (spiedTimers.has(timer)) clearedTimers.add(timer);
			pendingTimers.delete(timer);
			return originalClearTimeout(timer);
		}) as typeof clearTimeout;
		try {
			return start();
		} finally {
			globalThis.setTimeout = originalSetTimeout;
		}
	}

	it("sleep rejects when aborted and clears its timer", async () => {
		const controller = new AbortController();
		const sleepPromise = trackTimers(() => sleep(1_000, controller.signal));

		const reason = new Error("stop");
		controller.abort(reason);

		await expect(sleepPromise).rejects.toBe(reason);
		expect(clearedTimers.size).toBe(1);
		expect(pendingTimers.size).toBe(0);
	});

	it("withDeadline returns early results and clears its timeout", async () => {
		const ready = trackTimers(() =>
			withDeadline(Promise.resolve("ready"), 1_000, {
				timeoutMessage: "timed out",
			}),
		);
		// A separate job starting and clearing a timer cannot change our counts.
		const unrelated = setTimeout(() => {}, 1_000);
		clearTimeout(unrelated);
		const result = await ready;

		expect(result).toBe("ready");
		expect(clearedTimers.size).toBe(1);
		expect(pendingTimers.size).toBe(0);
	});

	it("withDeadline rejects on timeout and clears its timeout", async () => {
		await expect(
			trackTimers(() =>
				withDeadline(new Promise<never>(() => {}), 1, {
					timeoutMessage: "timed out",
				}),
			),
		).rejects.toMatchObject({
			code: "E_BACKPRESSURE_TIMEOUT",
			message: "timed out",
		});
		expect(clearedTimers.size).toBe(1);
		expect(pendingTimers.size).toBe(0);
	});

	it("withDeadline rejects on abort and clears its timeout", async () => {
		const controller = new AbortController();
		const pending = new Promise<never>(() => {});
		const deadlinePromise = trackTimers(() =>
			withDeadline(pending, 1_000, {
				signal: controller.signal,
				timeoutMessage: "timed out",
			}),
		);

		const reason = new Error("abort requested");
		controller.abort(reason);

		await expect(deadlinePromise).rejects.toBe(reason);
		expect(clearedTimers.size).toBe(1);
		expect(pendingTimers.size).toBe(0);
	});

	it("monotonic deadlines ignore wall-clock jumps", () => {
		let monotonicNow = 1_000;
		const deadline = createMonotonicDeadline(100, () => monotonicNow);

		const originalDateNow = Date.now;
		Date.now = () => Number.MAX_SAFE_INTEGER;
		try {
			monotonicNow += 25;
			expect(deadline.remainingMs()).toBe(75);
			expect(deadline.expired()).toBe(false);

			monotonicNow += 75;
			expect(deadline.remainingMs()).toBe(0);
			expect(deadline.expired()).toBe(true);
			monotonicNow += 1;
			expect(deadline.remainingMs()).toBe(0);
		} finally {
			Date.now = originalDateNow;
		}
	});

	it("source policy keeps production src free of Bun.sleep", () => {
		const offenders = listSourceFiles(srcRoot).filter((path) =>
			readFileSync(path, "utf8").includes("Bun.sleep"),
		);

		expect(offenders).toEqual([]);
	});

	for (const pre of [true, false]) {
		it(`observes late rejection when abort is ${pre ? "already set" : "delivered during wait"}`, async () => {
			const controller = new AbortController();
			const reason = new Error("stop");
			if (pre) controller.abort(reason);
			let fail!: (e: Error) => void;
			const input = new Promise<never>((_, reject) => {
				fail = reject;
			});
			const result = trackTimers(() =>
				withDeadline(input, 1000, { signal: controller.signal }),
			);
			if (!pre) controller.abort(reason);
			await expect(result).rejects.toBe(reason);
			expect(pendingTimers.size).toBe(0);
			expect(clearedTimers.size).toBe(pre ? 0 : 1);
			fail(new Error("late input"));
			await Bun.sleep(1);
		});
	}

	it("pre-aborted sleep preserves the reason without scheduling", async () => {
		const controller = new AbortController();
		const reason = new Error("stop");
		controller.abort(reason);
		await expect(trackTimers(() => sleep(500, controller.signal))).rejects.toBe(
			reason,
		);
		expect(pendingTimers.size).toBe(0);
		expect(clearedTimers.size).toBe(0);
	});
	it("timeouts preserve an explicit reason and otherwise describe the clamped delay", async () => {
		const reason = new Error("expired");
		const pending = new Promise<never>(() => {});
		await expect(
			trackTimers(() => withDeadline(pending, 0, { timeoutReason: reason })),
		).rejects.toBe(reason);
		await expect(
			trackTimers(() => withDeadline(pending, -10)),
		).rejects.toMatchObject({
			code: "E_BACKPRESSURE_TIMEOUT",
			message: "E_BACKPRESSURE_TIMEOUT: operation timed out after 1ms",
		});
		expect(pendingTimers.size).toBe(0);
		expect(clearedTimers.size).toBe(2);
	});
});

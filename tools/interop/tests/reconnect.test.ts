import { expect, test } from "bun:test";
import { promiseWithTimeout } from "../browser-helpers.js";
import {
	closeReconnect,
	cycleReclaimed,
	observedClose,
	reclaimed,
	reconnectCycles,
} from "../reconnect.js";

test("reconnect issues the tagged close and requires its fulfilled outcome", async () => {
	const outcome = { closeCode: 0, reason: "cycle" };
	const calls: unknown[] = [];
	await closeReconnect(
		{
			close: (info) => {
				calls.push(info);
			},
			closed: Promise.resolve(outcome),
		},
		"cycle",
		100,
		promiseWithTimeout,
	);
	expect(calls).toEqual([outcome]);
	for (const bad of [
		{ ...outcome, closeCode: 1 },
		{ ...outcome, reason: "other" },
		{},
	]) {
		await expect(
			closeReconnect(
				{ close() {}, closed: Promise.resolve(bad) },
				"cycle",
				100,
				promiseWithTimeout,
			),
		).rejects.toThrow("unexpected reconnect close outcome");
	}
});

test("reconnect cannot count a pending close as success", async () => {
	const peer = { close() {}, closed: new Promise<never>(() => {}) };
	await expect(
		closeReconnect(peer, "cycle", 10, promiseWithTimeout),
	).rejects.toThrow("timeout after 10ms: reconnect closed");
});

test("reconnect preserves a rejected close", async () => {
	const peer = {
		close() {},
		closed: Promise.reject(new Error("peer refused")),
	};
	await expect(
		closeReconnect(peer, "cycle", 100, promiseWithTimeout),
	).rejects.toThrow("peer refused");
});

test("reconnect reclamation requires exactly one matching event per cycle and no remaining owners", () => {
	const reasons = Array.from({ length: 8 }, (_, i) => `cycle-${i}`);
	const closeEvents = reasons.map((reason) => ({ reason, code: 0 }));
	const complete = {
		closeEvents,
		sessionsActive: 0,
		sessionTasksActive: 0,
		streamTasksActive: 0,
	};
	const unrelated = { reason: "unrelated", code: 1 };
	expect(
		reclaimed(
			{ ...complete, closeEvents: [unrelated, ...closeEvents] },
			reasons,
		),
	).toBe(true);
	expect(
		reclaimed(
			{ ...complete, closeEvents: [unrelated, ...closeEvents.slice(1)] },
			reasons,
		),
	).toBe(false);
	expect(
		reclaimed(
			{
				...complete,
				closeEvents: [{ reason: "cycle-0", code: 1 }, ...closeEvents.slice(1)],
			},
			reasons,
		),
	).toBe(false);
	expect(
		reclaimed(
			{ ...complete, closeEvents: [...closeEvents, ...closeEvents] },
			reasons,
		),
	).toBe(false);
	expect(reclaimed(complete, reasons.slice(1))).toBe(false);
	expect(reclaimed(complete, Array(8).fill("cycle-0"))).toBe(false);
	expect(reclaimed({ ...complete, sessionsActive: 1 }, reasons)).toBe(false);
	expect(reclaimed({ ...complete, sessionTasksActive: 1 }, reasons)).toBe(
		false,
	);
	expect(reclaimed({ ...complete, streamTasksActive: 1 }, reasons)).toBe(false);
});

test("reconnect waits for each tagged release before starting the next attempt", async () => {
	const trace: string[] = [];
	const release = Promise.withResolvers<void>();
	const waiting = Promise.withResolvers<void>();
	const cycles = reconnectCycles(
		["first", "second"],
		async (reason) => {
			trace.push(`closed ${reason}`);
		},
		async (reason) => {
			trace.push(`waiting ${reason}`);
			if (reason === "first") {
				waiting.resolve();
				await promiseWithTimeout(release.promise, 1000, "test release");
			}
			trace.push(`released ${reason}`);
		},
	);
	try {
		await promiseWithTimeout(waiting.promise, 1000, "first release requested");
		expect(trace).toEqual(["closed first", "waiting first"]);
	} finally {
		release.resolve();
	}
	expect(await promiseWithTimeout(cycles, 1000, "both attempts")).toBe(2);
	expect(trace).toEqual([
		"closed first",
		"waiting first",
		"released first",
		"closed second",
		"waiting second",
		"released second",
	]);
});

test("reconnect stops immediately when server reclamation fails", async () => {
	const attempts: string[] = [];
	await expect(
		reconnectCycles(
			["held", "unexpected"],
			async (reason) => {
				attempts.push(reason);
			},
			async () => {
				throw new Error("session retained");
			},
		),
	).rejects.toThrow("session retained");
	expect(attempts).toEqual(["held"]);
});

test("reconnect cannot reuse an earlier release or a live server snapshot", () => {
	const snapshot = {
		closeEvents: [{ reason: "first", code: 0 }],
		sessionsActive: 0,
		sessionTasksActive: 0,
		streamTasksActive: 0,
	};
	expect(cycleReclaimed(snapshot, "first")).toBe(true);
	expect(cycleReclaimed(snapshot, "second")).toBe(false);
	expect(cycleReclaimed({ ...snapshot, sessionsActive: 1 }, "first")).toBe(
		false,
	);
	expect(cycleReclaimed({ ...snapshot, sessionTasksActive: 1 }, "first")).toBe(
		false,
	);
	expect(cycleReclaimed({ ...snapshot, streamTasksActive: 1 }, "first")).toBe(
		false,
	);
});

test("A07 server event evidence never fabricates a clean close", () => {
	expect(observedClose({ code: 0, reason: "tag" })).toEqual({
		code: 0,
		reason: "tag",
	});
	expect(observedClose({ code: 0xffffffff, reason: "" }).code).toBe(0xffffffff);
	expect(
		() => observedClose({ reason: "tag" }),
		"A07 missing close code",
	).toThrow("invalid server close evidence");
	expect(
		() => observedClose({ code: 0, reason: ["tag"] as unknown as string }),
		"A07 reason remains typed",
	).toThrow("invalid server close evidence");
	for (const code of [null, false, "0", -1, 0x100000000, 0.5, NaN]) {
		expect(() =>
			observedClose({ code: code as number, reason: "tag" }),
		).toThrow("invalid server close evidence");
	}
});

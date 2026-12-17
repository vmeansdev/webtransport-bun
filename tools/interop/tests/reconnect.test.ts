import { expect, test } from "bun:test";
import { promiseWithTimeout } from "../browser-helpers.js";
import { closeReconnect, reclaimed } from "../reconnect.js";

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

import { expect, jest, test } from "bun:test";
import { blockAll } from "../helpers/blocked-writers.js";

test("a write that resumes during another writer's quiet interval is replaced", async () => {
	jest.useFakeTimers();
	const a = Promise.withResolvers<void>();
	const b = Promise.withResolvers<void>();
	const nextA = Promise.withResolvers<void>();
	const nextB = Promise.withResolvers<void>();
	let writesA = 0;
	let writesB = 0;
	try {
		const group = blockAll([
			{ name: "a", write: () => (++writesA === 1 ? a : nextA).promise },
			{ name: "b", write: () => (++writesB === 1 ? b : nextB).promise },
		]);
		jest.advanceTimersByTime(300);
		b.resolve();
		await Promise.resolve();
		jest.advanceTimersByTime(800);
		a.resolve();
		await Promise.resolve();
		jest.advanceTimersByTime(1000);
		const pending = await group;
		expect(pending[0]).toBe(nextA.promise);
		expect(pending[1]).toBe(nextB.promise);
		nextA.resolve();
		nextB.resolve();
		await Promise.resolve();
		expect([writesA, writesB]).toEqual([2, 2]);
	} finally {
		jest.useRealTimers();
		for (const write of [a, b, nextA, nextB]) write.resolve();
	}
});

test("setup fails on empty input or any writer error", async () => {
	await expect(blockAll([])).rejects.toThrow("no writers");
	const failure = new Error("writer failed");
	const waiting = Promise.withResolvers<void>();
	try {
		for (const write of [
			() => Promise.reject(failure),
			() => {
				throw failure;
			},
		]) {
			await expect(
				blockAll([
					{ name: "waiting", write: () => waiting.promise },
					{ name: "broken", write },
				]),
			).rejects.toBe(failure);
		}
	} finally {
		waiting.resolve();
	}
});

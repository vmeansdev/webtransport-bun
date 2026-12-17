import { describe, expect, test } from "bun:test";
import {
	EXAMPLE_MAX_STREAM_BODY_BYTES,
	readLimitedChunks,
} from "./stream-limit.js";

function sourceFrom(chunks: Uint8Array[], fail = false) {
	let index = 0;
	let returned = 0;
	const source = {
		[Symbol.asyncIterator]() {
			return {
				next: async () => {
					const value = chunks[index++];
					return value
						? { done: false as const, value }
						: { done: true as const, value: undefined };
				},
				return: async () => {
					returned++;
					if (fail) throw Error("cancel failed");
					return { done: true as const, value: undefined };
				},
			};
		},
		calls: () => ({ reads: index, cancellations: returned }),
	};
	return source;
}

describe("example stream body limits", () => {
	const limit = 256 * 1024;

	test("accepts exactly 256 KiB without cancelling", async () => {
		expect(EXAMPLE_MAX_STREAM_BODY_BYTES).toBe(limit);
		const first = new Uint8Array(limit - 1);
		first[0] = 7;
		const last = Uint8Array.of(9);
		const source = sourceFrom([first.slice(), last.slice()]);
		const chunks = await readLimitedChunks(source);
		expect(chunks).toEqual([first, last]);
		expect(source.calls()).toEqual({ reads: 3, cancellations: 0 });
	});

	test("cancels a cumulative body one byte over 256 KiB", async () => {
		const source = sourceFrom([
			new Uint8Array(limit),
			Uint8Array.of(1),
			Uint8Array.of(99),
		]);
		const pending = readLimitedChunks(source);
		await expect(pending).rejects.toBeInstanceOf(RangeError);
		await expect(pending).rejects.toThrow(
			/^stream body exceeds the 262144-byte example limit$/,
		);
		expect(source.calls(), "no read after overflow").toEqual({
			reads: 2,
			cancellations: 1,
		});
	});

	test("accepts equality at a one-byte explicit limit", async () => {
		const source = sourceFrom([Uint8Array.of(7)]);
		expect(await readLimitedChunks(source, 1), "one byte fits").toEqual([
			Uint8Array.of(7),
		]);
		expect(source.calls()).toEqual({ reads: 2, cancellations: 0 });
	}, 2000);
	test("honors a smaller explicit limit even on the first chunk", async () => {
		const source = sourceFrom([Uint8Array.of(1, 2), Uint8Array.of(99)]);
		const pending = readLimitedChunks(source, 1);
		await expect(pending, "explicit overflow type").rejects.toBeInstanceOf(
			RangeError,
		);
		await expect(pending).rejects.toThrow(
			/^stream body exceeds the 1-byte example limit$/,
		);
		expect(source.calls(), "stop at the first overflowing chunk").toEqual({
			reads: 1,
			cancellations: 1,
		});
	}, 2000);
	test("a failed cancellation preserves the overflow error", async () => {
		const source = sourceFrom([Uint8Array.of(1, 2)], true);
		const pending = readLimitedChunks(source, 1);
		await expect(pending).rejects.toBeInstanceOf(RangeError);
		await expect(pending).rejects.toThrow(
			/^stream body exceeds the 1-byte example limit$/,
		);
		expect(source.calls()).toEqual({ reads: 1, cancellations: 1 });
	}, 2000);
});

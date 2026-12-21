import { expect, test } from "bun:test";
import { SinkReader } from "../../src/sink-reader.js";
import { nextWithTimeout } from "../helpers/harness.js";

// Independently publish RFC_STREAM_SINK §4 records. No background producer.
function fixture(flags: number) {
	const sab = new SharedArrayBuffer(192 + 1024);
	const words = new Int32Array(sab);
	const view = new DataView(sab);
	words.set([0x5754534b, 1, 1024, flags, 192]);
	const reader = new SinkReader(
		{
			version: 1,
			dataCapacity: 1024,
			flags,
			clock: "monotonic",
			monotonicAnchorUs: 0,
			wallAnchorUs: 0,
			framing: null,
		},
		sab,
	);
	function publish(kind: number, aux = 0) {
		const tail = Atomics.load(words, 16);
		const base = 192 + tail;
		view.setUint32(base, 32, true);
		view.setUint8(base + 4, kind);
		view.setUint32(base + 28, aux, true);
		Atomics.store(words, 16, tail + 32);
	}
	return { reader, words, publish };
}

test("a drop gap reports the count and loans exactly one record until the next call", () => {
	const { reader, words, publish } = fixture(2);
	publish(7, 19);
	publish(3);
	const gap = reader.next(0);
	expect([gap?.type, gap?.count, gap?.code, reader.state, words[32]]).toEqual([
		"drops",
		19,
		undefined,
		"active",
		0,
	]);
	const eof = reader.next(0);
	expect([eof?.type, eof?.count, words[32]]).toEqual(["eof", undefined, 32]);
	expect(reader.next(0)).toBeNull();
	expect(reader.state).toBe("ended");
	expect(words[32]).toBe(64);
});

for (const flags of [0, 8]) {
	test(`blocking reader respects deadline and doorbell policy, flags=${flags}`, () => {
		const { reader, words, publish } = fixture(flags);
		publish(1);
		expect(reader.next(0)?.type).toBe("data");
		const original = Atomics.wait;
		const calls: unknown[] = [];
		try {
			Atomics.wait = (array, index, value, timeout) => {
				if (calls.length) throw new Error("unexpected second park");
				calls.push([array.buffer === words.buffer, index, value, timeout]);
				publish(3);
				return "not-equal";
			};
			expect(reader.next(0)).toBeNull();
			expect(calls).toHaveLength(0);
			expect(reader.next(5000)?.type).toBe("eof");
			expect(calls, "sync compares current cursor").toEqual([
				[true, 16, 32, flags ? 1000 : 0.5],
			]);
		} finally {
			Atomics.wait = original;
		}
	});

	for (const deferred of [false, true])
		test(`async reader drains a ${deferred ? "deferred" : "racing"} wake, flags=${flags}`, async () => {
			const { reader, words, publish } = fixture(flags);
			publish(1);
			expect(reader.next(0)?.type).toBe("data");
			const original = Atomics.waitAsync;
			const calls: unknown[] = [];
			try {
				Atomics.waitAsync = (array, index, value, timeout) => {
					if (calls.length) throw new Error("unexpected second park");
					calls.push([array.buffer === words.buffer, index, value, timeout]);
					if (deferred)
						return {
							async: true,
							value: Promise.resolve().then(() => {
								publish(3);
								return "ok" as const;
							}),
						};
					publish(3);
					return { async: false, value: "not-equal" };
				};
				const it = reader[Symbol.asyncIterator]();
				const result = await nextWithTimeout(it, 1000, "reader EOF");
				expect(result.done).toBe(false);
				expect(result.value?.type).toBe("eof");
				expect(calls, "async compares current cursor").toEqual([
					[true, 16, 32, flags ? 1000 : 0.5],
				]);
				expect(
					(await nextWithTimeout(it, 1000, "terminal reclamation")).done,
				).toBe(true);
				expect(words[32]).toBe(64);
			} finally {
				Atomics.waitAsync = original;
			}
		});
}

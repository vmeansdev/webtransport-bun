import { expect, test } from "bun:test";
import type { DatagramSource } from "../../src/native/datagrams/datagrams.js";
import { nextWithTimeout, withTimeout } from "../helpers/harness.js";
import { nativeFailure } from "../helpers/native-failure.js";

// Load a distinct instance synchronously. No other task can observe these
// temporary settings and no shared counter needs resetting after the test.

function fresh<T>(path: string, settings: Record<string, string>): T {
	const previous = Object.keys(settings).map(
		(key) => [key, process.env[key]] as const,
	);
	try {
		Object.assign(process.env, settings);
		return require(`${path}?diagnostics-${crypto.randomUUID()}`) as T;
	} finally {
		for (const [key, value] of previous) {
			if (value === undefined) delete process.env[key];
			else process.env[key] = value;
		}
	}
}
function datagrams(enabled = true) {
	return fresh<typeof import("../../src/native/datagrams/datagrams.js")>(
		"../../src/native/datagrams/datagrams.ts",
		{ WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS: enabled ? "1" : "0" },
	);
}
const read = (iter: AsyncGenerator<Uint8Array, void, undefined>) =>
	nextWithTimeout(iter, 1000, "diagnostic datagram");
const unexpected = async (): Promise<never> => {
	throw new Error("unexpected legacy read");
};
test("batch counters separate yielded and abandoned items and include EOF attempts", async () => {
	const api = datagrams();
	expect(api.datagramBatchDiagnosticsEnabled).toBe(true);
	const batch = [Uint8Array.of(1), Uint8Array.of(2), Uint8Array.of(3)];
	const batches = [batch, batch.slice(1), null];
	const source = {
		readDatagram: unexpected,
		readDatagramBatch: async (n: number) => {
			expect(n).toBe(3);
			return batches.shift() ?? null;
		},
	};
	const open = () =>
		api.createIncomingDatagramIterator(
			source,
			() => false,
			3,
			(e) => e,
		);
	const first = open();
	try {
		expect((await read(first)).value).toEqual(Uint8Array.of(1));
	} finally {
		await withTimeout(first.return(), 1000, "abandon batch");
	}
	expect(api.datagramBatchDiagnosticsSnapshot()).toEqual({
		legacyReadCalls: 0,
		batchReadCalls: 1,
		materializedItems: 3,
		yieldedItems: 1,
		abandonedItems: 2,
		maxBatchSize: 3,
		meanBatchSize: 3,
	});
	const next = open();
	expect((await read(next)).value).toEqual(Uint8Array.of(2));
	expect((await read(next)).value).toEqual(Uint8Array.of(3));
	// Inspect before EOF so the number of attempts differs from items yielded.
	expect(api.datagramBatchDiagnosticsSnapshot()).toMatchObject({
		batchReadCalls: 2,
		yieldedItems: 3,
		meanBatchSize: 5 / 2,
	});
	expect((await read(next)).done).toBe(true);
	expect(api.datagramBatchDiagnosticsSnapshot()).toEqual({
		legacyReadCalls: 0,
		batchReadCalls: 3,
		materializedItems: 5,
		yieldedItems: 3,
		abandonedItems: 2,
		maxBatchSize: 3,
		meanBatchSize: 5 / 3,
	});
});
for (const enabled of [false, true])
	test(`legacy EOF and error mapping with diagnostics ${enabled}`, async () => {
		const api = datagrams(enabled);
		expect(api.datagramBatchDiagnosticsEnabled).toBe(enabled);
		const mapped = new Error("mapped");
		const open = (source: DatagramSource, size = 0) =>
			api.createIncomingDatagramIterator(
				source,
				() => false,
				size,
				() => mapped,
			);
		const incoming = [Uint8Array.of(9)];
		const iter = open({ readDatagram: async () => incoming.shift() ?? null });
		expect((await read(iter)).value).toEqual(Uint8Array.of(9));
		expect((await read(iter)).done).toBe(true);
		expect(api.datagramBatchDiagnosticsSnapshot()).toEqual({
			legacyReadCalls: enabled ? 2 : 0,
			batchReadCalls: 0,
			materializedItems: enabled ? 1 : 0,
			yieldedItems: enabled ? 1 : 0,
			abandonedItems: 0,
			maxBatchSize: 0,
			meanBatchSize: 0,
		});
		for (const size of [0, 3]) {
			const closed = async (): Promise<never> => {
				throw nativeFailure("E_SESSION_CLOSED: closed");
			};
			expect(
				(
					await read(
						open({ readDatagram: closed, readDatagramBatch: closed }, size),
					)
				).done,
			).toBe(true);
			await expect(
				read(
					open(
						{ readDatagram: unexpected, readDatagramBatch: unexpected },
						size,
					),
				),
			).rejects.toBe(mapped);
		}
		await expect(
			read(open({ readDatagram: unexpected }, 3)),
		).rejects.toMatchObject({ code: "E_INTERNAL" });
	});
test("stream counters exclude EOF and errors from mean bytes and reset every field", async () => {
	const api = fresh<
		typeof import("../../src/native/recv/stream-chunk-batch.js")
	>("../../src/native/recv/stream-chunk-batch.ts", {
		WEBTRANSPORT_STREAM_BATCH_BYTES: "64",
		WEBTRANSPORT_STREAM_BATCH_DIAGNOSTICS: "1",
	});
	const initial = api.streamBatchDiagnosticsSnapshot();
	expect(initial).toEqual({
		dataCrossings: 0,
		terminalCrossings: 0,
		batchedCrossings: 0,
		bytes: 0,
		meanBytesPerCrossing: 0,
		maxBatchBytes: 0,
		elapsedMs: 0,
		crossingsPerSecond: 0,
	});
	for (const value of [
		new Uint8Array(8),
		null,
		nativeFailure("E_STREAM_RESET"),
	]) {
		const result = await api.readStreamChunk({
			read: unexpected,
			readBatch: async (size) => {
				expect(size).toBe(64);
				return value;
			},
		});
		expect(result).toBe(value);
	}
	await api.readStreamChunk({ read: async () => new Uint8Array(2) });
	// Separate the first crossing and the snapshot by a measurable interval.
	await Bun.sleep(5);
	const { elapsedMs, crossingsPerSecond, ...counts } =
		api.streamBatchDiagnosticsSnapshot();
	expect(counts).toEqual({
		dataCrossings: 2,
		terminalCrossings: 2,
		batchedCrossings: 3,
		bytes: 10,
		meanBytesPerCrossing: 5,
		maxBatchBytes: 8,
	});
	expect(elapsedMs).toBeGreaterThan(0);
	expect(crossingsPerSecond).toBe(4000 / elapsedMs);
	const beforeReset = performance.now();
	api.resetStreamBatchDiagnostics();
	const reset = api.streamBatchDiagnosticsSnapshot();
	expect(reset.elapsedMs).toBeGreaterThanOrEqual(0);
	expect(reset.elapsedMs).toBeLessThanOrEqual(performance.now() - beforeReset);
	expect(reset).toEqual({ ...initial, elapsedMs: reset.elapsedMs });
});

for (const enabled of [false, true])
	test(`legacy iteration stops between items on local close, diagnostics ${enabled}`, async () => {
		const api = datagrams(enabled);
		let closed = false;
		let calls = 0;
		const iterator = api.createIncomingDatagramIterator(
			{
				readDatagram: async () => {
					calls++;
					return Uint8Array.of(42);
				},
			},
			() => closed,
			0,
			(error) => error,
		);
		expect(await read(iterator)).toEqual({
			done: false,
			value: Uint8Array.of(42),
		});
		closed = true;
		expect((await read(iterator)).done).toBe(true);
		expect(calls).toBe(1);
		expect(api.datagramBatchDiagnosticsSnapshot().legacyReadCalls).toBe(
			enabled ? 1 : 0,
		);
	});

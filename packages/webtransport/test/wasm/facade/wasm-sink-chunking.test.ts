/**
 * The wasm read sink must survive any chunk size the engine delivers: data
 * that buffered behind a pause arrives as one event as large as the stream
 * budget, far above a small ring's per-record cap (G1).
 */

import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { connectWasm, createWasmServer } from "../../../src/wasm/api.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import type {
	StreamSinkHandle,
	StreamSinkOptions,
} from "../../../src/sink/sink.js";
import { SinkReader, type SinkRecord } from "../../../src/sink-reader.js";
import {
	openWasmReadSink,
	type WasmSinkStream,
} from "../../../src/sink/wasm-sink.js";
import { WasmWebTransport } from "../../../src/wasm/facade/wasm-webtransport.js";
import { nextWithTimeout, readWithTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const RING_64K = 64 * 1024;
const TOTAL = 200 * 1024;
const OVERALL_DEADLINE_MS = 15_000;

const unhandled: unknown[] = [];
const onUnhandled = (reason: unknown): void => {
	unhandled.push(reason);
};
beforeEach(() => {
	unhandled.length = 0;
	process.on("unhandledRejection", onUnhandled);
});
afterEach(() => {
	process.off("unhandledRejection", onUnhandled);
});

function counterBytes(len: number): Uint8Array {
	const out = new Uint8Array(len);
	for (let i = 0; i < len; i++) out[i] = i % 251;
	return out;
}

function readerFor(handle: StreamSinkHandle): SinkReader {
	return new SinkReader(handle.descriptor, handle.buffer, { copy: true });
}

/** Drain the ring through its async iterator; every wait is bounded. */
async function collect(
	reader: SinkReader,
	perRecordSleepMs: number,
	deadlineMs = OVERALL_DEADLINE_MS,
): Promise<{ records: SinkRecord[]; ended: boolean }> {
	const records: SinkRecord[] = [];
	const iterator = reader[Symbol.asyncIterator]();
	const deadline = Date.now() + deadlineMs;
	while (Date.now() < deadline) {
		let step: IteratorResult<SinkRecord>;
		try {
			step = await nextWithTimeout(
				iterator,
				Math.max(1, deadline - Date.now()),
				"sink record",
			);
		} catch {
			return { records, ended: false };
		}
		if (step.done) return { records, ended: true };
		records.push(step.value);
		if (perRecordSleepMs > 0) await Bun.sleep(perRecordSleepMs);
	}
	return { records, ended: false };
}

function concatData(records: SinkRecord[]): Uint8Array {
	const parts = records
		.filter((r) => r.type === "data" || r.type === "message")
		.map((r) => r.payload);
	const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
	let at = 0;
	for (const p of parts) {
		out.set(p, at);
		at += p.length;
	}
	return out;
}

async function withPair<T>(
	body: (ctx: {
		sendUni(payload: Uint8Array): Promise<void>;
		nextIncoming(): Promise<ReadableStream<Uint8Array>>;
	}) => Promise<T>,
): Promise<T> {
	const serverUdp = await BunUdpTransport.bind("127.0.0.1", 0);
	const port = serverUdp.localPort as number;
	let serverFacade: WasmWebTransport | null = null;
	const server = createWasmServer(
		wasm,
		serverUdp,
		(session) => {
			serverFacade = new WasmWebTransport(session);
		},
		`127.0.0.1:${port}`,
		"127.0.0.1:0",
	);
	const clientUdp = await BunUdpTransport.connect("127.0.0.1", port);
	const { session, manager } = await connectWasm(
		wasm,
		clientUdp,
		"localhost",
		"127.0.0.1:0",
		`127.0.0.1:${port}`,
	);
	try {
		const facadeDeadline = Date.now() + 5000;
		while (!serverFacade && Date.now() < facadeDeadline) await Bun.sleep(5);
		if (!serverFacade) throw new Error("server session never arrived");
		const incoming = (
			serverFacade as WasmWebTransport
		).incomingUnidirectionalStreams.getReader();
		return await body({
			async sendUni(payload) {
				const stream = session.createUnidirectionalStream();
				await stream.writeAll(payload);
				stream.finish();
			},
			async nextIncoming() {
				const got = await readWithTimeout(incoming, 5000, "incoming stream");
				if (got.done) throw new Error("no incoming stream");
				return got.value;
			},
		});
	} finally {
		manager.close();
		server.close();
		clientUdp.close();
		serverUdp.close();
	}
}

type SinkReadable = {
	openReadSink(opts?: StreamSinkOptions): StreamSinkHandle;
};

describe("wasm sink chunking (G1)", () => {
	test.skipIf(!wasmAvailable)(
		"slow consumer on a 64 KiB ring receives every byte in order",
		async () => {
			await withPair(async ({ sendUni, nextIncoming }) => {
				const payload = counterBytes(TOTAL);
				const pending = sendUni(payload);
				const readable = await nextIncoming();
				const handle = (readable as unknown as SinkReadable).openReadSink({
					ringBytes: RING_64K,
				});
				const { records, ended } = await collect(readerFor(handle), 20);
				await pending;
				expect(ended).toBe(true);
				expect(records.at(-1)?.type).toBe("eof");
				expect(concatData(records)).toEqual(payload);
			});
			expect(unhandled).toEqual([]);
		},
		30_000,
	);

	test.skipIf(!wasmAvailable)(
		"late openReadSink (300 ms after arrival) delivers every byte in order",
		async () => {
			await withPair(async ({ sendUni, nextIncoming }) => {
				const payload = counterBytes(TOTAL);
				const pending = sendUni(payload);
				const readable = await nextIncoming();
				await Bun.sleep(300);
				const handle = (readable as unknown as SinkReadable).openReadSink({
					ringBytes: RING_64K,
				});
				const { records, ended } = await collect(readerFor(handle), 0);
				await pending;
				expect(ended).toBe(true);
				expect(records.at(-1)?.type).toBe("eof");
				expect(concatData(records)).toEqual(payload);
			});
			expect(unhandled).toEqual([]);
		},
		30_000,
	);

	test.skipIf(!wasmAvailable)(
		"fast eager consumer control still delivers every byte",
		async () => {
			await withPair(async ({ sendUni, nextIncoming }) => {
				const payload = counterBytes(TOTAL);
				const pending = sendUni(payload);
				const readable = await nextIncoming();
				const handle = (readable as unknown as SinkReadable).openReadSink({
					ringBytes: 1 << 20,
				});
				const { records, ended } = await collect(readerFor(handle), 0);
				await pending;
				expect(ended).toBe(true);
				expect(records.at(-1)?.type).toBe("eof");
				expect(concatData(records)).toEqual(payload);
			});
			expect(unhandled).toEqual([]);
		},
		30_000,
	);
});

class StubStream implements WasmSinkStream {
	stopped: number | null = null;
	onData(): void {}
	onReset(): void {}
	onSessionEnded(): void {}
	pause(): void {}
	resume(): void {}
	stop(code: number): void {
		this.stopped = code;
	}
}

describe("wasm sink framing against the ring cap (G1)", () => {
	const framing = (maxFrameBytes: number) => ({
		headerBytes: 4,
		lengthOffset: 0,
		lengthWidth: 4 as const,
		maxFrameBytes,
	});

	test("maxFrameBytes above the per-record cap is rejected at open", () => {
		expect(() =>
			openWasmReadSink(new StubStream(), {
				ringBytes: RING_64K,
				framing: framing(20_000),
			}),
		).toThrow(
			/E_SINK_BAD_OPTIONS: maxFrameBytes 20000 exceeds the 16352 byte cap/,
		);
	});

	test("maxFrameBytes at the cap is accepted and frames at the cap are cut", async () => {
		const stream = new StubStream();
		let deliver: (data: Uint8Array, fin: boolean) => void = () => {};
		stream.onData = ((cb: typeof deliver) => {
			deliver = cb;
		}) as never;
		const handle = openWasmReadSink(stream, {
			ringBytes: RING_64K,
			framing: framing(16_352),
		});
		const frame = new Uint8Array(16_352);
		for (let i = 4; i < frame.length; i++) frame[i] = i % 251;
		new DataView(frame.buffer).setUint32(0, frame.length, true);
		deliver(frame, true);
		const { records, ended } = await collect(readerFor(handle), 0, 3000);
		expect(ended).toBe(true);
		expect(records.map((r) => r.type)).toEqual(["message", "eof"]);
		expect(records[0]?.payload).toEqual(frame);
	});

	test.skipIf(!wasmAvailable)(
		"a rejected oversized framing leaves the readable open for a valid retry",
		async () => {
			await withPair(async ({ sendUni, nextIncoming }) => {
				const frame = new Uint8Array(1000);
				for (let i = 4; i < frame.length; i++) frame[i] = i % 251;
				new DataView(frame.buffer).setUint32(0, frame.length, true);
				const pending = sendUni(frame);
				const readable = await nextIncoming();
				const sinkReadable = readable as unknown as SinkReadable;
				expect(() =>
					sinkReadable.openReadSink({
						ringBytes: RING_64K,
						framing: framing(20_000),
					}),
				).toThrow(/E_SINK_BAD_OPTIONS/);
				const handle = sinkReadable.openReadSink({
					ringBytes: RING_64K,
					framing: framing(16_352),
				});
				const { records, ended } = await collect(readerFor(handle), 0, 5000);
				await pending;
				expect(ended).toBe(true);
				expect(records.map((r) => r.type)).toEqual(["message", "eof"]);
				expect(records[0]?.payload).toEqual(frame);
			});
		},
		15_000,
	);
});

describe("wasm sink internal faults (G1)", () => {
	test("a throw while processing a chunk ends the sink with a terminal error", async () => {
		const stream = new StubStream();
		const poisoned = {
			get data(): Uint8Array {
				throw new Error("boom");
			},
			fin: false,
		};
		const handle = openWasmReadSink(stream, { ringBytes: RING_64K }, [
			poisoned as never,
		]);
		const { records, ended } = await collect(readerFor(handle), 0, 3000);
		expect(ended).toBe(true);
		const last = records.at(-1);
		expect(last?.type).toBe("error");
		expect(last?.code).toBe("E_SINK_INTERNAL");
		expect(stream.stopped).toBe(0);
		expect(handle.stats().state).toBe("error");
		await Bun.sleep(20);
		expect(unhandled).toEqual([]);
	});
});

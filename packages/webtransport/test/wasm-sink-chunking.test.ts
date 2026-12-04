/**
 * The wasm read sink must survive any chunk size the engine delivers: data
 * that buffered behind a pause arrives as one event as large as the stream
 * budget, far above a small ring's per-record cap (G1).
 */

import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { connectWasm, createWasmServer } from "../src/backend.js";
import { BunUdpTransport } from "../src/bun-udp.js";
import type { StreamSinkHandle, StreamSinkOptions } from "../src/sink.js";
import { SinkReader, type SinkRecord } from "../src/sink-reader.js";
import { WasmWebTransport } from "../src/wasm-webtransport.js";
import { loadWasmModule, wasmAvailable } from "./helpers/wasm-availability.js";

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

/** Poll the ring without blocking; every wait is bounded by `deadlineMs`. */
async function collect(
	reader: SinkReader,
	perRecordSleepMs: number,
	deadlineMs = OVERALL_DEADLINE_MS,
): Promise<{ records: SinkRecord[]; ended: boolean }> {
	const records: SinkRecord[] = [];
	const deadline = Date.now() + deadlineMs;
	while (Date.now() < deadline) {
		const record = reader.next(0);
		if (record) {
			records.push(record);
			if (reader.state === "ended") return { records, ended: true };
			if (perRecordSleepMs > 0) await Bun.sleep(perRecordSleepMs);
		} else if (reader.state === "ended") {
			return { records, ended: true };
		} else {
			await Bun.sleep(2);
		}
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
				const got = await Promise.race([
					incoming.read(),
					Bun.sleep(5000).then(() => null),
				]);
				if (!got || got.done) throw new Error("no incoming stream");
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
				expect(concatData(records)).toEqual(payload);
			});
			expect(unhandled).toEqual([]);
		},
		30_000,
	);
});

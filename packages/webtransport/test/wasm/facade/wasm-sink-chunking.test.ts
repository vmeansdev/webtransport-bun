/**
 * The wasm read sink must survive any chunk size the engine delivers: data
 * that buffered behind a pause arrives as one event as large as the stream
 * budget, far above a small ring's per-record cap (G1).
 */

import { afterEach, beforeEach, describe, expect, spyOn, test } from "bun:test";
import * as writers from "../../../src/shared/session-writable.js";
import type {
	StreamSinkHandle,
	StreamSinkOptions,
} from "../../../src/sink/sink.js";
import {
	openWasmReadSink,
	type WasmSinkStream,
} from "../../../src/sink/wasm-sink.js";
import { SinkReader, type SinkRecord } from "../../../src/sink-reader.js";
import {
	connectWasm,
	createWasmServer,
	WasmStream,
} from "../../../src/wasm/api.js";
import { WasmWebTransport } from "../../../src/wasm/facade/wasm-webtransport.js";
import { wireWasmIncomingStreams } from "../../../src/wasm/facade/wt-incoming.js";
import { streamReadable } from "../../../src/wasm/facade/wt-streams.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import { nextWithTimeout, readWithTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";
import { fakeManager } from "../../helpers/wasm-limits-setup.js";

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
		await Promise.all([manager.close(), server.close()]);
	}
}

type SinkReadable = {
	getStats(): Promise<{ bytesRead?: number }>;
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
		expect(
			() =>
				openWasmReadSink(new StubStream(), {
					ringBytes: RING_64K,
					framing: framing(16_353),
				}),
			"one byte beyond the record cap",
		).toThrow(
			/E_SINK_BAD_OPTIONS: maxFrameBytes 16353 exceeds the 16352 byte cap/,
		);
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
		expect(records).toHaveLength(1);
		const last = records.at(-1);
		expect(last?.type).toBe("error");
		expect(last?.code).toBe("E_SINK_INTERNAL");
		expect(stream.stopped).toBe(0);
		expect(handle.stats().state).toBe("error");
		await Bun.sleep(20);
		expect(unhandled).toEqual([]);
	});
});

test("sink takeover includes a pending FIN delivered without data before the first pull", async () => {
	const { manager } = fakeManager();
	const stream = new WasmStream(manager, 1, 7, false, true);
	const readable = streamReadable(stream, false);
	stream._pushData(new Uint8Array(), true);
	const handle = (readable as unknown as SinkReadable).openReadSink({
		ringBytes: RING_64K,
	});
	try {
		const result = await collect(readerFor(handle), 0, 1000);
		expect(result.records.map((record) => record.type)).toEqual(["eof"]);
		expect(result.ended).toBe(true);
	} finally {
		await handle.close();
	}
});

for (const split of [false, true]) {
	test(`sink receives buffered bytes then one EOF with split FIN=${split}`, async () => {
		const { manager } = fakeManager();
		const stream = new WasmStream(manager, 1, 7, false, true);
		const live = new Set<() => void>();
		const readable = streamReadable(
			stream,
			false,
			live,
		) as unknown as SinkReadable;
		stream._pushData(Uint8Array.of(5, 9), !split);
		if (split) stream._pushData(new Uint8Array(), true);
		expect(await readable.getStats()).toEqual({ bytesRead: 0 });
		const handle = readable.openReadSink({ ringBytes: RING_64K });
		try {
			expect(live.size).toBe(0);
			const result = await collect(readerFor(handle), 0, 1000);
			expect(result.records.map((record) => record.type)).toEqual([
				"data",
				"eof",
			]);
			expect(concatData(result.records)).toEqual(Uint8Array.of(5, 9));
			expect(
				await readable.getStats(),
				"sink frames are not Web reads",
			).toEqual({ bytesRead: 0 });
			expect(result.ended).toBe(true);
			expect(() => readable.openReadSink()).toThrow("E_SINK_READ_ACTIVE");
		} finally {
			await handle.close();
		}
	});
}
for (const termination of [
	"reset",
	"shutdown",
	"fin-then-shutdown",
	"buffered-fin-then-shutdown",
]) {
	test(`pre-pull sink rejects ${termination} without retaining buffered bytes`, () => {
		const { manager } = fakeManager();
		const stream = new WasmStream(manager, 1, 7, false, true);
		const live = new Set<() => void>();
		const readable = streamReadable(
			stream,
			false,
			live,
		) as unknown as SinkReadable;
		let releases = 0;
		const empty = termination === "fin-then-shutdown";
		stream._pushData(
			empty ? new Uint8Array() : Uint8Array.of(8),
			termination.includes("fin"),
			{
				release() {
					releases++;
				},
			} as NonNullable<Parameters<typeof stream._pushData>[2]>,
		);
		if (termination === "reset") stream._pushReset(71);
		stream._closeFromConnection();
		for (const end of [...live]) end();
		let error: unknown;
		try {
			const handle = readable.openReadSink({ ringBytes: RING_64K });
			void handle.close();
		} catch (reason) {
			error = reason;
		}
		expect(error).toMatchObject(
			termination === "reset"
				? { code: "E_STREAM_RESET", streamErrorCode: 71 }
				: { code: "E_SESSION_CLOSED" },
		);
		expect(releases).toBe(1);
		expect(live.size).toBe(0);
	});
}

test("the web reader cannot take bytes back after sink takeover", async () => {
	const stream = new WasmStream(fakeManager().manager, 1, 7, false, true);
	const source = streamReadable(stream, false);
	const handle = (source as unknown as SinkReadable).openReadSink({
		ringBytes: RING_64K,
	});
	try {
		const reader = source.getReader();
		await expect(
			readWithTimeout(reader, 1000, "reader after sink takeover"),
		).rejects.toThrow("E_SINK_ACTIVE");
	} finally {
		await handle.close();
	}
});

test("byte controller enqueue refusal returns the pending reservation and releases read activity", async () => {
	const stream = new WasmStream(fakeManager().manager, 1, 7, false, true);
	const source = streamReadable(stream, false);
	let releases = 0;
	stream._pushData(Uint8Array.of(7), false, {
		bytes: 1,
		get released() {
			return releases !== 0;
		},
		release() {
			return ++releases === 1;
		},
	});
	const failure = new TypeError("enqueue rejected");
	const enqueue = spyOn(
		ReadableByteStreamController.prototype,
		"enqueue",
	).mockImplementationOnce(() => {
		throw failure;
	});
	try {
		await expect(
			readWithTimeout(source.getReader(), 1000, "enqueue failure"),
		).rejects.toBe(failure);
	} finally {
		enqueue.mockRestore();
	}
	expect(releases).toBe(1);
	expect(stream._activity.idle(performance.now() + 1000, 1)).toBe(true);
	stream._closeFromConnection();
});

for (const signal of ["reset", "session end", "fin"]) {
	test(`a closed controller refusing ${signal} cannot keep the session hook alive`, () => {
		const stream = new WasmStream(fakeManager().manager, 1, 7, false, true);
		const live = new Set<() => void>();
		streamReadable(stream, false, live);
		expect(live.size).toBe(1);
		let calls = 0;
		const method = spyOn(
			ReadableByteStreamController.prototype,
			signal === "fin" ? "close" : "error",
		).mockImplementationOnce(() => {
			calls++;
			throw new TypeError("already closed");
		});
		try {
			if (signal === "fin") stream._pushData(new Uint8Array(), true);
			else if (signal === "reset") stream._pushReset(7);
			else stream._closeFromConnection();
			expect(method, "one terminal controller signal").toHaveBeenCalledTimes(1);
		} finally {
			method.mockRestore();
		}
		expect(calls).toBe(1);
		expect(live.size).toBe(0);
	});
}

test("incoming conversion refusal stops the stream without resuming it", async () => {
	const closed = Promise.withResolvers<{ reason: string }>();
	let push!: (stream: WasmStream) => void;
	const session = {
		_idle: { handOut() {} },
		_onIncomingStreamWrapped(cb: typeof push) {
			push = cb;
		},
	};
	const { incomingUnidirectionalStreams } = wireWasmIncomingStreams(
		session as never,
		closed.promise,
		{ close() {}, fail() {} },
		false,
		() => {
			throw new Error("unexpected session failure");
		},
		new Set(),
		false,
	);
	const reader = incomingUnidirectionalStreams.getReader();
	const read = readWithTimeout(reader, 1000, "end after refusal");
	await Bun.sleep(0);
	const stopped: number[] = [];
	let resumed = 0;
	push({
		bidi: false,
		onData() {
			throw new Error("cannot install reader");
		},
		stop(code: number) {
			stopped.push(code);
		},
		resume() {
			resumed++;
		},
	} as never);
	closed.resolve({ reason: "done" });
	expect((await read).done).toBe(true);
	expect(stopped).toEqual([0]);
	expect(resumed).toBe(0);
});

test("one incoming controller refusing idle timeout cannot suppress the other direction", async () => {
	const closed = Promise.withResolvers<{ reason: string }>();
	const { incomingUnidirectionalStreams } = wireWasmIncomingStreams(
		{ _onIncomingStreamWrapped() {} } as never,
		closed.promise,
		{ close() {}, fail() {} },
		false,
		() => {
			throw new Error("unexpected secondary failure");
		},
		new Set(),
		false,
	);
	let rejected = 0;
	const error = spyOn(
		ReadableStreamDefaultController.prototype,
		"error",
	).mockImplementationOnce(() => {
		rejected++;
		throw new TypeError("bidi already closed");
	});
	try {
		closed.resolve({ reason: "E_SESSION_IDLE_TIMEOUT: probe" });
		await Promise.resolve();
	} finally {
		error.mockRestore();
	}
	expect(rejected).toBe(1);
	await expect(
		readWithTimeout(
			incomingUnidirectionalStreams.getReader(),
			1000,
			"uni idle error",
		),
	).rejects.toMatchObject({ code: "E_SESSION_IDLE_TIMEOUT" });
});

for (const bidi of [false, true])
	for (const mode of [
		"queued",
		"later",
		"cancel",
		"convertedCancel",
		"enqueue",
		...(bidi ? ["writable"] : []),
	] as const) {
		test(`incoming ${bidi ? "bidi" : "uni"} recovers after conversion failure (${mode})`, async () => {
			const closed = Promise.withResolvers<{ reason: string }>();
			let push!: (stream: WasmStream) => void;
			const live = new Set<() => void>();
			const queues = wireWasmIncomingStreams(
				{
					_idle: { handOut() {} },
					_onIncomingStreamWrapped(cb: typeof push) {
						push = cb;
					},
				} as never,
				closed.promise,
				{ close() {}, fail() {} },
				false,
				() => {
					throw Error("unexpected");
				},
				live,
				false,
			);
			const target = bidi
				? queues.incomingBidirectionalStreams
				: queues.incomingUnidirectionalStreams;
			const reader = target.getReader();
			const events: string[] = [];
			const releases: [number, number, number] = [0, 0, 0];
			const unrelated = () => {
				throw Error("unrelated");
			};
			live.add(unrelated);
			let late!: () => void;
			const good = {
				bidi,
				onData(cb: (data: Uint8Array, fin: boolean, r: unknown) => void) {
					cb(Uint8Array.of(73), true, {
						release() {
							releases[2]++;
						},
					});
				},
				pause() {},
				onReset() {
					if (mode === "convertedCancel") void reader.cancel();
				},
				onSessionEnded() {},
				onStopSending() {},
				_activity: { engage() {}, disengage() {}, touch() {} },
				resume() {
					events.push("resume good");
				},
				stop(code: number) {
					events.push(`stop good ${code}`);
				},
				reset(code: number) {
					events.push(`reset good ${code}`);
				},
			};
			const bad = {
				...good,
				onData(cb: (data: Uint8Array, fin: boolean, r: unknown) => void) {
					const send = (index: 0 | 1) =>
						cb(Uint8Array.of(42), false, {
							release() {
								releases[index]++;
							},
						});
					late = () => send(1);
					send(0);
				},
				onReset() {
					if (mode === "cancel") void reader.cancel();
					throw Error("subscription");
				},
				stop(code: number) {
					events.push(`stop ${code}`);
				},
				reset(code: number) {
					events.push(`reset ${code}`);
				},
				resume() {
					events.push("resume bad");
				},
			};
			if (mode === "queued") {
				await (bidi
					? queues.incomingUnidirectionalStreams
					: queues.incomingBidirectionalStreams
				).cancel();
				push(bad as never);
				push(good as never);
			}
			const pending = readWithTimeout<unknown>(
				reader as ReadableStreamDefaultReader<unknown>,
				1000,
				"conversion recovery",
			);
			try {
				await Bun.sleep(0);
				if (mode !== "queued") {
					push(bad as never);
					if (mode === "enqueue") {
						const enqueue = spyOn(
							ReadableStreamDefaultController.prototype,
							"enqueue",
						).mockImplementationOnce(() => {
							throw Error("refusal");
						});
						try {
							push(good as never);
							expect(enqueue).toHaveBeenCalledTimes(1);
						} finally {
							enqueue.mockRestore();
						}
						expect(releases[2]).toBe(1);
						await reader.cancel();
					} else if (mode === "writable") {
						const construct = spyOn(
							writers,
							"sessionWritable",
						).mockImplementationOnce(() => {
							throw Error("writable construction");
						});
						try {
							push(good as never);
							expect(
								construct,
								"inject one writable construction failure",
							).toHaveBeenCalledTimes(1);
							expect(
								construct.mock.calls[0]?.[0],
								"construct the accepted stream",
							).toBe(good);
						} finally {
							construct.mockRestore();
						}
						await reader.cancel();
					} else push(good as never);
				}
				late();
				expect(releases.slice(0, 2)).toEqual([1, 1]);
				const result = await pending;
				const rejected = bidi ? ["stop 0", "reset 0"] : ["stop 0"];
				if (mode !== "queued" && mode !== "later") {
					expect(result.done).toBe(true);
					expect(events).toEqual([
						...rejected,
						"stop good 0",
						...(bidi ? ["reset good 0"] : []),
					]);
					expect(live).toEqual(new Set([unrelated]));
					expect(releases[2]).toBe(mode === "cancel" ? 0 : 1);
				} else {
					expect(result.done).toBe(false);
					expect(releases[2]).toBe(0);
					expect(events).toEqual([...rejected, "resume good"]);
					const value = result.value as
						| ReadableStream<Uint8Array>
						| { readable: ReadableStream<Uint8Array> };
					const stream = "readable" in value ? value.readable : value;
					expect(
						(await readWithTimeout(stream.getReader(), 1000, "recovered bytes"))
							.value,
					).toEqual(Uint8Array.of(73));
					expect(live).toEqual(new Set([unrelated]));
					expect(releases[2]).toBe(1);
				}
			} finally {
				closed.resolve({ reason: "done" });
			}
		});
	}

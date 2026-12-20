/**
 * Wasm-side sink producer (RFC_STREAM_SINK §7): the TS RingWriter is pinned
 * to the Rust writer's golden vector, and openWasmReadSink is driven end to
 * end over a mock wasm stream (the real WasmStream exposes the same
 * onData/onReset/pause/resume/stop slice).
 */

import { describe, expect, it } from "bun:test";
import {
	FLAG_CLOCK_WALL,
	FLAG_FRAMING,
	REC_DATA,
	REC_MESSAGE,
	REC_RESET,
	SINK_DATA_OFFSET,
	type StreamSinkDescriptor,
} from "../../src/sink/sink-layout.js";
import { FrameCutter, RingWriter } from "../../src/sink/sink-ring-writer.js";
import {
	openWasmReadSink,
	type WasmSinkStream,
} from "../../src/sink/wasm-sink.js";
import { SinkReader, type SinkRecord } from "../../src/sink-reader.js";
import { nextWithTimeout, waitFor, withTimeout } from "../helpers/harness.js";

/** Byte-exact dump pinned by stream_sink.rs golden_vector_layout_v1. */
const GOLDEN_HEX =
	"4b535457010000000004000005000000c00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000900000000100000000000000000000000000000000000000900000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000028000000010000000807060504030201000000000000000005000000000000000708090a0b000000480000000200000018171615141312110500000000000000280000000000000008090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f200000000500000028272625242322212d00000000000000000000004d00000000000000000000000000000000000000";

function patterned(seq: number, len: number): Uint8Array {
	const out = new Uint8Array(len);
	for (let i = 0; i < len; i++) out[i] = (seq + i) % 251;
	return out;
}

class MockWasmStream implements WasmSinkStream {
	dataCb:
		| ((
				data: Uint8Array,
				fin: boolean,
				reservation?: { release(): void },
		  ) => void)
		| null = null;
	resetCb: ((code: number) => void) | null = null;
	sessionEndedCb: (() => void) | null = null;
	paused = 0;
	resumed = 0;
	stopped: number | null = null;

	onData(cb: NonNullable<MockWasmStream["dataCb"]>): void {
		this.dataCb = cb;
	}
	onReset(cb: (code: number) => void): void {
		this.resetCb = cb;
	}
	onSessionEnded(cb: () => void): void {
		this.sessionEndedCb = cb;
	}
	pause(): void {
		this.paused += 1;
	}
	resume(): void {
		this.resumed += 1;
	}
	stop(code: number): void {
		this.stopped = code;
	}
	deliver(data: Uint8Array, fin = false): void {
		this.dataCb?.(data, fin);
	}
}

function readerFor(handle: {
	buffer: SharedArrayBuffer;
	descriptor: StreamSinkDescriptor;
}): SinkReader {
	return new SinkReader(handle.descriptor, handle.buffer, { copy: true });
}

async function drainUntilEnded(
	reader: SinkReader,
	deadlineMs = 5000,
): Promise<SinkRecord[]> {
	const records: SinkRecord[] = [];
	const deadline = Date.now() + deadlineMs;
	while (reader.state === "active" && Date.now() < deadline) {
		// waitAsync path: this test shares the producer's thread.
		const iter = reader[Symbol.asyncIterator]();
		try {
			const next = await nextWithTimeout(
				iter,
				Math.max(1, deadline - Date.now()),
				"sink wasm drainUntilEnded record",
			);
			if (!next.done) {
				records.push(next.value);
			}
		} finally {
			await iter.return?.();
		}
	}
	return records;
}

describe("wasm sink producer (RFC_STREAM_SINK §7)", () => {
	it("RingWriter reproduces the Rust golden vector byte-for-byte", () => {
		const cap = 1024;
		const sab = new SharedArrayBuffer(SINK_DATA_OFFSET + cap);
		// The golden scenario was written without producer notifies.
		const writer = new RingWriter(
			sab,
			cap,
			FLAG_FRAMING | FLAG_CLOCK_WALL,
			false,
		);
		expect(
			writer.push(REC_DATA, 0x0102030405060708n, 0n, patterned(7, 5)),
		).toBe("written");
		expect(
			writer.push(REC_MESSAGE, 0x1112131415161718n, 5n, patterned(8, 40)),
		).toBe("written");
		expect(
			writer.pushTerminal(
				REC_RESET,
				0x2122232425262728n,
				45n,
				new Uint8Array(0),
				77,
			),
		).toBe(true);
		expect(writer.pushTerminal(REC_RESET, 0n, 0n, new Uint8Array(0), 1)).toBe(
			false,
		);
		const dump = Buffer.from(new Uint8Array(sab, 0, SINK_DATA_OFFSET + 160));
		expect(dump.toString("hex")).toBe(GOLDEN_HEX);
	});

	it("round-trips records through RingWriter and SinkReader across wrap", () => {
		const cap = 4096;
		const sab = new SharedArrayBuffer(SINK_DATA_OFFSET + cap);
		const writer = new RingWriter(sab, cap, 0, false);
		const descriptor: StreamSinkDescriptor = {
			version: 1,
			dataCapacity: cap,
			flags: 0,
			clock: "monotonic",
			monotonicAnchorUs: 0,
			wallAnchorUs: 0,
			framing: null,
		};
		const reader = new SinkReader(descriptor, sab);
		let offset = 0n;
		let expectSeq = 0;
		let nextOffset = 0n;
		function checkRecord(record: SinkRecord | null) {
			expect(expectSeq).toBeLessThan(500);
			const expected = patterned(expectSeq, 100 + (expectSeq % 7) * 41);
			expect(record?.type).toBe("data");
			expect(record?.timestampNs).toBe(BigInt(expectSeq));
			expect(record?.streamOffset).toBe(nextOffset);
			expect(Buffer.from(record!.payload)).toEqual(Buffer.from(expected));
			nextOffset += BigInt(expected.length);
			expectSeq++;
		}
		// Check records drained to make room as well as the final tail.
		for (let seq = 0; seq < 500; seq++) {
			const payload = patterned(seq, 100 + (seq % 7) * 41);
			let outcome = writer.push(REC_DATA, BigInt(seq), offset, payload);
			while (outcome === "wouldblock") {
				checkRecord(reader.next(10));
				outcome = writer.push(REC_DATA, BigInt(seq), offset, payload);
			}
			expect(outcome).toBe("written");
			offset += BigInt(payload.length);
		}
		for (let record = reader.next(10); record; record = reader.next(10))
			checkRecord(record);
		expect(expectSeq).toBe(500);
	});

	it("rejects unsafe frame lengths without rounding the wire value", () => {
		for (const endianness of ["le", "be"] as const) {
			for (const split of [0, 5]) {
				const cutter = new FrameCutter({
					headerBytes: 8,
					lengthOffset: 0,
					lengthWidth: 8,
					endianness,
					maxFrameBytes: 2 ** 53,
				});
				const header = new Uint8Array(8);
				new DataView(header.buffer).setBigUint64(
					0,
					9007199254740993n,
					endianness === "le",
				);
				cutter.push(header.subarray(0, split));
				expect(() => cutter.push(header.subarray(split))).toThrow(
					"E_SINK_FRAME_FAULT: frame of 9007199254740993 bytes",
				);
			}
		}
	});

	it("FrameCutter matches the Rust deframer at every split point", () => {
		const framing = {
			headerBytes: 8,
			lengthOffset: 2,
			lengthWidth: 2 as const,
			lengthIncludesHeader: false,
			maxFrameBytes: 512,
		};
		const frames: Uint8Array[] = [];
		const wire: number[] = [];
		for (const [seq, plen] of [
			[1, 0],
			[2, 33],
			[3, 120],
		] as const) {
			const frame = new Uint8Array(8 + plen);
			frame[0] = seq;
			frame[1] = 0xaa;
			new DataView(frame.buffer).setUint16(2, plen, true);
			frame.set(patterned(seq, plen), 8);
			frames.push(frame);
			wire.push(...frame);
		}
		for (let split = 0; split <= wire.length; split++) {
			const cutter = new FrameCutter(framing);
			const seen = [
				...cutter.push(Uint8Array.from(wire.slice(0, split))),
				...cutter.push(Uint8Array.from(wire.slice(split))),
			];
			expect(seen.length).toBe(frames.length);
			for (const [i, frame] of frames.entries()) {
				expect(Buffer.from(seen[i]!)).toEqual(Buffer.from(frame));
			}
			expect(cutter.pendingBytes).toBe(0);
		}
	});

	it("delivers chunks, EOF, and stats over a mock wasm stream", async () => {
		const stream = new MockWasmStream();
		const handle = openWasmReadSink(stream, { ringBytes: 65536 });
		const payloads = [patterned(1, 40), patterned(2, 2000)];
		for (const p of payloads) stream.deliver(p);
		// Drain completes with the stream still open: the producer resumes it.
		const deadline = Date.now() + 1000;
		while (!stream.resumed && Date.now() < deadline) await Bun.sleep(2);
		expect(stream.resumed).toBeGreaterThan(0);
		stream.deliver(new Uint8Array(0), true);
		const reader = readerFor(handle);
		const records = await drainUntilEnded(reader);
		expect(records.map((record) => record.type)).toEqual([
			"data",
			"data",
			"eof",
		]);
		const data = records.filter((r) => r.type === "data");
		expect(data.length).toBe(2);
		expect(Buffer.from(data[0]!.payload)).toEqual(
			Buffer.from(patterned(1, 40)),
		);
		expect(Buffer.from(data[1]!.payload)).toEqual(
			Buffer.from(patterned(2, 2000)),
		);
		expect(data[1]!.streamOffset).toBe(40n);
		const stats = handle.stats();
		expect(stats.state).toBe("eof");
		expect(stats.bytesIn).toBe(2040);
		// The producer paused per delivered chunk.
		expect(stream.paused).toBe(3);
	});

	it("maps onReset to a reset terminal with the app code", async () => {
		const stream = new MockWasmStream();
		const handle = openWasmReadSink(stream, { ringBytes: 65536 });
		stream.deliver(patterned(9, 10));
		stream.resetCb?.(42);
		const records = await drainUntilEnded(readerFor(handle));
		const terminal = records.at(-1);
		expect(terminal?.type).toBe("reset");
		expect(terminal?.code).toBe(42);
		expect(terminal?.streamOffset, "reset includes committed bytes").toBe(10n);
		expect(handle.stats().state).toBe("reset");
	});

	it("maps a session end to an E_SESSION_CLOSED error terminal, as native does", async () => {
		const stream = new MockWasmStream();
		const handle = openWasmReadSink(stream, { ringBytes: 65536 });
		stream.deliver(patterned(9, 10));
		stream.sessionEndedCb?.();
		const records = await drainUntilEnded(readerFor(handle));
		const terminal = records.at(-1);
		expect(terminal?.type).toBe("error");
		expect(terminal?.code).toBe("E_SESSION_CLOSED");
		expect(terminal?.streamOffset, "session includes committed bytes").toBe(
			10n,
		);
		expect(handle.stats().state).toBe("error");
	});

	it("close() commits E_SINK_CLOSED and stops the wire", async () => {
		const stream = new MockWasmStream();
		const handle = openWasmReadSink(stream, { ringBytes: 65536 });
		stream.deliver(patterned(3, 25));
		await handle.close();
		const records = await drainUntilEnded(readerFor(handle));
		const terminal = records.at(-1);
		expect(terminal?.type).toBe("error");
		expect(terminal?.code).toBe("E_SINK_CLOSED");
		expect(terminal?.streamOffset, "close includes committed bytes").toBe(25n);
		expect(stream.stopped).toBe(0);
		await handle.close(); // idempotent
	});

	it("cuts frames with a framing descriptor over the mock stream", async () => {
		const stream = new MockWasmStream();
		const handle = openWasmReadSink(stream, {
			ringBytes: 65536,
			framing: {
				headerBytes: 4,
				lengthOffset: 0,
				lengthWidth: 2,
				lengthIncludesHeader: false,
				maxFrameBytes: 4096,
			},
		});
		const payload = patterned(5, 90);
		const frame = new Uint8Array(4 + payload.length);
		new DataView(frame.buffer).setUint16(0, payload.length, true);
		frame.set(payload, 4);
		// Split mid-frame across two deliveries.
		const expected = frame.slice();
		stream.deliver(frame.subarray(0, 30));
		stream.deliver(frame.subarray(30), true);
		const records = await drainUntilEnded(readerFor(handle));
		const messages = records.filter((r) => r.type === "message");
		expect(records.map((r) => r.type)).toEqual(["message", "eof"]);
		expect(messages.length).toBe(1);
		expect(Buffer.from(messages[0]!.payload)).toEqual(Buffer.from(expected));
		expect(records.at(-1)?.type).toBe("eof");
	});
});

describe("wasm sink terminal ownership", () => {
	for (const overflow of ["block", "drop-newest"] as const) {
		it(`stops a silent consumer and retains the terminal record in ${overflow} mode`, async () => {
			const stream = new MockWasmStream();
			const handle = openWasmReadSink(stream, {
				ringBytes: 65536,
				overflow,
				backpressureTimeoutMs: overflow === "block" ? 30 : 30000,
				idleTimeoutMs: overflow === "block" ? 0 : 30,
			});
			const releases: string[] = [];
			const reserve = (name: string) => ({
				release() {
					releases.push(name);
				},
			});
			try {
				if (overflow === "drop-newest") {
					stream.dataCb!(Uint8Array.of(1), false, reserve("prime"));
					const deadline = Date.now() + 1000;
					while (!releases.length && Date.now() < deadline) await Bun.sleep(2);
					expect(releases).toEqual(["prime"]);
					await Bun.sleep(45);
				}
				stream.dataCb!(new Uint8Array(131072), false, reserve("full"));
				stream.dataCb!(Uint8Array.of(2), true, reserve("queued"));
				const deadline = Date.now() + 2000;
				while (handle.stats().state === "active" && Date.now() < deadline)
					await Bun.sleep(5);
				expect(handle.stats().state).toBe("stalled");
				expect(stream.stopped).toBe(0);
				stream.dataCb!(Uint8Array.of(3), true, reserve("late"));
				expect(releases.sort()).toEqual(
					overflow === "block"
						? ["full", "late", "queued"]
						: ["full", "late", "prime", "queued"],
				);
				const records = await drainUntilEnded(readerFor(handle));
				expect(records.at(-1)).toMatchObject({
					type: "error",
					code: "E_SINK_STALLED",
				});
				expect(records.filter((r) => r.type === "error")).toHaveLength(1);
			} finally {
				await handle.close();
			}
		});
	}
	it("discards completed frames only in the chunk with a framing fault", async () => {
		const stream = new MockWasmStream();
		const handle = openWasmReadSink(stream, {
			ringBytes: 65536,
			framing: {
				headerBytes: 1,
				lengthOffset: 0,
				lengthWidth: 1,
				maxFrameBytes: 64,
			},
		});
		try {
			stream.deliver(Uint8Array.of(2, 11));
			stream.deliver(Uint8Array.of(2, 22, 255), true);
			const records = await drainUntilEnded(readerFor(handle));
			expect(records).toEqual([
				expect.objectContaining({
					type: "message",
					payload: Uint8Array.of(2, 11),
				}),
				expect.objectContaining({ type: "error", code: "E_SINK_FRAME_FAULT" }),
			]);
		} finally {
			await handle.close();
		}
	});

	it("preserves the framing error when stopping an already closed wire throws", async () => {
		const stream = new MockWasmStream();
		stream.stop = (code) => {
			stream.stopped = code;
			throw Error("already closed");
		};
		const handle = openWasmReadSink(stream, {
			ringBytes: 65536,
			framing: {
				headerBytes: 4,
				lengthOffset: 0,
				lengthWidth: 2,
				lengthIncludesHeader: false,
				maxFrameBytes: 64,
			},
		});
		try {
			stream.deliver(Uint8Array.of(255, 255, 0, 0), true);
			const records = await drainUntilEnded(readerFor(handle));
			expect(records).toEqual([
				expect.objectContaining({ type: "error", code: "E_SINK_FRAME_FAULT" }),
			]);
			expect(stream.stopped).toBe(0);
			expect(handle.stats().state).toBe("error");
		} finally {
			await handle.close();
		}
	});
});

for (const immediate of [true, false]) {
	it(
		"framed wire offset is current at close, immediate=" + immediate,
		async () => {
			const stream = new MockWasmStream();
			const handle = openWasmReadSink(stream, {
				ringBytes: 65536,
				framing: {
					headerBytes: 1,
					lengthWidth: 1,
					lengthOffset: 0,
					maxFrameBytes: 4,
				},
			});
			stream.deliver(Uint8Array.of(3, 8, 7));
			if (!immediate)
				await waitFor(
					() => stream.resumed,
					(n) => n > 0,
				);
			await handle.close();
			const records = await drainUntilEnded(readerFor(handle));
			expect(records.map((record) => record.type)).toEqual([
				"message",
				"error",
			]);
			expect(records[0]?.payload).toEqual(Uint8Array.of(3, 8, 7));
			expect(
				records[1]?.streamOffset,
				"framed terminal offset includes header",
			).toBe(3n);
		},
	);
}
it("wire offsets include dropped bytes and exclude blocked writes", async () => {
	for (const overflow of ["block", "drop-newest"] as const) {
		const stream = new MockWasmStream();
		const handle = openWasmReadSink(stream, { ringBytes: 65536, overflow });
		try {
			// Four 16352-byte records cost 65536, so the fourth hits the reserve.
			stream.deliver(new Uint8Array(4 * 16352));
			await waitFor(
				() => handle.stats(),
				(s) =>
					s.records === 3 && (overflow === "block" || s.droppedRecords === 1),
			);
			await Promise.resolve();
			await handle.close();
			const records = await drainUntilEnded(readerFor(handle));
			expect(records.filter((r) => r.type === "data")).toHaveLength(3);
			expect(
				records.at(-1)?.streamOffset,
				"only drops advance past committed data",
			).toBe(overflow === "block" ? 49056n : 65408n);
		} finally {
			await handle.close();
		}
	}
});

for (const framed of [false, true])
	for (const end of ["close", "reset", "session"])
		for (const immediate of [false, true]) {
			it(`terminal excludes unprocessed tails framed=${framed} end=${end} immediate=${immediate}`, async () => {
				const stream = new MockWasmStream();
				const handle = openWasmReadSink(stream, {
					ringBytes: 65536,
					...(framed
						? {
								framing: {
									headerBytes: 1,
									lengthWidth: 1 as const,
									lengthOffset: 0,
									maxFrameBytes: 4,
								},
							}
						: {}),
				});
				const releases: [number, number] = [0, 0];
				const first = framed
					? Uint8Array.of(3, 8, 7, 3, 6, 5)
					: patterned(7, 16355);
				const boundary = framed ? 3 : 16352;
				try {
					stream.dataCb!(first.slice(), false, {
						release() {
							releases[0]++;
						},
					});
					stream.dataCb!(Uint8Array.of(2, 1), false, {
						release() {
							releases[1]++;
						},
					});
					if (!immediate)
						await waitFor(
							() => stream.resumed,
							(n) => n > 0,
						);
					if (end === "close") await handle.close();
					else if (end === "reset") stream.resetCb!(17);
					else stream.sessionEndedCb!();
					await waitFor(
						() => releases.slice(),
						(r) => r.every((n) => n > 0),
					);
					expect(releases).toEqual([1, 1]);
					const records = await drainUntilEnded(readerFor(handle));
					const terminal = records.pop();
					expect(
						terminal?.streamOffset,
						"only processed bytes before terminal",
					).toBe(BigInt(immediate ? boundary : first.length + 2));
					expect(terminal).toMatchObject(
						end === "reset"
							? { type: "reset", code: 17 }
							: {
									type: "error",
									code: end === "close" ? "E_SINK_CLOSED" : "E_SESSION_CLOSED",
								},
					);
					const expected = immediate
						? [first.slice(0, boundary)]
						: [
								first.slice(0, boundary),
								first.slice(boundary),
								Uint8Array.of(2, 1),
							];
					expect(records.map((r) => r.type)).toEqual(
						expected.map(() => (framed ? "message" : "data")),
					);
					expect(records.map((r) => r.payload)).toEqual(expected);
					expect(records.map((r) => r.streamOffset)).toEqual(
						immediate ? [0n] : [0n, BigInt(boundary), BigInt(first.length)],
					);
				} finally {
					await handle.close();
				}
			});
		}

for (const overflow of ["block", "drop-newest"] as const) {
	it(`resume after pressure advances wire position once in ${overflow}`, async () => {
		const stream = new MockWasmStream();
		const handle = openWasmReadSink(stream, {
			ringBytes: 65536,
			overflow,
			idleTimeoutMs: 0,
			backpressureTimeoutMs: 3000,
		});
		const reader = readerFor(handle);
		let released = 0;
		try {
			const bytes = patterned(23, 65408);
			stream.dataCb!(bytes.slice(), false, {
				release() {
					released++;
				},
			});
			await waitFor(
				() => handle.stats(),
				(s) => s.records === 3 && (overflow === "block" || released > 0),
			);
			await Promise.resolve();
			expect(released).toBe(overflow === "block" ? 0 : 1);
			const records: SinkRecord[] = [];
			const iter = reader[Symbol.asyncIterator]();
			try {
				// The second read returns the first record's space to the producer.
				for (let i = 0; i < 2; i++) {
					const next = await nextWithTimeout(iter, 1000, "free sink capacity");
					if (next.done) throw new Error("sink ended before pressure relief");
					records.push(next.value);
				}
			} finally {
				await iter.return?.();
			}
			await waitFor(
				() => stream.resumed,
				(n) => n > 0,
			);
			expect(released).toBe(1);
			stream.deliver(Uint8Array.of(7, 9), true);
			records.push(...(await drainUntilEnded(reader)));
			const blocked = overflow === "block";
			expect(records.map((r) => r.type)).toEqual([
				"data",
				"data",
				"data",
				blocked ? "data" : "drops",
				"data",
				"eof",
			]);
			expect(
				records.map((r) => r.streamOffset),
				"exactly one advance on retry",
			).toEqual([0n, 16352n, 32704n, 49056n, 65408n, 65410n]);
			for (let i = 0; i < (blocked ? 4 : 3); i++)
				expect(records[i]!.payload).toEqual(
					bytes.slice(i * 16352, (i + 1) * 16352),
				);
			if (!blocked) expect(records[3]?.count).toBe(1);
			expect(records[4]?.payload).toEqual(Uint8Array.of(7, 9));
			expect(handle.stats()).toMatchObject({
				records: blocked ? 5 : 4,
				droppedRecords: blocked ? 0 : 1,
				droppedBytes: blocked ? 0 : 16352,
				bytesIn: 65410,
			});
		} finally {
			await handle.close();
		}
	});
}

for (const end of ["close", "reset", "session", "release fault"]) {
	it(`awaited close joins a blocked producer even after ${end}`, async () => {
		const stream = new MockWasmStream();
		const h = openWasmReadSink(stream, {
			ringBytes: 65536,
			backpressureTimeoutMs: 3000,
		});
		const state = () => Atomics.load(new Int32Array(h.buffer), 68 / 4);
		const closes: Promise<void>[] = [];
		let released = 0,
			stops = 0,
			blocked = false,
			wakes = 0;
		const original = Atomics.waitAsync;
		const notify = Atomics.notify;
		let unblock!: () => void;
		const gate = new Promise<"ok">((resolve) => {
			unblock = () => resolve("ok");
		});
		try {
			stream.deliver(Uint8Array.of(9));
			await waitFor(
				() => stream.resumed,
				(n) => n > 0,
			);
			expect(readerFor(h).next(0)?.payload).toEqual(Uint8Array.of(9));
			stream.stop = () => {
				stops++;
				closes.push(h.close());
			};
			Atomics.waitAsync = ((
				words: Int32Array,
				index: number,
				value: number,
				ms: number,
			) => {
				if (words.buffer !== h.buffer) return original(words, index, value, ms);
				blocked = true;
				return { async: true, value: gate };
			}) as typeof Atomics.waitAsync;
			Atomics.notify = ((words: Int32Array, index: number, count?: number) => {
				if (words.buffer === h.buffer && index === 32) wakes++;
				return notify(words, index, count);
			}) as typeof Atomics.notify;
			stream.dataCb!(new Uint8Array(65408), false, {
				release() {
					released++;
					closes.push(h.close());
					if (end === "release fault") throw new Error("release failed");
				},
			});
			await waitFor(() => blocked, Boolean);
			expect(h.stats().records).toBe(4);
			if (end === "reset") stream.resetCb!(42);
			if (end === "session") stream.sessionEndedCb!();
			let settled = 0;
			closes.push(h.close(), h.close());
			for (const promise of closes)
				void promise.then(
					() => {
						settled++;
					},
					() => {
						settled++;
					},
				);
			await Promise.resolve();
			await Promise.resolve();
			expect(settled, "close must await active release").toBe(0);
			expect(state(), "terminal committed before producer exit").toBe(1);
			expect(wakes, "wake blocked HEAD on terminal").toBe(1);
			expect(released).toBe(0);
			unblock();
			await withTimeout(Promise.all(closes), 1000, "concurrent close");
			expect(released, "close joined release attempt").toBe(1);
			expect(stops).toBe(end === "reset" || end === "session" ? 0 : 1);
			expect(closes.length).toBe(3 + stops);
			await withTimeout(Promise.all(closes), 1000, "reentrant closes");
			expect(state(), "producer cleanup reported").toBe(2);
			expect(h.stats().state).toBe(
				end === "reset" ? "reset" : end === "session" ? "error" : "closed",
			);
			const records = await drainUntilEnded(readerFor(h));
			expect(records.at(-1)).toMatchObject({
				streamOffset: 49057n,
				type: end === "reset" ? "reset" : "error",
				code:
					end === "reset"
						? 42
						: end === "session"
							? "E_SESSION_CLOSED"
							: "E_SINK_CLOSED",
			});
		} finally {
			Atomics.waitAsync = original;
			Atomics.notify = notify;
			unblock();
			await withTimeout(h.close(), 1000, "cleanup");
		}
	});
}
it("terminal publication failure rejects every close and stops the wire", async () => {
	const stream = new MockWasmStream();
	const h = openWasmReadSink(stream, { ringBytes: 65536 });
	const publish = RingWriter.prototype.pushTerminal;
	try {
		RingWriter.prototype.pushTerminal = () => {
			throw new Error("writer failure");
		};
		for (let i = 0; i < 2; i++)
			await expect(
				withTimeout(h.close(), 1000, "faulted close"),
			).rejects.toThrow("E_SINK_INTERNAL: terminal publication failed");
		expect(stream.stopped).toBe(0);
	} finally {
		RingWriter.prototype.pushTerminal = publish;
	}
});

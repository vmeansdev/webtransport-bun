/**
 * Behavioral coverage for the wasm W3C facade wrapper
 * (`src/wasm-webtransport.ts`): incoming-stream delivery and cancellation,
 * WHATWG writable close/abort, readable cancel, send groups and their byte
 * accounting, and the `waitUntilAvailable` retry loop.
 *
 * These drive the facade over a scripted `WasmSession`/`WasmStream` pair so the
 * wrapper's own semantics are asserted directly, independent of a live
 * handshake (the wasm-backed end-to-end paths live in wasm-facade.test.ts and
 * the parity suites).
 */

import { describe, expect, test } from "bun:test";
import {
	E_BACKPRESSURE_TIMEOUT,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_SESSION_CLOSED,
	E_SESSION_IDLE_TIMEOUT,
	WebTransportError,
} from "../../../src/shared/errors.js";
import { StreamActivity } from "../../../src/shared/stream-idle.js";
import type {
	WasmPayloadReservation,
	WasmSession,
	WasmStream,
} from "../../../src/wasm/api.js";
import {
	WasmWebTransport,
	WasmWebTransportSendGroup,
} from "../../../src/wasm/facade/wasm-webtransport.js";
import { WasmServerSession } from "../../../src/wasm/server/wasm-server-session.js";
import { readWithTimeout } from "../../helpers/harness.js";

type ScriptedStream = {
	stream: WasmStream;
	calls: string[];
	writes: Uint8Array[];
	pushData(
		data: Uint8Array,
		fin: boolean,
		reservation?: WasmPayloadReservation,
	): void;
	pushReset(code: number): void;
};

function scriptedStream(bidi = true): ScriptedStream {
	const calls: string[] = [];
	const writes: Uint8Array[] = [];
	let onData:
		| ((
				data: Uint8Array,
				fin: boolean,
				reservation?: WasmPayloadReservation,
		  ) => void)
		| null = null;
	let onReset: ((code: number) => void) | null = null;

	const stream = {
		bidi,
		_activity: new StreamActivity(),
		onData(cb: typeof onData) {
			onData = cb;
		},
		onReset(cb: typeof onReset) {
			onReset = cb;
		},
		onSessionEnded() {},
		pause() {
			calls.push("pause");
		},
		resume() {
			calls.push("resume");
		},
		stop(code: number) {
			calls.push(`stop:${code}`);
		},
		reset(code: number) {
			calls.push(`reset:${code}`);
		},
		finish() {
			calls.push("finish");
		},
		async writeAll(chunk: Uint8Array) {
			writes.push(chunk.slice());
		},
	} as unknown as WasmStream;

	return {
		stream,
		calls,
		writes,
		pushData(data, fin, reservation) {
			onData?.(data, fin, reservation);
		},
		pushReset(code) {
			onReset?.(code);
		},
	};
}

function reservation(
	bytes: number,
): WasmPayloadReservation & { released: boolean; readonly calls: number } {
	let calls = 0;
	return {
		bytes,
		get released() {
			return calls !== 0;
		},
		get calls() {
			return calls;
		},
		release() {
			return ++calls === 1;
		},
	};
}

type ScriptedSession = {
	session: WasmSession;
	pushIncoming(stream: WasmStream): void;
	pushDatagram(data: Uint8Array, res?: WasmPayloadReservation): void;
	closeInfo: Array<{ code?: number; reason?: string }>;
	sent: Uint8Array[];
	setClosing(value: boolean): void;
	resolveClosed(info: { code?: number; reason?: string }): void;
};

function scriptedSession(
	overrides: {
		backpressureTimeoutMs?: number;
		openBidi?: () => WasmStream;
		openUni?: () => WasmStream;
		sendDatagram?: (data: Uint8Array) => Promise<void>;
	} = {},
): ScriptedSession {
	let onIncoming: ((stream: WasmStream) => void) | null = null;
	let onDatagram:
		| ((data: Uint8Array, res?: WasmPayloadReservation) => void)
		| null = null;
	let retainsReservation = false;
	let resolveClosed!: (info: { code?: number; reason?: string }) => void;
	const closed = new Promise<{ code?: number; reason?: string }>((resolve) => {
		resolveClosed = resolve;
	});
	const closeInfo: Array<{ code?: number; reason?: string }> = [];
	const sent: Uint8Array[] = [];
	let closing = false;

	const session = {
		ready: Promise.resolve(),
		closed,
		draining: new Promise<void>(() => {}),
		maxDatagramSize: 1200,
		get backpressureTimeoutMs() {
			return overrides.backpressureTimeoutMs ?? 5_000;
		},
		get isClosingOrClosed() {
			return closing;
		},
		onDatagram(
			cb: typeof onDatagram,
			options?: { retainReservation?: boolean },
		) {
			onDatagram = cb;
			retainsReservation = options?.retainReservation === true;
		},
		onIncomingStream(cb: typeof onIncoming) {
			onIncoming = cb;
		},
		_onIncomingStreamWrapped(cb: typeof onIncoming) {
			onIncoming = cb;
		},
		_idle: { handOut() {} },
		async sendDatagram(data: Uint8Array) {
			if (overrides.sendDatagram) return overrides.sendDatagram(data);
			sent.push(data.slice());
		},
		createBidirectionalStream() {
			if (!overrides.openBidi) throw new Error("openBidi not scripted");
			return overrides.openBidi();
		},
		createUnidirectionalStream() {
			if (!overrides.openUni) throw new Error("openUni not scripted");
			return overrides.openUni();
		},
		_retryStreamOpen(bidi: boolean) {
			const open = bidi ? overrides.openBidi : overrides.openUni;
			if (!open) throw new Error("open not scripted");
			return open();
		},
		connectionStats() {
			return {
				bytesSent: 1,
				bytesReceived: 2,
				packetsSent: 3,
				packetsReceived: 4,
				datagrams: {
					droppedIncoming: 0,
					expiredIncoming: 0,
					expiredOutgoing: 0,
					lostOutgoing: 0,
				},
			};
		},
		close(info?: { code?: number; reason?: string }) {
			closing = true;
			closeInfo.push(info ?? {});
		},
	} as unknown as WasmSession;

	return {
		session,
		pushIncoming(stream) {
			onIncoming?.(stream);
		},
		pushDatagram(data, res) {
			// Like the real session: a subscriber that did not ask to retain the
			// reservation has it released as soon as the callback returns.
			// A failing BYOB delivery can install the nonretaining callback
			// synchronously. Ownership of this packet was decided on entry.
			const retained = retainsReservation;
			try {
				onDatagram?.(data, retained ? res : undefined);
			} finally {
				if (!retained) res?.release();
			}
		},
		closeInfo,
		sent,
		setClosing(value) {
			closing = value;
		},
		resolveClosed(info) {
			resolveClosed(info);
		},
	};
}

const READ_TIMEOUT_MS = 500;

describe("wasm facade incoming streams", () => {
	test("delivers an incoming bidi stream as a readable/writable pair", async () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session);
		const incoming = scriptedStream(true);

		const reader = facade.incomingBidirectionalStreams.getReader();
		const pending = readWithTimeout(
			reader,
			READ_TIMEOUT_MS,
			"incoming bidi read",
		);
		// The facade only subscribes to the session on the first pull.
		await Bun.sleep(1);
		scripted.pushIncoming(incoming.stream);
		const { value, done } = await pending;
		reader.releaseLock();
		expect(done).toBe(false);
		if (!value) throw new Error("incoming bidi stream missing");

		const payload = reservation(3);
		incoming.pushData(new Uint8Array([1, 2, 3]), false, payload);
		// Taking the stream resumes it (it opened paused); inbound data then
		// parks until a consumer pulls, and pauses the wasm stream so QUIC flow
		// control throttles the peer.
		expect(incoming.calls).toEqual(["resume", "pause"]);
		expect(payload.released).toBe(false);

		const inner = value.readable.getReader();
		const chunk = await readWithTimeout(
			inner,
			READ_TIMEOUT_MS,
			"incoming bidi payload",
		);
		expect(chunk.value).toEqual(new Uint8Array([1, 2, 3]));
		expect(payload.released).toBe(true);
		expect(payload.calls, "one delivery release").toBe(1);
		expect(incoming.calls).toEqual(["resume", "pause", "resume"]);
		inner.releaseLock();

		const writer = value.writable.getWriter();
		await writer.write(new Uint8Array([9]));
		expect(incoming.writes).toEqual([new Uint8Array([9])]);
		expect(await value.writable.getStats()).toEqual({ bytesWritten: 1 });
		expect(await value.readable.getStats()).toEqual({ bytesRead: 3 });
		await writer.close();
		expect(incoming.calls, "one finish after writing").toEqual([
			"resume",
			"pause",
			"resume",
			"finish",
		]);
	});

	test("cancelling incomingBidirectionalStreams stops and resets queued streams", async () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session);
		const first = scriptedStream(true);
		const queuedA = scriptedStream(true);
		const queuedB = scriptedStream(true);

		const reader = facade.incomingBidirectionalStreams.getReader();
		const pending = readWithTimeout(
			reader,
			READ_TIMEOUT_MS,
			"incoming bidi read",
		);
		await Bun.sleep(1);
		scripted.pushIncoming(first.stream);
		await pending;
		// No outstanding pull: these two sit in the facade's queue.
		scripted.pushIncoming(queuedA.stream);
		scripted.pushIncoming(queuedB.stream);
		expect(queuedA.calls).toEqual([]);

		await reader.cancel();
		expect(queuedA.calls).toEqual(["stop:0", "reset:0"]);
		expect(queuedB.calls).toEqual(["stop:0", "reset:0"]);
		// The already-delivered stream is the consumer's to own; taking it
		// resumed it.
		expect(first.calls).toEqual(["resume"]);
	});

	test("cancelling incomingUnidirectionalStreams stops queued streams without resetting them", async () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session);
		const first = scriptedStream(false);
		const queued = scriptedStream(false);

		const reader = facade.incomingUnidirectionalStreams.getReader();
		const pending = readWithTimeout(
			reader,
			READ_TIMEOUT_MS,
			"incoming uni read",
		);
		await Bun.sleep(1);
		scripted.pushIncoming(first.stream);
		await pending;
		scripted.pushIncoming(queued.stream);

		await reader.cancel();
		// A peer-opened uni stream has no send half, so only STOP_SENDING applies.
		expect(queued.calls).toEqual(["stop:0"]);
	});

	test("cancelling an incoming readable stops the wasm stream and frees retained bytes", async () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session);
		const incoming = scriptedStream(false);

		const reader = facade.incomingUnidirectionalStreams.getReader();
		const pending = readWithTimeout(
			reader,
			READ_TIMEOUT_MS,
			"incoming uni read",
		);
		await Bun.sleep(1);
		scripted.pushIncoming(incoming.stream);
		const readable = (await pending).value;
		reader.releaseLock();
		if (!readable) throw new Error("incoming uni stream missing");

		const retained = reservation(4);
		incoming.pushData(new Uint8Array([1, 2, 3, 4]), false, retained);
		expect(retained.calls).toBe(0);
		await readable.cancel();
		expect(retained.calls, "one buffered cancel release").toBe(1);
		expect(incoming.calls).toEqual(["resume", "pause", "stop:0"]);
		expect(retained.released).toBe(true);
		const late = reservation(1);
		incoming.pushData(Uint8Array.of(7), false, late);
		expect(late.calls, "one late arrival release").toBe(1);
		expect(late.released).toBe(true);
		expect(incoming.calls).toEqual(["resume", "pause", "stop:0"]);
		expect(() =>
			(readable as unknown as { openReadSink(): unknown }).openReadSink(),
		).toThrow("E_SINK_READ_ACTIVE");
	});

	// The cancel reason IS the STOP_SENDING application code, matching what the
	// native facade does with the same reason. Dropping it silently degraded
	// every W3C stop-sending code to 0 on this backend.
	test("cancelling an incoming readable sends STOP_SENDING with the reason's code", async () => {
		const cases: Array<{ reason: unknown; expected: string }> = [
			{ reason: 41, expected: "stop:41" },
			{ reason: { streamErrorCode: 41 }, expected: "stop:41" },
			{ reason: { code: 41 }, expected: "stop:41" },
			{ reason: new Error("boom"), expected: "stop:0" },
		];

		for (const { reason, expected } of cases) {
			const scripted = scriptedSession();
			const facade = new WasmWebTransport(scripted.session);
			const incoming = scriptedStream(false);

			const reader = facade.incomingUnidirectionalStreams.getReader();
			const pending = readWithTimeout(
				reader,
				READ_TIMEOUT_MS,
				"incoming uni read",
			);
			await Bun.sleep(1);
			scripted.pushIncoming(incoming.stream);
			const readable = (await pending).value;
			reader.releaseLock();
			if (!readable) throw new Error("incoming uni stream missing");

			await readable.cancel(reason);
			expect(incoming.calls).toEqual(["resume", expected]);
		}
	});
});

describe("wasm facade writable lifecycle", () => {
	test("aborting a stream writable resets with a numeric code, or 0 for other reasons", async () => {
		const numeric = scriptedStream(false);
		const other = scriptedStream(false);
		const streams = [numeric, other];
		let index = 0;
		const scripted = scriptedSession({
			openUni: () => {
				const next = streams[index++];
				if (!next) throw new Error("no scripted stream left");
				return next.stream;
			},
		});
		const facade = new WasmWebTransport(scripted.session);

		const codeWritable = await facade.createUnidirectionalStream();
		await codeWritable.getWriter().abort(9);
		expect(numeric.calls).toEqual(["reset:9"]);

		const reasonWritable = await facade.createUnidirectionalStream();
		await reasonWritable.getWriter().abort(new Error("boom"));
		expect(other.calls).toEqual(["reset:0"]);
	});

	test("aborting a stream writable also accepts the object reason form", async () => {
		const byStreamErrorCode = scriptedStream(false);
		const byCode = scriptedStream(false);
		const streams = [byStreamErrorCode, byCode];
		let index = 0;
		const scripted = scriptedSession({
			openUni: () => {
				const next = streams[index++];
				if (!next) throw new Error("no scripted stream left");
				return next.stream;
			},
		});
		const facade = new WasmWebTransport(scripted.session);

		const first = await facade.createUnidirectionalStream();
		await first.getWriter().abort({ streamErrorCode: 37 });
		expect(byStreamErrorCode.calls).toEqual(["reset:37"]);

		const second = await facade.createUnidirectionalStream();
		await second.getWriter().abort({ code: 37 });
		expect(byCode.calls).toEqual(["reset:37"]);
	});

	// The Streams machinery errors the writable before the sink sees the
	// reason, so the send half is still reset (with 0) and the promise rejects.
	test("aborting with an out-of-range code resets with 0 and rejects", async () => {
		const cases = [-1, 2 ** 32, { streamErrorCode: 1.5 }, { code: -7 }];
		const streams = cases.map(() => scriptedStream(false));
		let index = 0;
		const scripted = scriptedSession({
			openUni: () => {
				const next = streams[index++];
				if (!next) throw new Error("no scripted stream left");
				return next.stream;
			},
		});
		const facade = new WasmWebTransport(scripted.session);
		for (const [i, reason] of cases.entries()) {
			const writable = await facade.createUnidirectionalStream();
			await expect(writable.getWriter().abort(reason)).rejects.toMatchObject({
				code: E_INVALID_ARGUMENT,
			});
			expect(streams[i]?.calls).toEqual(["reset:0"]);
		}
	});

	test("a WebTransportError's streamErrorCode still round-trips through abort", async () => {
		const uni = scriptedStream(false);
		const scripted = scriptedSession({ openUni: () => uni.stream });
		const facade = new WasmWebTransport(scripted.session);
		const writable = await facade.createUnidirectionalStream();
		await writable
			.getWriter()
			.abort(
				new WebTransportError("E_STREAM_RESET", "x", { streamErrorCode: 7 }),
			);
		expect(uni.calls).toEqual(["reset:7"]);
	});

	test("cancelling with an out-of-range code sends STOP_SENDING 0 and rejects", async () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session);
		const incoming = scriptedStream(false);

		const reader = facade.incomingUnidirectionalStreams.getReader();
		const pending = readWithTimeout(
			reader,
			READ_TIMEOUT_MS,
			"incoming uni read",
		);
		await Bun.sleep(1);
		scripted.pushIncoming(incoming.stream);
		const readable = (await pending).value;
		reader.releaseLock();
		if (!readable) throw new Error("incoming uni stream missing");

		await expect(
			readable.cancel({ streamErrorCode: 2 ** 32 }),
		).rejects.toMatchObject({ code: E_INVALID_ARGUMENT });
		expect(incoming.calls).toEqual(["resume", "stop:0"]);
	});

	test("an incoming readable surfaces a peer reset with the peer's code", async () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session);
		const incoming = scriptedStream(false);

		const reader = facade.incomingUnidirectionalStreams.getReader();
		const pending = readWithTimeout(
			reader,
			READ_TIMEOUT_MS,
			"incoming uni read",
		);
		await Bun.sleep(1);
		scripted.pushIncoming(incoming.stream);
		const readable = (await pending).value;
		reader.releaseLock();
		if (!readable) throw new Error("incoming uni stream missing");

		const inner = readable.getReader();
		const read = readWithTimeout(inner, READ_TIMEOUT_MS, "reset read").catch(
			(e) => e,
		);
		incoming.pushReset(77);
		const error = await read;
		expect(error).toBeInstanceOf(WebTransportError);
		expect(error, "preserve peer reset fields").toMatchObject({
			code: "E_STREAM_RESET",
			source: "stream",
		});
		expect(
			(error as WebTransportError & { streamErrorCode?: number })
				.streamErrorCode,
		).toBe(77);
	});
});

describe("wasm facade send groups", () => {
	test("datagram writables account bytes against their send group only", async () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session);
		const group = facade.createSendGroup();
		const other = facade.createSendGroup();

		expect(group).toBeInstanceOf(WasmWebTransportSendGroup);
		expect(await group.getStats()).toEqual({ bytesSent: 0 });

		const grouped = facade.datagrams.createWritable({
			sendGroup: group,
			sendOrder: 3,
		});
		const writer = grouped.getWriter();
		await writer.write(new Uint8Array([1, 2, 3]));
		await writer.write(new Uint8Array([4, 5]));
		writer.releaseLock();

		expect(scripted.sent).toEqual([
			new Uint8Array([1, 2, 3]),
			new Uint8Array([4, 5]),
		]);
		expect(await group.getStats()).toEqual({ bytesSent: 5 });
		expect(await other.getStats()).toEqual({ bytesSent: 0 });

		// The default datagram writable belongs to the implicit group 0.
		const defaultWriter = facade.datagrams.writable.getWriter();
		await defaultWriter.write(new Uint8Array([6]));
		expect(scripted.sent).toEqual([
			Uint8Array.of(1, 2, 3),
			Uint8Array.of(4, 5),
			Uint8Array.of(6),
		]);
		defaultWriter.releaseLock();
		expect(await group.getStats()).toEqual({ bytesSent: 5 });
	});

	test("a unidirectional stream opened with a send group accounts its writes", async () => {
		const outgoing = scriptedStream(false);
		const scripted = scriptedSession({ openUni: () => outgoing.stream });
		const facade = new WasmWebTransport(scripted.session);
		const group = facade.createSendGroup();

		const writable = await facade.createUnidirectionalStream({
			sendGroup: group,
			sendOrder: 1,
		});
		const writer = writable.getWriter();
		await writer.write(new Uint8Array([1, 2, 3, 4]));
		writer.releaseLock();

		expect(outgoing.writes).toEqual([new Uint8Array([1, 2, 3, 4])]);
		expect(await group.getStats()).toEqual({ bytesSent: 4 });
	});

	test("send groups are rejected across transports and sendOrder converts as WebIDL long long", () => {
		const facade = new WasmWebTransport(scriptedSession().session);
		const foreign = new WasmWebTransport(scriptedSession().session);

		expect(() =>
			facade.datagrams.createWritable({ sendGroup: foreign.createSendGroup() }),
		).toThrow(expect.objectContaining({ name: "InvalidStateError" }));
		expect(() =>
			facade.datagrams.createWritable({ sendGroup: {} as never }),
		).toThrow(
			expect.objectContaining({
				name: "InvalidStateError",
				message: expect.stringMatching(/another transport/),
			}),
		);
		// No [EnforceRange] on sendOrder: a fraction truncates, it never throws.
		expect(() =>
			facade.datagrams.createWritable({ sendOrder: 1.5 }),
		).not.toThrow();
		expect(() =>
			facade.datagrams.createWritable({ sendOrder: 1n as never }),
		).toThrow(TypeError);
	});
});

describe("wasm facade waitUntilAvailable", () => {
	test("retries a capacity failure and returns the stream once it opens", async () => {
		const opened = scriptedStream(true);
		let attempts = 0;
		const scripted = scriptedSession({
			backpressureTimeoutMs: 1_000,
			openBidi: () => {
				attempts += 1;
				if (attempts < 3) {
					throw new WebTransportError(
						E_LIMIT_EXCEEDED,
						`${E_LIMIT_EXCEEDED}: stream capacity unavailable`,
					);
				}
				return opened.stream;
			},
		});
		const facade = new WasmWebTransport(scripted.session);

		const stream = await facade.createBidirectionalStream({
			waitUntilAvailable: true,
		});
		expect(attempts).toBe(3);
		expect(stream.readable).toBeInstanceOf(ReadableStream);
	});

	test("retries a non-typed backend error whose message carries a retryable code", async () => {
		const opened = scriptedStream(false);
		let attempts = 0;
		const scripted = scriptedSession({
			backpressureTimeoutMs: 1_000,
			openUni: () => {
				attempts += 1;
				if (attempts === 1) {
					throw new Error(`${E_QUEUE_FULL}: send queue blocked`);
				}
				return opened.stream;
			},
		});
		const facade = new WasmWebTransport(scripted.session);

		await facade.createUnidirectionalStream({ waitUntilAvailable: true });
		expect(attempts).toBe(2);
	});

	test("a non-retryable open error propagates unchanged", async () => {
		let attempts = 0;
		const error = new WebTransportError(E_SESSION_CLOSED, "session gone");
		const scripted = scriptedSession({
			backpressureTimeoutMs: 1_000,
			openBidi: () => {
				attempts += 1;
				throw error;
			},
		});
		const facade = new WasmWebTransport(scripted.session);

		await expect(
			facade.createBidirectionalStream({ waitUntilAvailable: true }),
		).rejects.toBe(error);
		expect(attempts).toBe(1);
	});

	test("gives up with E_BACKPRESSURE_TIMEOUT once the configured budget elapses", async () => {
		let attempts = 0;
		const scripted = scriptedSession({
			backpressureTimeoutMs: 30,
			openBidi: () => {
				attempts += 1;
				throw new WebTransportError(
					E_LIMIT_EXCEEDED,
					`${E_LIMIT_EXCEEDED}: stream capacity unavailable`,
				);
			},
		});
		const facade = new WasmWebTransport(scripted.session);

		const started = performance.now();
		await expect(
			facade.createBidirectionalStream({ waitUntilAvailable: true }),
		).rejects.toMatchObject({
			code: E_BACKPRESSURE_TIMEOUT,
			message: expect.stringContaining("30ms"),
		});
		const elapsed = performance.now() - started;
		// Deadline timers use whole milliseconds. Allow a timer tick of rounding.
		expect(elapsed).toBeGreaterThanOrEqual(28);
		expect(elapsed).toBeLessThan(2000);
		expect(attempts).toBeGreaterThan(1);
	});

	test("a closing session fails the wait immediately instead of spinning", async () => {
		let attempts = 0;
		const scripted = scriptedSession({
			openUni: () => {
				attempts += 1;
				throw new WebTransportError(E_LIMIT_EXCEEDED, "no capacity");
			},
		});
		const facade = new WasmWebTransport(scripted.session);
		scripted.setClosing(true);

		await expect(
			facade.createUnidirectionalStream({ waitUntilAvailable: true }),
		).rejects.toMatchObject({ code: E_SESSION_CLOSED });
		expect(attempts).toBe(0);
	});

	test("a non-boolean waitUntilAvailable is rejected as an invalid argument", async () => {
		const scripted = scriptedSession({
			openBidi: () => scriptedStream().stream,
		});
		const facade = new WasmWebTransport(scripted.session);

		await expect(
			facade.createBidirectionalStream({
				waitUntilAvailable: "yes" as unknown as boolean,
			}),
		).rejects.toMatchObject({ code: E_INVALID_ARGUMENT });
	});
});

describe("wasm facade datagram readable cancel", () => {
	for (const queued of [true, false]) {
		test(`a terminal ${queued ? "pull" : "arrival"} error releases unread and subsequent datagrams`, async () => {
			const scripted = scriptedSession();
			const facade = new WasmWebTransport(scripted.session, {
				datagramsReadableType: "bytes",
			});
			const reader = facade.datagrams.readable.getReader({ mode: "byob" });
			const tooLarge = reservation(3);
			const unread = reservation(1);
			const arrive = () => {
				scripted.pushDatagram(Uint8Array.of(1, 2, 3), tooLarge);
				scripted.pushDatagram(Uint8Array.of(4), unread);
			};
			if (queued) arrive();
			const failure = readWithTimeout(
				reader,
				READ_TIMEOUT_MS,
				"undersized BYOB read",
				new Uint8Array(2),
			);
			if (!queued) {
				await Bun.sleep(0);
				arrive();
			}
			await expect(failure).rejects.toThrow(RangeError);
			expect(tooLarge.released).toBe(true);
			expect(tooLarge.calls, "one failed BYOB release").toBe(1);
			expect(unread.released).toBe(true);
			expect(unread.calls).toBe(1);
			const late = reservation(1);
			scripted.pushDatagram(Uint8Array.of(5), late);
			expect(late.released).toBe(true);
			reader.releaseLock();
		});
	}

	test("empty byte-mode datagrams release their reservation before a reader arrives", () => {
		const scripted = scriptedSession();
		new WasmWebTransport(scripted.session, { datagramsReadableType: "bytes" });
		const empty = reservation(1);
		scripted.pushDatagram(new Uint8Array(), empty);
		expect(empty.released).toBe(true);
		expect(empty.calls, "one empty packet release").toBe(1);
	});

	test("cancelling the datagram readable releases queued reservations", async () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session);

		// Datagrams that arrive before anyone reads are queued, reservation held.
		const retained = reservation(2);
		scripted.pushDatagram(new Uint8Array([1, 2]), retained);
		expect(retained.released).toBe(false);

		await facade.datagrams.readable.cancel();
		expect(retained.calls, "one datagram cancel release").toBe(1);
		expect(retained.released).toBe(true);

		const late = reservation(2);
		scripted.pushDatagram(new Uint8Array([3, 4]), late);
		expect(late.released).toBe(true);
	});

	test("idle timeout errors pending incoming readers with E_SESSION_IDLE_TIMEOUT", async () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session);
		const bidi = facade.incomingBidirectionalStreams.getReader();
		const uni = facade.incomingUnidirectionalStreams.getReader();
		const pending = Promise.allSettled([
			readWithTimeout(bidi, READ_TIMEOUT_MS, "idle bidi read"),
			readWithTimeout(uni, READ_TIMEOUT_MS, "idle uni read"),
		]);
		await Bun.sleep(1);
		scripted.resolveClosed({
			code: 3990,
			reason: "E_SESSION_IDLE_TIMEOUT",
		});
		for (const outcome of await pending) {
			expect(outcome.status).toBe("rejected");
			const reason = (outcome as PromiseRejectedResult).reason;
			expect(reason).toBeInstanceOf(WebTransportError);
			expect((reason as WebTransportError).code).toBe(E_SESSION_IDLE_TIMEOUT);
		}
		let later: unknown;
		try {
			await readWithTimeout(bidi, READ_TIMEOUT_MS, "idle bidi read after");
		} catch (err) {
			later = err;
		}
		expect((later as WebTransportError).code).toBe(E_SESSION_IDLE_TIMEOUT);
	});

	test("strictW3CErrors names the idle readable error InvalidStateError", async () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session, {
			strictW3CErrors: true,
		});
		const uni = facade.incomingUnidirectionalStreams.getReader();
		const pending = readWithTimeout(uni, READ_TIMEOUT_MS, "strict idle read");
		await Bun.sleep(1);
		scripted.resolveClosed({
			code: 3990,
			reason: "E_SESSION_IDLE_TIMEOUT",
		});
		let thrown: unknown;
		try {
			await pending;
		} catch (err) {
			thrown = err;
		}
		expect((thrown as WebTransportError).code).toBe(E_SESSION_IDLE_TIMEOUT);
		expect((thrown as WebTransportError).name).toBe("InvalidStateError");
	});

	test("a close that is not an idle timeout ends incoming readers cleanly", async () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session);
		const bidi = facade.incomingBidirectionalStreams.getReader();
		const uni = facade.incomingUnidirectionalStreams.getReader();
		const pending = Promise.all([
			readWithTimeout(bidi, READ_TIMEOUT_MS, "clean bidi read"),
			readWithTimeout(uni, READ_TIMEOUT_MS, "clean uni read"),
		]);
		await Bun.sleep(1);
		scripted.resolveClosed({ code: 7, reason: "bye" });
		const [b, u] = await pending;
		expect(b.done).toBe(true);
		expect(u.done).toBe(true);
	});

	test("a server session ends incoming readers cleanly on idle timeout, as native does", async () => {
		const scripted = scriptedSession();
		const server = new WasmServerSession(scripted.session);
		const bidi = server.incomingBidirectionalStreams.getReader();
		const uni = server.incomingUnidirectionalStreams.getReader();
		const pending = Promise.all([
			readWithTimeout(bidi, READ_TIMEOUT_MS, "server idle bidi read"),
			readWithTimeout(uni, READ_TIMEOUT_MS, "server idle uni read"),
		]);
		await Bun.sleep(1);
		scripted.resolveClosed({ code: 3990, reason: "E_SESSION_IDLE_TIMEOUT" });
		const [b, u] = await pending;
		expect(b.done).toBe(true);
		expect(u.done).toBe(true);
		expect(await server.closed).toEqual({
			code: 3990,
			reason: "E_SESSION_IDLE_TIMEOUT",
		});
	});

	test("close(info) forwards the W3C close code and reason to the session", () => {
		const scripted = scriptedSession();
		const facade = new WasmWebTransport(scripted.session);
		facade.close({ closeCode: 7, reason: "bye" });
		expect(scripted.closeInfo).toEqual([{ code: 7, reason: "bye" }]);
	});
});

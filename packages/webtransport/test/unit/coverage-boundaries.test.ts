import { expect, test } from "bun:test";
import {
	createIncomingBidiStreams,
	nodeReadableToWebReadable,
} from "../../src/native/facade/web-streams-node.js";
import { WebTransport } from "../../src/native/facade/webtransport-facade.js";
import { NativeClientSession } from "../../src/native/session/client-session.js";
import { ServerSessionStreams } from "../../src/native/session/server-session-streams.js";
import { SessionIdleStreams } from "../../src/native/session/session-idle.js";
import { BidiStream } from "../../src/native/streams/stream-bidi.js";
import { WasmEndpoint } from "../../src/wasm/endpoint/endpoint.js";
import { openStreamWithWait } from "../../src/wasm/facade/wt-open.js";
import { mapStreamWriteError } from "../../src/wasm/manager/manager-ops.js";
import { sessionKey } from "../../src/wasm/manager/reservations.js";
import { readWithTimeout, withTimeout } from "../helpers/harness.js";
import { nativeFailure } from "../helpers/native-failure.js";

test("raw session open pumps once after allocation and returns the actual stream ID or null", () => {
	for (const id of [0n, 0x100000004n, null]) {
		const calls: string[] = [];
		const endpoint = {
			_allocateSession(conn: number) {
				calls.push(`allocate ${conn}`);
				return id;
			},
			pump() {
				calls.push("pump");
			},
		};
		expect(WasmEndpoint.prototype.openSession.call(endpoint as never, 27)).toBe(
			id,
		);
		expect(calls).toEqual(["allocate 27", "pump"]);
	}
});

test("a failed native close cannot supply fallback metadata to a later peer close", async () => {
	const failure = new Error("close failed");
	const end = Promise.withResolvers<{ code?: number; reason?: string }>();
	const session = new NativeClientSession(
		{
			close() {
				throw failure;
			},
		} as never,
		Promise.resolve(),
		end.promise,
	);
	let caught: unknown;
	try {
		session.close({ code: 77, reason: "not sent" });
	} catch (e) {
		caught = e;
	}
	expect(caught).toBe(failure);
	end.resolve({});
	expect(await withTimeout(session.closed, 1000, "peer close")).toEqual({
		code: 0,
		reason: "",
	});
});

test("cancelling during a parked incoming bidi accept releases its iterator once", async () => {
	const started = Promise.withResolvers<void>();
	const next = Promise.withResolvers<IteratorResult<never>>();
	let returned = 0;
	const iterator = {
		[Symbol.asyncIterator]() {
			return this;
		},
		next() {
			started.resolve();
			return next.promise;
		},
		async return() {
			returned++;
			next.resolve({ done: true, value: undefined });
			return { done: true, value: undefined };
		},
	};
	const incoming = createIncomingBidiStreams({
		_getSession: async () => ({ incomingBidirectionalStreams: () => iterator }),
		closed: Promise.resolve({ code: 0, reason: "" }),
	} as never);
	const reader = incoming.getReader();
	const pending = readWithTimeout(reader, 1000, "pending incoming bidi");
	await withTimeout(started.promise, 1000, "iterator starts");
	await withTimeout(reader.cancel(), 1000, "cancel incoming bidi");
	expect((await pending).done).toBe(true);
	expect(returned).toBe(1);
});

test("group-only byte charges accumulate without leaking across facade groups", async () => {
	const wt = new WebTransport({
		ready: Promise.resolve(),
		closed: Promise.resolve({ code: 0, reason: "" }),
		draining: Promise.resolve(),
	} as never);
	const a = wt.createSendGroup(),
		b = wt.createSendGroup();
	wt._recordSendGroupBytes(a._getId(), 5);
	wt._recordSendGroupBytes(b._getId(), 11);
	wt._recordSendGroupBytes(a._getId(), 8);
	expect(await a.getStats()).toEqual({ bytesSent: 13 });
	expect(await b.getStats()).toEqual({ bytesSent: 11 });
});

test("direct bidi reset throwing during teardown preserves the write error and readable half", async () => {
	const attempts: number[] = [];
	const stream = new BidiStream({
		handleId: 7,
		nativeHandle: {
			read: async () => null,
			write: async () => nativeFailure("E_STREAM_RESET"),
			reset: (code: number) => {
				attempts.push(code);
				throw new Error("already closed");
			},
			dispose() {},
			stopSending() {},
		},
	});
	stream.on("error", () => {});
	const reader = nodeReadableToWebReadable(
		stream,
		undefined,
		false,
		false,
	).getReader();
	try {
		const error = await withTimeout(
			new Promise<unknown>((resolve) => {
				stream.write(Uint8Array.of(9), resolve);
			}),
			1000,
			"write after reset",
		);
		expect(error).toMatchObject({ code: "E_STREAM_RESET" });
		expect(attempts).toEqual([0]);
		expect(
			(await readWithTimeout(reader, 1000, "receive EOF after reset")).done,
		).toBe(true);
	} finally {
		stream.destroy();
	}
});

test("write fallback distinguishes the exact live session from a live sibling", () => {
	const host = {
		endpoint: { takeStreamWriteError: () => "" },
		sessionBook: { sessions: new Map([[sessionKey(7, 4n), { conn: 7 }]]) },
		emitLog() {},
	};
	expect(mapStreamWriteError(host as never, 7, 4n).code).toBe("E_STREAM_RESET");
	expect(mapStreamWriteError(host as never, 7, 0n).code).toBe(
		"E_SESSION_CLOSED",
	);
	expect(mapStreamWriteError(host as never, 9, 4n).code).toBe(
		"E_SESSION_CLOSED",
	);
});

test("an untyped backpressure timeout waits for credit but an unrelated error does not", async () => {
	const attempt = (failure: Error) =>
		openStreamWithWait(
			() => {
				throw failure;
			},
			() => "retry",
			{ waitUntilAvailable: true },
			500,
			() => false,
			false,
		);
	expect(await attempt(nativeFailure("E_BACKPRESSURE_TIMEOUT: busy"))).toBe(
		"retry",
	);
	const other = nativeFailure("E_INTERNAL");
	await expect(attempt(other)).rejects.toBe(other);
});

for (const kind of ["bidi", "uni"] as const) {
	test(`native ${kind} retries account for one local cap refusal per open`, async () => {
		const retries: boolean[] = [];
		const stream = { id: 71 };
		const create = async (alreadyRefused = false) => {
			retries.push(alreadyRefused);
			switch (retries.length) {
				case 1:
					throw nativeFailure(
						"E_LIMIT_EXCEEDED: no stream credit from the peer",
						{ noPeerCredit: true },
					);
				case 2:
					throw nativeFailure("E_LIMIT_EXCEEDED");
				case 3:
					return nativeFailure("E_LIMIT_EXCEEDED");
				default:
					return stream;
			}
		};
		const handle = {
			createBidiStream: create,
			createUniStream: create,
			waitBidiCapacity: async () => {},
			waitUniCapacity: async () => {},
		} as never;
		const owner = new ServerSessionStreams(
			handle,
			1000,
			() => false,
			new SessionIdleStreams(handle),
			Promise.resolve(),
		);
		expect(
			await withTimeout(
				owner.open(kind, { waitUntilAvailable: true }),
				1500,
				"retry local stream open",
			),
		).toBe(stream);
		expect(
			await withTimeout(owner.open(kind), 1500, "independent stream open"),
		).toBe(stream);
		expect(retries, "record only the first local stream cap refusal").toEqual([
			false,
			false,
			true,
			true,
			false,
		]);
	});
}

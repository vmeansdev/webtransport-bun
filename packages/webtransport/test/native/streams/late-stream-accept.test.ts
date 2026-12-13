import { describe, expect, test } from "bun:test";
import { type CloseInfo, WebTransport } from "../../../src/index.js";
import type { NativeSessionHandle } from "../../../src/native/addon-types.js";
import { NativeClientSession } from "../../../src/native/session/client-session.js";
import { NativeServerSession } from "../../../src/native/session/server-session.js";
import {
	WT_DIRECT_READ_OWNER,
	WT_SESSION_END,
} from "../../../src/native/streams/stream-common.js";
import { RecvStream } from "../../../src/native/streams/stream-recv.js";
import {
	nextWithTimeout,
	readWithTimeout,
	waitFor,
	withTimeout,
} from "../../helpers/harness.js";

const WAIT = 2000;
type Kind = "bidi" | "uni";

function pendingAccept() {
	const calls: string[] = [];
	const stream = {
		id: 1,
		read: async () => Uint8Array.of(7),
		write: async () => null,
		finish: () => undefined,
		stopSending: (code: number) => calls.push(`stop ${code}`),
		reset: (code: number) => calls.push(`reset ${code}`),
		dispose: () => calls.push("dispose"),
	};
	const started = Promise.withResolvers<void>();
	const accepted = Promise.withResolvers<typeof stream>();
	const closed = Promise.withResolvers<CloseInfo>();
	const connectionClosed = Promise.withResolvers<void>();
	let count = 0;
	const accept = () => {
		if (++count > 1) return Promise.resolve(null);
		started.resolve();
		return accepted.promise;
	};
	const handle = {
		acceptBidiStream: accept,
		acceptUniStream: accept,
		connectionClosed: () => connectionClosed.promise,
		close() {},
	} as unknown as NativeSessionHandle;
	return {
		handle,
		calls,
		stream,
		started,
		accepted,
		closed,
		connectionClosed,
		count: () => count,
	};
}

function serverReader(session: NativeServerSession, kind: Kind) {
	const streams: ReadableStream<unknown> =
		kind === "bidi"
			? session.incomingBidirectionalStreams
			: session.incomingUnidirectionalStreams;
	return streams.getReader();
}

function nativeSession(
	role: "client" | "server",
	f: ReturnType<typeof pendingAccept>,
) {
	return role === "client"
		? new NativeClientSession(f.handle, Promise.resolve(), f.closed.promise)
		: new NativeServerSession(f.handle, f.closed.promise, WAIT);
}

function nextIncoming(
	session: NativeClientSession | NativeServerSession,
	kind: Kind,
) {
	if (session instanceof NativeClientSession) {
		const streams: AsyncIterable<unknown> =
			kind === "bidi"
				? session.incomingBidirectionalStreams()
				: session.incomingUnidirectionalStreams();
		const iter = streams[Symbol.asyncIterator]();
		return () => nextWithTimeout(iter, WAIT, "incoming stream");
	}
	const reader = serverReader(session, kind);
	return () => readWithTimeout(reader, WAIT, "incoming stream");
}

for (const kind of ["bidi", "uni"] as const) {
	describe(`late native ${kind} accept`, () => {
		for (const role of ["client", "server"] as const) {
			test(`${role} finishes incoming iteration when close wins a pending accept`, async () => {
				const f = pendingAccept();
				const session = nativeSession(role, f);
				const next = nextIncoming(session, kind);
				const pending = next();
				await withTimeout(f.started.promise, WAIT, "entered native accept");
				session.close();
				f.accepted.resolve(f.stream);
				expect((await pending).done).toBe(true);
				expect((await next()).done).toBe(true);
				expect(f.count()).toBe(1);
				expect(f.calls).toEqual([]);
				f.closed.resolve({ code: 0, reason: "" });
				if (role === "client") {
					await withTimeout(session.closed, WAIT, "session close");
					expect(f.calls).toEqual([]);
					f.connectionClosed.resolve();
				}
				await waitFor(
					() => f.calls.length,
					(n) => n > 0,
					WAIT,
					5,
					"late handle disposed",
				);
				expect(f.calls).toEqual(["dispose"]);
			});

			test(`${role} skips native accept when the first read follows close`, async () => {
				const f = pendingAccept();
				const session = nativeSession(role, f);
				session.close();
				const next = nextIncoming(session, kind);
				expect((await next()).done).toBe(true);
				expect(f.count()).toBe(0);
				f.closed.resolve({ code: 0, reason: "" });
				f.connectionClosed.resolve();
			});
		}

		for (const order of [
			"cancel",
			"cancel then close",
			"close then cancel",
		] as const) {
			test(`server ${order} during accept releases the undelivered handle`, async () => {
				const f = pendingAccept();
				const session = new NativeServerSession(
					f.handle,
					f.closed.promise,
					WAIT,
				);
				const reader = serverReader(session, kind);
				const pending = readWithTimeout(reader, WAIT, "incoming stream");
				await withTimeout(f.started.promise, WAIT, "entered native accept");
				if (order === "close then cancel") session.close();
				await withTimeout(reader.cancel(), WAIT, "cancel incoming reader");
				if (order === "cancel then close") session.close();
				f.accepted.resolve(f.stream);
				expect((await pending).done).toBe(true);
				await Bun.sleep(0);
				if (order === "cancel") {
					expect(f.calls).toEqual(
						kind === "bidi"
							? ["stop 0", "reset 0", "dispose"]
							: ["stop 0", "dispose"],
					);
				} else {
					expect(f.calls).toEqual([]);
					f.closed.resolve({ code: 0, reason: "" });
					await waitFor(
						() => f.calls.length,
						(n) => n > 0,
						WAIT,
						5,
						"late handle disposed",
					);
					expect(f.calls).toEqual(["dispose"]);
				}
			});
		}

		test("the browser-shaped client reports an idle close when its pending accept returns a handle", async () => {
			const f = pendingAccept();
			const session = new NativeClientSession(
				f.handle,
				Promise.resolve(),
				f.closed.promise,
			);
			const wt = new WebTransport(session, { strictW3CErrors: true });
			const incoming: ReadableStream<unknown> =
				kind === "bidi"
					? wt.incomingBidirectionalStreams
					: wt.incomingUnidirectionalStreams;
			const reader = incoming.getReader();
			const pending = readWithTimeout(reader, WAIT, "facade incoming stream");
			await withTimeout(f.started.promise, WAIT, "entered native accept");
			f.closed.resolve({ code: 3990, reason: "E_SESSION_IDLE_TIMEOUT" });
			await withTimeout(wt.closed, WAIT, "facade idle close");
			f.accepted.resolve(f.stream);
			await expect(pending).rejects.toMatchObject({
				code: "E_SESSION_IDLE_TIMEOUT",
				name: "InvalidStateError",
			});
			f.connectionClosed.resolve();
		});
	});
}

test("late subscribers see immediate end and closed sessions stop forwarding drain", async () => {
	const f = pendingAccept();
	let drains = 0;
	const session = new NativeServerSession(
		Object.assign(f.handle, {
			drain: () => {
				drains++;
			},
		}),
		f.closed.promise,
		WAIT,
	);
	session.drain();
	expect(drains).toBe(1);
	session.close();
	session.drain();
	expect(drains).toBe(1);
	try {
		for (const kind of ["bidi", "uni"] as const) {
			const reader = serverReader(session, kind);
			expect(
				await withTimeout(reader.closed, WAIT, "late subscriber closed"),
			).toBeUndefined();
		}
	} finally {
		f.closed.resolve({ code: 0, reason: "" });
		f.connectionClosed.resolve();
	}
});
for (const how of ["end", "cancel"] as const) {
	test(`direct uni ${how} destroys the stream and releases its handle`, () => {
		let disposed = 0;
		const stream = new RecvStream({
			handleId: 2,
			nativeHandle: {
				dispose: () => {
					disposed++;
				},
				stopSending() {},
			},
		});
		const owner = stream[WT_DIRECT_READ_OWNER]({
			toError: (e) => e,
			destroyOnCancel: true,
		});
		if (!owner) throw new Error("Missing direct receive owner");
		if (how === "end") owner.onEnd();
		else owner.onCancel(undefined);
		expect(stream.destroyed).toBe(true);
		expect(disposed).toBe(1);
	});
}
test("direct uni release with a waiting reader drains through EOF", async () => {
	const native = { read: async () => null };
	const stream = new RecvStream({ handleId: 3, nativeHandle: native });
	const owner = stream[WT_DIRECT_READ_OWNER]({
		toError: (e) => e,
		destroyOnCancel: true,
	});
	if (!owner) throw new Error("Missing drain owner");
	owner.released = () => true;
	const drain = stream[WT_SESSION_END]();
	expect(drain).toBeInstanceOf(Promise);
	expect(owner.current()).toBe(native);
	owner.onEnd();
	if (!drain) throw new Error("Missing drain");
	await withTimeout(drain, WAIT, "direct read release");
	expect(owner.current()).toBeNull();
});

test("late subscribers cannot keep a delivered receive half live after local close", async () => {
	const f = pendingAccept();
	const session = new NativeServerSession(f.handle, f.closed.promise, WAIT);
	const incoming = session.incomingUnidirectionalStreams.getReader();
	try {
		f.accepted.resolve(f.stream);
		const result = await readWithTimeout(
			incoming,
			WAIT,
			"incoming uni before session end",
		);
		if (result.done) throw new Error("expected uni stream");
		session.close();
		const reader = result.value.getReader();
		await expect(
			readWithTimeout(reader, WAIT, "closed uni"),
		).rejects.toMatchObject({ code: "E_SESSION_CLOSED" });
	} finally {
		f.closed.resolve({ code: 0, reason: "" });
		f.connectionClosed.resolve();
	}
});

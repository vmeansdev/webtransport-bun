import { describe, expect, test } from "bun:test";
import { type CloseInfo, WebTransport } from "../../../src/index.js";
import type { NativeSessionHandle } from "../../../src/native/addon-types.js";
import { NativeClientSession } from "../../../src/native/session/client-session.js";
import { NativeServerSession } from "../../../src/native/session/server-session.js";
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

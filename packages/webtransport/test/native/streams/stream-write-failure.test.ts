import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import type { Duplex, Writable } from "node:stream";
import {
	connect,
	createServer,
	E_BACKPRESSURE_TIMEOUT,
	E_STOP_SENDING,
	E_STREAM_RESET,
	type WebTransportError,
} from "../../../src/index.js";
import { BidiStream, SendStream } from "../../../src/native/streams/streams.js";
import {
	type GeneratedCert,
	generateCertForNames,
} from "../../helpers/certs.js";
import { readWithTimeout } from "../../helpers/harness.js";
import { openWTWithRetry } from "../../helpers/network.js";
import { nativeFailure } from "../../helpers/native-failure.js";
import type { NativeFailure } from "../../../src/native/native-failure.js";

// A failed write (peer STOP_SENDING, or the peer not reading until
// backpressureTimeoutMs) terminates the stream: the send half is reset, the
// queued writes fail, the Node stream is destroyed and closes, and its
// accounting is released.

type ServerSession = Parameters<
	NonNullable<Parameters<typeof createServer>[0]["onSession"]>
>[0];

const WAIT_MS = 5000;
const INSECURE = { tls: { insecureSkipVerify: true } } as const;

let cert: GeneratedCert | null;
beforeAll(() => {
	cert = generateCertForNames(["localhost", "127.0.0.1"]);
});
afterAll(() => cert?.cleanup());

function within<T>(promise: Promise<T>, label: string): Promise<T> {
	return Promise.race([
		promise,
		Bun.sleep(WAIT_MS).then(() => {
			throw new Error(`timed out: ${label}`);
		}),
	]);
}

function deferred<T = void>() {
	let resolve!: (value: T) => void;
	let reject!: (reason: unknown) => void;
	const promise = new Promise<T>((res, rej) => {
		resolve = res;
		reject = rej;
	});
	return { promise, resolve, reject };
}

async function withServer(
	limits: Record<string, number>,
	onSession: (session: ServerSession) => Promise<void>,
	body: (url: string, server: ReturnType<typeof createServer>) => Promise<void>,
): Promise<void> {
	if (!cert) throw new Error("certificate generation failed");
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		limits,
		onSession: (session) => {
			void onSession(session).catch(() => {});
		},
	});
	try {
		await body(`https://127.0.0.1:${server.address.port}/`, server);
	} finally {
		await server.close();
	}
}

async function streamsActiveSettles(
	server: ReturnType<typeof createServer>,
): Promise<number> {
	const deadline = Date.now() + WAIT_MS;
	while (server.metricsSnapshot().streamsActive !== 0 && Date.now() < deadline)
		await Bun.sleep(25);
	return server.metricsSnapshot().streamsActive;
}

/** One write whose callback outcome is returned (never throws). */
function writeOnce(
	stream: Writable,
	chunk: Uint8Array,
): Promise<Error | null | undefined> {
	return new Promise((resolve) => {
		stream.write(chunk, (err) => resolve(err));
	});
}

async function writeUntilError(
	stream: Writable,
	chunk: Uint8Array,
): Promise<Error> {
	const deadline = Date.now() + WAIT_MS;
	while (Date.now() < deadline) {
		const err = await within(writeOnce(stream, chunk), "write callback");
		if (err) return err;
		await Bun.sleep(5);
	}
	throw new Error("no write error before the deadline");
}

function closed(stream: Writable): Promise<void> {
	return new Promise((resolve) => {
		if (stream.closed) resolve();
		else stream.once("close", () => resolve());
	});
}

async function readUntilError(reader: {
	read(): Promise<{ done: boolean }>;
	cancel(reason?: unknown): Promise<void>;
	releaseLock(): void;
}): Promise<unknown> {
	const deadline = Date.now() + WAIT_MS;
	while (Date.now() < deadline) {
		try {
			const next = await readWithTimeout(reader, WAIT_MS, "read until error");
			if (next.done) return new Error("clean EOF instead of an error");
		} catch (err) {
			return err;
		}
	}
	return new Error("no read error before the deadline");
}

async function acceptBidi(session: ServerSession) {
	const reader = session.incomingBidirectionalStreams.getReader();
	const next = await readWithTimeout(reader, WAIT_MS, "server accept bidi");
	reader.releaseLock();
	if (next.done) throw new Error("no incoming bidi stream");
	return next.value;
}

describe("a failed write terminates the stream", () => {
	it("STOP_SENDING on a client Duplex resets, fails queued writes, closes", async () => {
		const stopped = deferred();
		const peerRead = deferred<unknown>();
		await withServer(
			{},
			async (session) => {
				const stream = await acceptBidi(session);
				const reader = stream.readable.getReader();
				await readWithTimeout(reader, WAIT_MS, "server first chunk");
				await reader.cancel(7);
				stopped.resolve();
				// the cancelled reader cannot observe the reset; the server
				// writable closing below proves the stream finished cleanly
				peerRead.resolve(undefined);
				await stream.writable.getWriter().close();
			},
			async (url, server) => {
				const client = await connect(url, INSECURE);
				try {
					const stream: Duplex = await client.createBidirectionalStream();
					stream.on("error", () => {});
					const closedP = closed(stream);
					stream.write(new Uint8Array([1]));
					await within(stopped.promise, "server stopped sending");
					const failure = await writeUntilError(stream, new Uint8Array(1024));
					expect(failure).toMatchObject({
						code: E_STOP_SENDING,
						streamErrorCode: 7,
					});
					const next = await within(
						writeOnce(stream, new Uint8Array([2])),
						"next write callback",
					);
					expect(next).toBeInstanceOf(Error);
					await within(closedP, "close event");
					expect(stream.destroyed).toBe(true);
					await within(peerRead.promise, "peer");
					expect(await streamsActiveSettles(server)).toBe(0);
				} finally {
					client.close();
				}
			},
		);
	}, 30_000);

	it("STOP_SENDING on a SendStream (uni) resets, fails queued writes, closes", async () => {
		const stopped = deferred();
		await withServer(
			{},
			async (session) => {
				const incoming = session.incomingUnidirectionalStreams.getReader();
				const next = await readWithTimeout(
					incoming,
					WAIT_MS,
					"server accept uni",
				);
				if (next.done) throw new Error("no incoming uni stream");
				const reader = next.value.getReader();
				await readWithTimeout(reader, WAIT_MS, "server first uni chunk");
				await reader.cancel(7);
				stopped.resolve();
			},
			async (url, server) => {
				const client = await connect(url, INSECURE);
				try {
					const stream = await client.createUnidirectionalStream();
					stream.on("error", () => {});
					const closedP = closed(stream);
					stream.write(new Uint8Array([1]));
					await within(stopped.promise, "server stopped sending");
					const failure = await writeUntilError(stream, new Uint8Array(1024));
					expect(failure).toMatchObject({
						code: E_STOP_SENDING,
						streamErrorCode: 7,
					});
					const next = await within(
						writeOnce(stream, new Uint8Array([2])),
						"next write callback",
					);
					expect(next).toBeInstanceOf(Error);
					await within(closedP, "close event");
					expect(stream.destroyed).toBe(true);
					expect(await streamsActiveSettles(server)).toBe(0);
				} finally {
					client.close();
				}
			},
		);
	}, 30_000);

	it("backpressure timeout on a server Duplex resets the peer's read", async () => {
		const serverDone = deferred<{
			code: unknown;
			next: unknown;
			destroyed: boolean;
		}>();
		await withServer(
			{ backpressureTimeoutMs: 400 },
			async (session) => {
				try {
					const stream: Duplex = await (
						session as unknown as {
							createBidirectionalStream(): Promise<Duplex>;
						}
					).createBidirectionalStream();
					stream.on("error", () => {});
					const closedP = closed(stream);
					const chunk = new Uint8Array(256 * 1024);
					const failure = await writeUntilError(stream, chunk);
					const next = await within(
						writeOnce(stream, new Uint8Array([2])),
						"next write callback",
					);
					await within(closedP, "server close event");
					serverDone.resolve({
						code: (failure as WebTransportError).code,
						next,
						destroyed: stream.destroyed,
					});
				} catch (err) {
					serverDone.reject(err);
				}
			},
			async (url, server) => {
				const wt = await openWTWithRetry(url, INSECURE);
				try {
					const incoming = wt.incomingBidirectionalStreams.getReader();
					const accepted = await readWithTimeout(
						incoming,
						WAIT_MS,
						"client accept",
					);
					if (accepted.done) throw new Error("no stream");
					const clientReader = accepted.value.readable.getReader();
					// the client does not read until the server write has failed
					const result = await within(serverDone.promise, "server failure");
					expect(result.code).toBe(E_BACKPRESSURE_TIMEOUT);
					expect(result.next).toBeInstanceOf(Error);
					expect(result.destroyed).toBe(true);
					expect(await readUntilError(clientReader)).toMatchObject({
						code: E_STREAM_RESET,
						streamErrorCode: 0,
					});
					expect(await streamsActiveSettles(server)).toBe(0);
				} finally {
					wt.close();
				}
			},
		);
	}, 30_000);

	it("a W3C client writable resets on a failed write and the peer sees it", async () => {
		const accepted = deferred<{
			readable: ReadableStream<Uint8Array>;
			writable: WritableStream<Uint8Array>;
		}>();
		const clientFailed = deferred();
		const peerError = deferred<unknown>();
		await withServer(
			{},
			async (session) => {
				const stream = await acceptBidi(session);
				accepted.resolve(stream);
				// never reads until the client write has failed
				await within(clientFailed.promise, "client failure");
				peerError.resolve(await readUntilError(stream.readable.getReader()));
				// The client's failed write ends only its writable (W3C), so this
				// half is the server's to end before the slot comes back.
				await within(stream.writable.close(), "server close");
			},
			async (url, server) => {
				const wt = await openWTWithRetry(url, {
					...INSECURE,
					limits: { backpressureTimeoutMs: 400 },
				} as never);
				try {
					const stream = await wt.createBidirectionalStream();
					const writer = stream.writable.getWriter();
					const closedFailure = writer.closed.then(
						() => null,
						(e: unknown) => e,
					);
					let failure: unknown = null;
					const deadline = Date.now() + 15_000;
					while (!failure && Date.now() < deadline) {
						try {
							await within(
								writer.write(new Uint8Array(256 * 1024)),
								"client write",
							);
						} catch (err) {
							failure = err;
						}
					}
					expect((failure as WebTransportError).code).toBe(
						E_BACKPRESSURE_TIMEOUT,
					);
					expect(
						(
							(await within(
								closedFailure,
								"writer.closed",
							)) as WebTransportError
						).code,
					).toBe(E_BACKPRESSURE_TIMEOUT);
					await within(writer.abort(9), "writer.abort");
					const serverStream = await within(accepted.promise, "accepted");
					clientFailed.resolve();
					// the server's pending read must see a reset, not hang
					expect(await within(peerError.promise, "peer read")).toMatchObject({
						code: E_STREAM_RESET,
						streamErrorCode: 0,
					});
					void serverStream;
					expect(await streamsActiveSettles(server)).toBe(0);
				} finally {
					wt.close();
				}
			},
		);
	}, 40_000);

	it("control: a normal write and end finishes and closes without error", async () => {
		await withServer(
			{},
			async (session) => {
				const stream = await acceptBidi(session);
				const reader = stream.readable.getReader();
				for (;;) {
					const next = await readWithTimeout(reader, WAIT_MS, "server read");
					if (next.done) break;
				}
				await stream.writable.getWriter().close();
			},
			async (url, server) => {
				const client = await connect(url, INSECURE);
				try {
					const stream: Duplex = await client.createBidirectionalStream();
					let errored: unknown = null;
					stream.on("error", (e) => {
						errored = e;
					});
					stream.resume();
					const closedP = closed(stream);
					const finished = new Promise<void>((r) => stream.once("finish", r));
					expect(
						await writeOnce(stream, new Uint8Array([1, 2, 3])),
					).toBeFalsy();
					stream.end();
					await within(finished, "finish");
					await within(closedP, "close");
					expect(errored).toBeNull();
					expect(await streamsActiveSettles(server)).toBe(0);
				} finally {
					client.close();
				}
			},
		);
	}, 30_000);
});

describe("the reset code of a failed write", () => {
	const stopped = nativeFailure(
		"E_STOP_SENDING: stream stopped by peer (code 7)",
		{ streamErrorCode: 7 },
	);
	function mockHandle(failWith: NativeFailure) {
		const resets: number[] = [];
		return {
			resets,
			handle: {
				write: async () => failWith,
				finishWait: async () => failWith,
				reset: (code: number) => resets.push(code),
				stopSending: () => {},
				dispose: () => {},
				read: async () => null,
			},
		};
	}

	it("echoes the peer's STOP_SENDING code on a Duplex", async () => {
		const { handle, resets } = mockHandle(stopped);
		const stream = new BidiStream({ handleId: 1, nativeHandle: handle });
		stream.on("error", () => {});
		const closedP = closed(stream);
		const err = await within(writeOnce(stream, new Uint8Array([1])), "write");
		expect((err as WebTransportError).code).toBe(E_STOP_SENDING);
		await within(closedP, "close");
		expect(resets).toEqual([7]);
		expect(stream.destroyed).toBe(true);
	});

	it("echoes the peer's STOP_SENDING code on a SendStream", async () => {
		const { handle, resets } = mockHandle(stopped);
		const stream = new SendStream({ handleId: 2, nativeHandle: handle });
		stream.on("error", () => {});
		const closedP = closed(stream);
		const err = await within(writeOnce(stream, new Uint8Array([1])), "write");
		expect((err as WebTransportError).code).toBe(E_STOP_SENDING);
		await within(closedP, "close");
		expect(resets).toEqual([7]);
	});

	it("uses code 0 for a failure that carries no peer code, also on finish", async () => {
		const { handle, resets } = mockHandle(
			nativeFailure("E_BACKPRESSURE_TIMEOUT"),
		);
		const stream = new BidiStream({ handleId: 3, nativeHandle: handle });
		stream.on("error", () => {});
		const closedP = closed(stream);
		const finished = new Promise<Error | null | undefined>((resolve) => {
			stream.end((err?: Error | null) => resolve(err));
		});
		const err = await within(finished, "end callback");
		expect((err as WebTransportError).code).toBe(E_BACKPRESSURE_TIMEOUT);
		await within(closedP, "close");
		expect(resets).toEqual([0]);
	});
});

/**
 * A RESET_STREAM / STOP_SENDING code outside 0..2^32-1 is refused with
 * E_INVALID_ARGUMENT instead of being wrapped by the u32 conversion.
 *
 * Direct calls (WT_RESET / WT_STOP_SENDING, WasmStream.reset/stop) throw before
 * anything changes, so the stream stays usable. W3C abort()/cancel() cannot
 * leave the JS stream usable (the Streams machinery errors or closes it before
 * the sink sees the reason), so there the half is torn down with code 0 and
 * the promise rejects.
 */

import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import type { Duplex } from "node:stream";
import {
	normalizeWasmEndpointOptions,
	WasmStream,
	type WasmTransportManager,
} from "../../src/wasm/api.js";
import {
	connect,
	createServer,
	E_INVALID_ARGUMENT,
	E_STOP_SENDING,
	E_STREAM_RESET,
	WebTransportError,
	WT_RESET,
	WT_STOP_SENDING,
} from "../../src/index.js";
import { type GeneratedCert, generateCertForNames } from "../helpers/certs.js";
import { readWithTimeout } from "../helpers/harness.js";
import { openWTWithRetry } from "../helpers/network.js";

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
	const promise = new Promise<T>((r) => {
		resolve = r;
	});
	return { promise, resolve };
}

async function withServer(
	onSession: (session: ServerSession) => Promise<void>,
	body: (url: string) => Promise<void>,
): Promise<void> {
	if (!cert) throw new Error("certificate generation failed");
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: (session) => {
			void onSession(session).catch(() => {});
		},
	});
	try {
		await body(`https://127.0.0.1:${server.address.port}/`);
	} finally {
		await server.close();
	}
}

async function acceptBidi(session: ServerSession) {
	const reader = session.incomingBidirectionalStreams.getReader();
	const next = await readWithTimeout(reader, WAIT_MS, "server accept bidi");
	reader.releaseLock();
	if (next.done) throw new Error("no incoming bidi stream");
	return next.value;
}

async function readUntilError(reader: {
	read(): Promise<{ done: boolean }>;
	cancel(reason?: unknown): PromiseLike<void>;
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

async function writeUntilError(write: () => Promise<void>): Promise<unknown> {
	const deadline = Date.now() + WAIT_MS;
	while (Date.now() < deadline) {
		try {
			await within(write(), "write until error");
		} catch (err) {
			return err;
		}
		await Bun.sleep(5);
	}
	return new Error("no write error before the deadline");
}

function expectInvalid(err: unknown): void {
	expect(err).toBeInstanceOf(WebTransportError);
	expect((err as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
}

function expectPeerCode(err: unknown, code: string, streamErrorCode: number) {
	expect(err).toBeInstanceOf(WebTransportError);
	const e = err as WebTransportError;
	expect(e.code).toBe(code as WebTransportError["code"]);
	expect(e.streamErrorCode).toBe(streamErrorCode);
}

function thrown(call: () => unknown): unknown {
	try {
		call();
	} catch (err) {
		return err;
	}
	return new Error("did not throw");
}

describe("direct reset/stop calls refuse an out-of-range code and change nothing", () => {
	it("on a client Node stream", async () => {
		const received = deferred<Uint8Array>();
		await withServer(
			async (session) => {
				const stream = await acceptBidi(session);
				const reader = stream.readable.getReader();
				const next = await readWithTimeout(reader, WAIT_MS, "server read");
				if (next.value) received.resolve(next.value);
			},
			async (url) => {
				const client = await connect(url, INSECURE);
				try {
					const stream =
						(await client.createBidirectionalStream()) as Duplex & {
							[WT_RESET](code?: number): void;
							[WT_STOP_SENDING](code?: number): void;
						};
					stream.on("error", () => {});
					for (const bad of [-1, 1.5, 2 ** 32, Number.NaN]) {
						expectInvalid(thrown(() => stream[WT_RESET](bad)));
						expectInvalid(thrown(() => stream[WT_STOP_SENDING](bad)));
					}
					expect(stream.destroyed).toBe(false);
					stream.write(new Uint8Array([7]));
					expect(Array.from(await within(received.promise, "payload"))).toEqual(
						[7],
					);
				} finally {
					client.close();
				}
			},
		);
	}, 30_000);

	it("on a server stream's W3C controls", async () => {
		const checked = deferred<unknown[]>();
		await withServer(
			async (session) => {
				const stream = (await acceptBidi(session)) as Awaited<
					ReturnType<typeof acceptBidi>
				> & {
					[WT_RESET](code?: number): void;
					[WT_STOP_SENDING](code?: number): void;
				};
				const errors = [
					thrown(() => stream[WT_RESET](-1)),
					thrown(() => stream[WT_STOP_SENDING](2 ** 32)),
				];
				const writer = stream.writable.getWriter();
				await writer.write(new Uint8Array([9]));
				checked.resolve(errors);
			},
			async (url) => {
				const client = await connect(url, INSECURE);
				try {
					const stream = await client.createBidirectionalStream();
					stream.on("error", () => {});
					const data = new Promise<Buffer>((resolve) =>
						stream.once("data", resolve),
					);
					stream.write(new Uint8Array([1]));
					for (const err of await within(checked.promise, "server checks")) {
						expectInvalid(err);
					}
					expect(Array.from(await within(data, "server reply"))).toEqual([9]);
				} finally {
					client.close();
				}
			},
		);
	}, 30_000);

	it("on a WasmStream", () => {
		const calls: string[] = [];
		const manager = {
			endpoint: {
				streamReset: (_h: number, code: number) => calls.push(`reset:${code}`),
				streamStop: (_h: number, code: number) => calls.push(`stop:${code}`),
			},
			options: normalizeWasmEndpointOptions({}),
			_releaseStream() {},
		} as unknown as WasmTransportManager;
		const stream = new WasmStream(manager, 1, 4, true, false);
		for (const bad of [-1, 1.5, 2 ** 32]) {
			expectInvalid(thrown(() => stream.reset(bad)));
			expectInvalid(thrown(() => stream.stop(bad)));
		}
		expect(calls).toEqual([]);
		stream.reset(2 ** 32 - 1);
		stream.stop(3);
		expect(calls).toEqual([`reset:${2 ** 32 - 1}`, "stop:3"]);
	});
});

describe("W3C abort()/cancel() with an out-of-range code", () => {
	it("client abort rejects and the peer sees a reset with code 0", async () => {
		const failure = deferred<unknown>();
		await withServer(
			async (session) => {
				const stream = await acceptBidi(session);
				// The reset may overtake the data, so the first read can fail too.
				failure.resolve(await readUntilError(stream.readable.getReader()));
			},
			async (url) => {
				const wt = await openWTWithRetry(url, INSECURE);
				try {
					const stream = await wt.createBidirectionalStream();
					const writer = stream.writable.getWriter();
					await writer.write(new Uint8Array([1]));
					expectInvalid(
						await within(
							writer.abort(-1).then(
								() => new Error("abort resolved"),
								(err: unknown) => err,
							),
							"client abort",
						),
					);
					expectPeerCode(
						await within(failure.promise, "server read error"),
						E_STREAM_RESET,
						0,
					);
				} finally {
					wt.close();
				}
			},
		);
	}, 30_000);

	it("server cancel rejects and the client's next write sees STOP_SENDING 0", async () => {
		const cancelled = deferred<unknown>();
		await withServer(
			async (session) => {
				const stream = await acceptBidi(session);
				const reader = stream.readable.getReader();
				await readWithTimeout(reader, WAIT_MS, "server first chunk");
				cancelled.resolve(
					await reader.cancel({ streamErrorCode: 2 ** 32 }).then(
						() => new Error("cancel resolved"),
						(err: unknown) => err,
					),
				);
			},
			async (url) => {
				const client = await connect(url, INSECURE);
				try {
					const stream = await client.createBidirectionalStream();
					stream.on("error", () => {});
					stream.write(new Uint8Array([1]));
					expectInvalid(await within(cancelled.promise, "server cancel"));
					expectPeerCode(
						await writeUntilError(
							() =>
								new Promise<void>((resolve, reject) =>
									stream.write(new Uint8Array(1024), (err) =>
										err ? reject(err) : resolve(),
									),
								),
						),
						E_STOP_SENDING,
						0,
					);
				} finally {
					client.close();
				}
			},
		);
	}, 30_000);

	it("server abort rejects and the client sees a reset with code 0", async () => {
		const aborted = deferred<unknown>();
		await withServer(
			async (session) => {
				const stream = await acceptBidi(session);
				aborted.resolve(
					await stream.writable.abort({ code: -5 }).then(
						() => new Error("abort resolved"),
						(err: unknown) => err,
					),
				);
			},
			async (url) => {
				const wt = await openWTWithRetry(url, INSECURE);
				try {
					const stream = await wt.createBidirectionalStream();
					const writer = stream.writable.getWriter();
					await writer.write(new Uint8Array([1]));
					expectInvalid(await within(aborted.promise, "server abort"));
					expectPeerCode(
						await readUntilError(stream.readable.getReader()),
						E_STREAM_RESET,
						0,
					);
				} finally {
					wt.close();
				}
			},
		);
	}, 30_000);
});

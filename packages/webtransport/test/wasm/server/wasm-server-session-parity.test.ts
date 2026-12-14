import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createWasmServer,
	type WasmSession,
} from "../../../src/wasm/api.js";
import { toWasmServerSession } from "../../../src/wasm/server/wasm-server-session.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import {
	nextWithTimeout,
	readWithTimeout,
	waitFor,
	withTimeout,
} from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const DATAGRAM_TIMEOUT_MS = 5000;

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

let portCursor = 0;
function pair() {
	portCursor += 1;
	return {
		serverAddr: { address: "127.0.0.1", port: 4600 + portCursor },
		clientAddr: { address: "127.0.0.1", port: 5600 + portCursor },
	};
}

async function connectedPair() {
	const { serverAddr, clientAddr } = pair();
	const relay = new InMemoryRelay();
	let accepted: WasmSession | null = null;
	const server = createWasmServer(
		wasm,
		relay.endpoint(serverAddr),
		(s: WasmSession) => {
			accepted = s;
		},
		`${serverAddr.address}:${serverAddr.port}`,
		`${clientAddr.address}:${clientAddr.port}`,
	);
	const { session, manager } = await connectWasm(
		wasm,
		relay.endpoint(clientAddr),
		"localhost",
		`${clientAddr.address}:${clientAddr.port}`,
		`${serverAddr.address}:${serverAddr.port}`,
	);
	await session.ready;
	await withTimeout(
		(async () => {
			while (accepted === null) await Bun.sleep(5);
		})(),
		5000,
		"wasm server accepted a session",
	);
	return {
		server,
		serverSession: accepted as unknown as WasmSession,
		clientSession: session,
		cleanup: () => {
			manager.close();
			server.close();
		},
	};
}

describe("WasmServerSession native-shaped surface", () => {
	test("exposes id and peer like native ServerSession", () => {
		const fake = {
			sessionId: 7n,
			peer: { ip: "127.0.0.1", port: 4433 },
		} as unknown as WasmSession;
		const ss = toWasmServerSession(fake);
		expect(ss.id).toBe("7");
		expect(ss.sessionId).toBe(7n);
		expect(ss.peer).toEqual({ ip: "127.0.0.1", port: 4433 });
	});

	test("stream callback receives the original stream and claims the callback surface", () => {
		const stream = {};
		let delivered: unknown;
		const facade = toWasmServerSession({
			onIncomingStream(cb: (value: unknown) => void) {
				cb(stream);
			},
		} as unknown as WasmSession);
		facade.onIncomingStream((value) => {
			delivered = value;
		});
		expect(delivered).toBe(stream);
		expect(() => facade.incomingBidirectionalStreams).toThrow(
			expect.objectContaining({ code: "E_INVALID_ARGUMENT" }),
		);
	});

	test.skipIf(!wasmAvailable)(
		"incomingDatagrams yields datagrams sent by the client",
		async () => {
			const { serverSession, clientSession, cleanup } = await connectedPair();
			try {
				const facade = toWasmServerSession(serverSession);
				const received: Uint8Array[] = [];
				const iter = facade.incomingDatagrams()[Symbol.asyncIterator]();
				const pump = (async () => {
					try {
						while (received.length < 2) {
							const next = await nextWithTimeout(
								iter,
								DATAGRAM_TIMEOUT_MS,
								"wasm server session incoming datagram",
							);
							if (next.done) return;
							received.push(next.value.slice());
						}
					} finally {
						await iter.return?.();
					}
				})();

				await clientSession.sendDatagram(Uint8Array.of(1, 2, 3));
				await clientSession.sendDatagram(Uint8Array.of(4, 5));
				await withTimeout(pump, 5000, "server drained two datagrams");

				expect(received[0]).toEqual(Uint8Array.of(1, 2, 3));
				expect(received[1]).toEqual(Uint8Array.of(4, 5));
			} finally {
				cleanup();
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"createBidirectionalStream returns a W3C readable/writable pair, not a Node duplex",
		async () => {
			const { serverSession, cleanup } = await connectedPair();
			try {
				const facade = toWasmServerSession(serverSession);
				const stream = await facade.createBidirectionalStream();
				// The native Duplex exposes booleans here; the portable contract
				// requires real Web Streams on both halves.
				expect(stream.readable).toBeInstanceOf(ReadableStream);
				expect(stream.writable).toBeInstanceOf(WritableStream);
			} finally {
				cleanup();
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"getStats reports real counters after traffic",
		async () => {
			const { serverSession, clientSession, cleanup } = await connectedPair();
			try {
				const facade = toWasmServerSession(serverSession);
				await clientSession.sendDatagram(new Uint8Array(64));
				const stats = await facade.getStats();
				expect(stats.bytesReceived).toBeGreaterThan(0);
				expect(stats.bytesSent).toBeGreaterThan(0);
			} finally {
				cleanup();
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"getStats counts the datagrams dropped for a reader that never reads",
		async () => {
			const { server, serverSession, clientSession, cleanup } =
				await connectedPair();
			try {
				const facade = toWasmServerSession(serverSession);
				facade.incomingDatagrams();
				for (let i = 0; i < 600; i++)
					await clientSession.sendDatagram(new Uint8Array(100));
				let dropped = -1;
				const deadline = Date.now() + DATAGRAM_TIMEOUT_MS;
				while (Date.now() < deadline) {
					await Bun.sleep(50);
					const now = server.metricsSnapshot().datagramsDropped;
					if (now > 0 && now === dropped) break;
					dropped = now;
				}
				expect(dropped).toBeGreaterThan(0);
				const stats = await facade.getStats();
				expect(stats.datagrams).toEqual({ droppedIncoming: dropped });
			} finally {
				cleanup();
			}
		},
	);

	for (const kind of ["bidi", "uni"] as const) {
		test.skipIf(!wasmAvailable)(
			`cancelling incoming ${kind} before the first read releases queued and later streams and keeps the other kind readable`,
			async () => {
				const { serverSession, clientSession, cleanup } = await connectedPair();
				try {
					const facade = toWasmServerSession(serverSession);
					const open = () =>
						kind === "bidi"
							? clientSession.createBidirectionalStream()
							: clientSession.createUnidirectionalStream();
					const openCount = () => serverSession.metricsSnapshot().streamsActive;
					const sendAndObserveStop = async () => {
						const stream = open();
						const stopped = new Promise<number>((resolve) =>
							stream.onStopped(resolve),
						);
						await withTimeout(
							stream.writeAll(Uint8Array.of(1)),
							2000,
							"announce incoming stream",
						);
						return { stopped };
					};
					const queued = await sendAndObserveStop();
					await waitFor(
						openCount,
						(n) => n === 1,
						2000,
						5,
						"stream queued before cancel",
					);
					const cancelled =
						kind === "bidi"
							? facade.incomingBidirectionalStreams
							: facade.incomingUnidirectionalStreams;
					await cancelled.cancel();
					expect(
						await withTimeout(queued.stopped, 2000, "queued stream stopped"),
					).toBe(0);
					const late = await sendAndObserveStop();
					expect(
						await withTimeout(late.stopped, 2000, "later stream stopped"),
					).toBe(0);
					await waitFor(
						openCount,
						(n) => n === 0,
						2000,
						5,
						"cancelled stream slots released",
					);

					const sibling =
						kind === "bidi"
							? clientSession.createUnidirectionalStream()
							: clientSession.createBidirectionalStream();
					await withTimeout(
						sibling.writeAll(Uint8Array.of(42)),
						2000,
						"sibling write",
					);
					const readable =
						kind === "bidi"
							? (
									await readWithTimeout(
										facade.incomingUnidirectionalStreams.getReader(),
										2000,
										"incoming uni",
									)
								).value
							: (
									await readWithTimeout(
										facade.incomingBidirectionalStreams.getReader(),
										2000,
										"incoming bidi",
									)
								).value?.readable;
					if (!readable)
						throw new Error("sibling stream ended before delivery");
					expect(
						(await readWithTimeout(readable.getReader(), 2000, "sibling bytes"))
							.value,
					).toEqual(Uint8Array.of(42));
				} finally {
					cleanup();
				}
			},
		);
	}

	test.skipIf(!wasmAvailable)(
		"mixing the deprecated callbacks with the W3C surface reports E_INVALID_ARGUMENT",
		async () => {
			const { serverSession, cleanup } = await connectedPair();
			try {
				const viaCallback = toWasmServerSession(serverSession);
				viaCallback.onDatagram(() => {});
				expect(() => viaCallback.incomingDatagrams()).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "WebTransportError",
						message: expect.stringMatching(/mutually exclusive/),
					}),
				);

				const viaWeb = toWasmServerSession(serverSession, {
					strictW3CErrors: true,
				});
				viaWeb.incomingDatagrams();
				expect(() => viaWeb.onIncomingStream(() => {})).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "TypeError",
					}),
				);
				expect(() => viaWeb.onDatagram(() => {})).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "TypeError",
						message: expect.stringMatching(/already in use/),
					}),
				);
			} finally {
				cleanup();
			}
		},
	);
});

describe("toWasmServerSession options", () => {
	const fake = {
		sessionId: 7n,
		peer: { ip: "127.0.0.1", port: 4433 },
	} as unknown as WasmSession;
	const refusal = (options: unknown): unknown => {
		try {
			toWasmServerSession(fake, options as never);
			return "accepted";
		} catch (error) {
			const { code, message } = error as { code?: string; message: string };
			return { code, message };
		}
	};
	const invalid = (message: string) => ({
		code: "E_INVALID_ARGUMENT",
		message: `E_INVALID_ARGUMENT: ${message}`,
	});

	// Checked when called, as `/portable` checks its `wasmOptions` at startup,
	// not on the first stream the session opens.
	test("refuses what the facade refuses, when called", () => {
		expect(refusal({ strictW3CErrors: 1 })).toEqual(
			invalid("strictW3CErrors must be a boolean"),
		);
		expect(refusal({ datagramsReadableType: "Bytes" })).toEqual(
			invalid(
				'datagramsReadableType must be "bytes" or "default", got "Bytes"',
			),
		);
		for (const key of ["certHashBase64", "congestionControl", "tls"]) {
			expect(refusal({ [key]: "x" })).toEqual(
				invalid(
					`${key} cannot apply to an existing session; pass it when connecting`,
				),
			);
		}
	});

	test("refuses null, non-objects and unknown keys like every package option", () => {
		expect(refusal(null)).toEqual(invalid("options must not be null"));
		expect(refusal(5)).toEqual(invalid("options must be an object"));
		expect(refusal({ bogus: 1 })).toEqual(invalid('unknown option "bogus"'));
		expect(refusal({ strictW3CErrors: null })).toEqual(
			invalid("strictW3CErrors must not be null"),
		);
		expect(refusal({ strictW3CErrors: true })).toBe("accepted");
		expect(refusal(undefined)).toBe("accepted");
	});
});

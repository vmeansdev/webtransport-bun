import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createWasmServer,
	type WasmSession,
} from "../../../src/wasm/api.js";
import {
	toWasmServerSession,
	WasmServerSession,
} from "../../../src/wasm/server/wasm-server-session.js";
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
	const cleanup = () =>
		withTimeout(
			Promise.all([manager.close(), server.close()]),
			5000,
			"server pair close",
		);
	try {
		await withTimeout(session.ready, 5000, "client ready");
		await waitFor(
			() => accepted,
			(s) => s !== null,
			5000,
			5,
			"wasm server accepted a session",
		);
	} catch (error) {
		await cleanup();
		throw error;
	}
	return {
		server,
		serverSession: accepted as unknown as WasmSession,
		clientSession: session,
		cleanup,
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
				await cleanup();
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
				await cleanup();
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"getStats reports real counters after traffic",
		async () => {
			const { serverSession, clientSession, cleanup } = await connectedPair();
			try {
				const facade = toWasmServerSession(serverSession);
				const old = await facade.getStats();
				const next = nextWithTimeout(
					facade.incomingDatagrams()[Symbol.asyncIterator](),
					2000,
					"server read",
				);
				const inbound = new Uint8Array(64).fill(17);
				await withTimeout(
					clientSession.sendDatagram(inbound),
					2000,
					"client datagram",
				);
				expect((await next).value).toEqual(inbound);
				const later = await facade.getStats();
				expect(
					later.bytesReceived,
					"server inbound byte growth",
				).toBeGreaterThanOrEqual(old.bytesReceived + 64);
				const reply = Promise.withResolvers<Uint8Array>();
				clientSession.onDatagram((d) => reply.resolve(d.slice()));
				const outbound = new Uint8Array(83).fill(93);
				await withTimeout(
					facade.sendDatagram(outbound),
					2000,
					"server response",
				);
				expect(await withTimeout(reply.promise, 2000, "client read")).toEqual(
					outbound,
				);
				const sent = await facade.getStats();
				expect(
					sent.bytesSent,
					"server outbound byte growth",
				).toBeGreaterThanOrEqual(later.bytesSent + 83);
			} finally {
				await cleanup();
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
				// PARITY_MATRIX.md, incomingDatagrams: 256 items, 256 KiB, HWM zero.
				// Keep the entire offer below the byte cap so only the item cap applies.
				for (let i = 0; i < 600; i++) {
					const packet = new Uint8Array(100);
					new DataView(packet.buffer).setUint16(0, i);
					await clientSession.sendDatagram(packet);
				}
				await waitFor(
					() => serverSession.metricsSnapshot().datagramsIn,
					(n) => n === 600,
					DATAGRAM_TIMEOUT_MS,
					5,
					"all 600 incoming datagrams",
				);
				const dropped = server.metricsSnapshot().datagramsDropped;
				expect(dropped, "600 received less 256 kept").toBe(600 - 256);
				const stats = await facade.getStats();
				expect(stats.datagrams).toEqual({ droppedIncoming: 600 - 256 });
				const iter = facade.incomingDatagrams()[Symbol.asyncIterator]();
				const retained: number[] = [];
				for (let i = 0; i < 256; i++) {
					const next = await nextWithTimeout(iter, 1000, "retained datagram");
					if (next.done) throw new Error("retained datagrams ended early");
					retained.push(
						new DataView(
							next.value.buffer,
							next.value.byteOffset,
							next.value.byteLength,
						).getUint16(0),
					);
				}
				expect(retained, "newest datagrams retained in order").toEqual(
					Array.from({ length: 256 }, (_, i) => 344 + i),
				);
				await iter.return?.();
			} finally {
				await cleanup();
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
					await cleanup();
				}
			},
		);
	}

	test.skipIf(!wasmAvailable)(
		"callback ownership survives attempts to rewrap the same session",
		async () => {
			const { serverSession, clientSession, cleanup } = await connectedPair();
			try {
				const owner = toWasmServerSession(serverSession);
				const other = new WasmServerSession(owner.unwrap(), {
					strictW3CErrors: true,
				});
				const received = Promise.withResolvers<Uint8Array>();
				owner.onDatagram((bytes) => received.resolve(bytes.slice()));
				expect(
					() => other.incomingDatagrams(),
					"callback owner survives rewrap",
				).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "TypeError",
						message: expect.stringMatching(/mutually exclusive/),
					}),
				);
				expect(() => owner.incomingDatagrams()).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "WebTransportError",
						message: expect.stringMatching(/mutually exclusive/),
					}),
				);
				expect(() => other.incomingBidirectionalStreams).toThrow(
					expect.objectContaining({ code: "E_INVALID_ARGUMENT" }),
				);
				await withTimeout(
					clientSession.sendDatagram(Uint8Array.of(42)),
					2000,
					"callback datagram",
				);
				expect(
					await withTimeout(
						received.promise,
						2000,
						"original callback delivery",
					),
				).toEqual(Uint8Array.of(42));
			} finally {
				await cleanup();
			}
		},
	);
	test.skipIf(!wasmAvailable)(
		"web ownership survives callback attempts across wrappers and isolates sessions",
		async () => {
			const first = await connectedPair();
			try {
				const owner = toWasmServerSession(first.serverSession, {
					strictW3CErrors: true,
				});
				const other = new WasmServerSession(owner.unwrap());
				const incoming = owner.incomingDatagrams();
				expect(
					() => other.onDatagram(() => {}),
					"web owner survives rewrap",
				).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "WebTransportError",
					}),
				);
				expect(() => owner.onIncomingStream(() => {})).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "TypeError",
					}),
				);
				expect(() => owner.onDatagram(() => {})).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "TypeError",
						message: expect.stringMatching(/already in use/),
					}),
				);
				expect(() => other.onIncomingStream(() => {})).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "WebTransportError",
					}),
				);
				const same = toWasmServerSession(first.serverSession, {
					strictW3CErrors: true,
					datagramsReadableType: "default",
				});
				expect(
					same.incomingDatagrams(),
					"compatible wrappers share the consumer",
				).toBe(incoming);
				expect(same.incomingBidirectionalStreams).toBe(
					owner.incomingBidirectionalStreams,
				);
				const bytes = toWasmServerSession(first.serverSession, {
					strictW3CErrors: true,
					datagramsReadableType: "bytes",
				});
				expect(
					() => bytes.incomingDatagrams(),
					"incompatible datagram mode refused",
				).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "TypeError",
					}),
				);
				expect(() => other.incomingDatagrams()).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "WebTransportError",
					}),
				);
				const second = await connectedPair();
				try {
					const independent = toWasmServerSession(second.serverSession);
					expect(independent.sessionId).toBe(owner.sessionId);
					const received = Promise.withResolvers<Uint8Array>();
					independent.onDatagram((d) => received.resolve(d.slice()));
					await withTimeout(
						second.clientSession.sendDatagram(Uint8Array.of(9)),
						2000,
						"other session datagram",
					);
					expect(
						await withTimeout(received.promise, 2000, "independent callback"),
					).toEqual(Uint8Array.of(9));
				} finally {
					await second.cleanup();
				}
				const reader = incoming[Symbol.asyncIterator]();
				await withTimeout(
					first.clientSession.sendDatagram(Uint8Array.of(37)),
					2000,
					"owner datagram",
				);
				expect(
					(await nextWithTimeout(reader, 2000, "web reader still owns stream"))
						.value,
				).toEqual(Uint8Array.of(37));
				const end = nextWithTimeout(reader, 2000, "original reader closes");
				same.close();
				expect((await end).done).toBe(true);
				await withTimeout(owner.closed, 2000, "original owner closed");
				expect(same.closed).toBe(owner.closed);
			} finally {
				await first.cleanup();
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

import { describe, expect, test } from "bun:test";
import {
	normalizeWasmEndpointOptions,
	WasmTransportManager,
} from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import {
	DIRECT_SOCKETS_MAX_PENDING_WRITE_BYTES,
	DIRECT_SOCKETS_MAX_PENDING_WRITES,
	DirectSocketsUdpTransport,
} from "../../src/wasm/transport/direct-sockets.js";
import { fakeModuleWithHostTokens } from "../helpers/wasm-limits-setup.js";

type Deferred = {
	resolve: () => void;
	reject: (error: Error) => void;
};

type FakeSocketState = {
	deferred: Deferred[];
	writes: Array<{ data: Uint8Array }>;
	closed: boolean;
	cancel?: () => Promise<void>;
	abort?: () => Promise<void>;
	releaseSocket?: () => Promise<void>;
	writerReleased?: boolean;
	socketClosed?: Promise<void>;
};

function installFakeSocket(state: FakeSocketState): unknown {
	const prior = (globalThis as { UDPSocket?: unknown }).UDPSocket;
	(globalThis as { UDPSocket?: unknown }).UDPSocket = class {
		closed = state.socketClosed;
		opened = Promise.resolve({
			readable: new ReadableStream<never>({ cancel: () => state.cancel?.() }),
			writable: {
				getWriter: () => ({
					desiredSize: 1,
					ready: Promise.resolve(),
					write: (message: { data: Uint8Array }) => {
						state.writes.push(message);
						return new Promise<void>((resolve, reject) => {
							state.deferred.push({
								resolve,
								reject,
							});
						});
					},
					abort: async (reason?: unknown) => {
						if (state.abort) await state.abort();
						for (const pending of state.deferred.splice(0)) {
							pending.reject(
								reason instanceof Error
									? reason
									: new Error("fake socket aborted"),
							);
						}
					},
					releaseLock: () => {
						state.writerReleased = true;
					},
				}),
			} as unknown as WritableStream<unknown>,
		});

		async close(): Promise<void> {
			if (state.releaseSocket) await state.releaseSocket();
			state.closed = true;
			for (const pending of state.deferred.splice(0)) {
				pending.reject(new Error("fake socket closed"));
			}
		}
	};
	return prior;
}

async function waitFor(
	predicate: () => boolean,
	label: string,
	timeoutMs = 1000,
): Promise<void> {
	const deadline = Date.now() + timeoutMs;
	while (!predicate()) {
		if (Date.now() >= deadline) throw new Error(`timed out: ${label}`);
		await Bun.sleep(1);
	}
}

describe("Direct Sockets UDP backpressure", () => {
	test("bounds pending count/bytes and drains without fire-and-forget writes", async () => {
		const state: FakeSocketState = { deferred: [], writes: [], closed: false };
		const prior = installFakeSocket(state);
		try {
			const transport = await DirectSocketsUdpTransport.connect(
				"127.0.0.1",
				4433,
			);
			let writableNotifications = 0;
			transport.onWritable(() => {
				writableNotifications += 1;
			});

			const payload = Uint8Array.of(7);
			for (let i = 0; i < DIRECT_SOCKETS_MAX_PENDING_WRITES; i += 1) {
				transport.send(payload, { address: "127.0.0.1", port: 4433 });
			}
			// A one-byte overflow isolates count from the independent byte cap.
			transport.send(payload, { address: "127.0.0.1", port: 4433 });
			payload[0] = 99;

			await waitFor(() => state.writes.length === 1, "first UDP write");
			expect(transport.pendingWriteCount).toBe(
				DIRECT_SOCKETS_MAX_PENDING_WRITES,
			);
			expect(transport.pendingWriteBytes).toBe(
				DIRECT_SOCKETS_MAX_PENDING_WRITES,
			);
			expect(transport.droppedWriteCount).toBe(1);
			expect(state.writes[0]?.data).toEqual(Uint8Array.of(7));

			for (let i = 0; i < DIRECT_SOCKETS_MAX_PENDING_WRITES; i++) {
				await waitFor(() => state.deferred.length > 0, "pending UDP writer");
				state.deferred.shift()?.resolve();
				await Bun.sleep(0);
			}
			expect(transport.pendingWriteCount).toBe(0);
			expect(transport.pendingWriteBytes).toBe(0);
			expect(state.writes).toHaveLength(DIRECT_SOCKETS_MAX_PENDING_WRITES);
			expect(writableNotifications).toBeGreaterThan(0);
			// At most one wake per settled write plus one at drain completion.
			// Restarting an empty drain recursively emits spurious callbacks.
			expect(writableNotifications).toBeLessThanOrEqual(
				DIRECT_SOCKETS_MAX_PENDING_WRITES + 1,
			);

			await transport.close();
			expect(state.closed).toBe(true);
		} finally {
			if (prior === undefined) {
				(globalThis as { UDPSocket?: unknown }).UDPSocket = undefined;
			} else {
				(globalThis as { UDPSocket?: unknown }).UDPSocket = prior;
			}
		}
	});

	test("the byte cap rejects a single excess byte with count capacity still available", async () => {
		const state: FakeSocketState = { deferred: [], writes: [], closed: false };
		const prior = installFakeSocket(state);
		try {
			const dest = { address: "127.0.0.1", port: 4433 };
			const transport = await DirectSocketsUdpTransport.connect(
				dest.address,
				dest.port,
			);
			try {
				transport.send(Uint8Array.of(1), dest);
				transport.send(
					new Uint8Array(DIRECT_SOCKETS_MAX_PENDING_WRITE_BYTES - 1),
					dest,
				);
				expect(transport.pendingWriteBytes).toBe(4_194_304);
				expect(transport.droppedWriteCount).toBe(0);
				transport.send(Uint8Array.of(2), dest);
				expect(transport.pendingWriteCount).toBe(2);
				expect(transport.pendingWriteBytes).toBe(4_194_304);
				expect(transport.droppedWriteCount).toBe(1);
				await waitFor(
					() => state.deferred.length === 1,
					"active byte-cap write",
				);
				state.deferred.shift()?.resolve();
				await waitFor(
					() => transport.pendingWriteCount === 1,
					"return one byte",
				);
				transport.send(Uint8Array.of(3), dest);
				expect(transport.pendingWriteBytes).toBe(4_194_304);
				expect(transport.droppedWriteCount).toBe(1);
			} finally {
				await transport.close();
			}
			expect(transport.pendingWriteBytes).toBe(0);
		} finally {
			(globalThis as { UDPSocket?: unknown }).UDPSocket = prior;
		}
	});

	test("settled writer failures release the pending budget", async () => {
		const state: FakeSocketState = { deferred: [], writes: [], closed: false };
		const prior = installFakeSocket(state);
		try {
			const transport = await DirectSocketsUdpTransport.connect(
				"127.0.0.1",
				4433,
			);
			transport.send(Uint8Array.of(1, 2), {
				address: "127.0.0.1",
				port: 4433,
			});
			await waitFor(() => state.deferred.length === 1, "failed UDP write");
			state.deferred.shift()?.reject(new Error("transient writer failure"));
			await waitFor(() => transport.pendingWriteCount === 0, "released budget");
			expect(transport.pendingWriteBytes).toBe(0);
			expect(transport.droppedWriteCount).toBe(1);

			transport.send(Uint8Array.of(3), {
				address: "127.0.0.1",
				port: 4433,
			});
			await waitFor(() => state.deferred.length === 1, "recovered UDP write");
			state.deferred.shift()?.resolve();
			await waitFor(
				() => transport.pendingWriteCount === 0,
				"drained recovery",
			);
			await transport.close();
		} finally {
			if (prior === undefined) {
				(globalThis as { UDPSocket?: unknown }).UDPSocket = undefined;
			} else {
				(globalThis as { UDPSocket?: unknown }).UDPSocket = prior;
			}
		}
	});

	test("close clears pending writes without corrupting byte accounting", async () => {
		const state: FakeSocketState = { deferred: [], writes: [], closed: false };
		const prior = installFakeSocket(state);
		try {
			const transport = await DirectSocketsUdpTransport.connect(
				"127.0.0.1",
				4433,
			);
			transport.send(Uint8Array.of(1, 2, 3), {
				address: "127.0.0.1",
				port: 4433,
			});
			await waitFor(() => state.deferred.length === 1, "closing UDP write");
			await transport.close();
			expect(transport.pendingWriteCount).toBe(0);
			expect(transport.pendingWriteBytes).toBe(0);
			expect(state.closed).toBe(true);
		} finally {
			if (prior === undefined) {
				(globalThis as { UDPSocket?: unknown }).UDPSocket = undefined;
			} else {
				(globalThis as { UDPSocket?: unknown }).UDPSocket = prior;
			}
		}
	});
	test("manager close flushes earlier writes and its final packet in order before releasing the socket", async () => {
		let release!: () => void;
		let releaseCalled = 0;
		let cancelled = false;
		let aborted = false;
		const state: FakeSocketState = {
			deferred: [],
			writes: [],
			closed: false,
			cancel: () => {
				cancelled = true;
				return new Promise<void>(() => {});
			},
			abort: async () => {
				aborted = true;
				throw new Error("already aborted");
			},
			releaseSocket: () => {
				releaseCalled++;
				return new Promise<void>((resolve) => {
					release = resolve;
				});
			},
		};
		const prior = installFakeSocket(state);
		try {
			const transport = await DirectSocketsUdpTransport.bind("127.0.0.1", 4433);
			const dest = { address: "127.0.0.1", port: 5544 };
			const wasm = fakeModuleWithHostTokens(new Set());
			let finalPacket = false;
			wasm.wt_close_all = () => {
				finalPacket = true;
			};
			wasm.wt_poll_transmits = () => {
				if (!finalPacket) return new Uint8Array();
				finalPacket = false;
				const peer = new TextEncoder().encode("127.0.0.1:5544");
				return Uint8Array.of(peer.length, ...peer, 1, 0, 0, 0, 3);
			};
			const manager = WasmTransportManager.create(
				wasm,
				transport,
				true,
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				null,
				normalizeWasmEndpointOptions(),
			);
			manager.ownTransport(transport);
			for (const n of [1, 2]) transport.send(Uint8Array.of(n), dest);
			const closing = manager.close();
			expect(manager.close()).toBe(closing);
			transport.send(Uint8Array.of(4), dest);
			for (const expected of [1, 2, 3]) {
				await waitFor(() => state.deferred.length > 0, "queued packet");
				expect(state.writes.at(-1)?.data).toEqual(Uint8Array.of(expected));
				expect(releaseCalled).toBe(0);
				state.deferred.shift()!.resolve();
			}
			await waitFor(() => releaseCalled === 1, "socket release");
			expect([cancelled, aborted, state.writerReleased, state.closed]).toEqual([
				true,
				true,
				true,
				false,
			]);
			let done = false;
			closing.then(() => {
				done = true;
			});
			await Bun.sleep(0);
			expect(done).toBe(false);
			release();
			await closing;
			expect(state.closed).toBe(true);
			expect(transport.droppedWriteCount).toBe(0);
			expect(state.writes).toHaveLength(3);
		} finally {
			(globalThis as { UDPSocket?: unknown }).UDPSocket = prior;
		}
	});

	test("a stalled write drains for one second, drops each remaining packet once and still releases the socket", async () => {
		const state: FakeSocketState = { deferred: [], writes: [], closed: false };
		const prior = installFakeSocket(state);
		try {
			const transport = await DirectSocketsUdpTransport.connect(
				"127.0.0.1",
				4433,
			);
			const dest = { address: "127.0.0.1", port: 4433 };
			transport.send(Uint8Array.of(1), dest);
			transport.send(Uint8Array.of(2), dest);
			const closing = transport.close({ drain: true });
			await expect(closing).rejects.toMatchObject({
				code: "E_BACKPRESSURE_TIMEOUT",
				message: expect.stringContaining("1000ms"),
			});
			expect(state.closed).toBe(true);
			expect(state.writes).toHaveLength(1);
			expect([
				transport.pendingWriteCount,
				transport.pendingWriteBytes,
				transport.droppedWriteCount,
			]).toEqual([0, 0, 2]);
		} finally {
			(globalThis as { UDPSocket?: unknown }).UDPSocket = prior;
		}
	});

	test("a socket release rejection reaches every closer even when stream cancellation fails", async () => {
		const state: FakeSocketState = {
			deferred: [],
			writes: [],
			closed: false,
			cancel: async () => {
				throw new Error("already cancelled");
			},
			abort: () => new Promise<void>(() => {}),
			releaseSocket: async () => {
				throw new Error("port still bound");
			},
		};
		const prior = installFakeSocket(state);
		try {
			const transport = await DirectSocketsUdpTransport.bind("127.0.0.1", 4433);
			const closing = transport.close();
			expect(transport.close()).toBe(closing);
			await expect(closing).rejects.toMatchObject({
				code: "E_INTERNAL",
				message: expect.stringContaining("port still bound"),
			});
			expect(state.writerReleased).toBe(true);
			expect(state.closed).toBe(false);
		} finally {
			(globalThis as { UDPSocket?: unknown }).UDPSocket = prior;
		}
	});
	test("a socket that already signalled closed can be disposed repeatedly", async () => {
		const state: FakeSocketState = {
			deferred: [],
			writes: [],
			closed: true,
			socketClosed: Promise.resolve(),
			releaseSocket: async () => {
				throw new Error("already closed");
			},
		};
		const prior = installFakeSocket(state);
		try {
			const transport = await DirectSocketsUdpTransport.bind("127.0.0.1", 4433);
			await transport.close();
			await transport.close();
			expect(state.writerReleased).toBe(true);
		} finally {
			(globalThis as { UDPSocket?: unknown }).UDPSocket = prior;
		}
	});
});

for (const mode of ["connect", "bind"] as const) {
	for (const kind of ["Buffer", "Uint8Array"] as const) {
		function sample() {
			const bytes = [90, 1, 2, 91];
			return (
				kind === "Buffer" ? Buffer.from(bytes) : Uint8Array.from(bytes)
			).subarray(1, 3);
		}
		test(`Direct Sockets ${mode} snapshots queued ${kind} views`, async () => {
			const state: FakeSocketState = {
				deferred: [],
				writes: [],
				closed: false,
			};
			const prior = installFakeSocket(state);
			let transport: DirectSocketsUdpTransport | undefined;
			try {
				const t = (transport = await DirectSocketsUdpTransport[mode](
					"127.0.0.1",
					4433,
				));
				const dest = { address: "127.0.0.1", port: 4433 };
				t.send(Uint8Array.of(0), dest);
				await waitFor(() => state.deferred.length === 1, "blocked writer");
				const input = sample();
				t.send(input, dest);
				input[0] = 99;
				expect(t.pendingWriteCount).toBe(2);
				expect(t.pendingWriteBytes).toBe(3);
				state.deferred.shift()?.resolve();
				await waitFor(() => state.writes.length === 2, "second packet");
				const msg = state.writes[1]!;
				expect(msg).toEqual({
					data: Uint8Array.of(1, 2),
					...(mode === "bind"
						? { remoteAddress: dest.address, remotePort: dest.port }
						: {}),
				});
				msg.data[1] = 88;
				expect(input[1]).toBe(2);
				state.deferred.shift()?.resolve();
				await waitFor(() => t.pendingWriteCount === 0, "drained writer");
				expect(t.pendingWriteBytes).toBe(0);
				expect(t.droppedWriteCount).toBe(0);
			} finally {
				(globalThis as { UDPSocket?: unknown }).UDPSocket = prior;
				await transport?.close();
			}
		});
		test(`Bun UDP ${mode} owns received ${kind} views`, async () => {
			const prior = Bun.udpSocket;
			type Callback = (
				socket: unknown,
				data: Uint8Array,
				port: number,
				address: string,
			) => void;
			let deliver!: Callback;
			const socket = {
				close() {},
				send() {
					return true;
				},
			};
			let transport: BunUdpTransport | undefined;
			try {
				Bun.udpSocket = (async ({
					socket: callbacks,
				}: {
					socket: { data: Callback };
				}) => {
					deliver = callbacks.data;
					return socket;
				}) as unknown as typeof Bun.udpSocket;
				transport = await BunUdpTransport[mode]("127.0.0.1", 4433);
				const packets: { data: Uint8Array; source: unknown }[] = [];
				transport.onPacket((data, source) => packets.push({ data, source }));
				const input = sample();
				deliver(socket, input, 1234, "127.0.0.2");
				input[0] = 99;
				expect(packets).toEqual([
					{
						data: Uint8Array.of(1, 2),
						source:
							mode === "connect"
								? { address: "127.0.0.1", port: 4433 }
								: { address: "127.0.0.2", port: 1234 },
					},
				]);
				packets[0]!.data[1] = 88;
				expect(input[1]).toBe(2);
			} finally {
				Bun.udpSocket = prior;
				transport?.close();
			}
		});
	}
}

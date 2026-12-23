/**
 * Real-engine coverage for the WASM W3C facade's datagram readable: eager
 * subscription, the bounded drop-oldest queue, cancel semantics and `bytes`
 * reads that settle on close. Everything runs `createWasmServer` +
 * `connectWasm` over loopback `BunUdpTransport`, so reservations and the
 * manager's drop counter are the engine's own.
 */

import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createWasmServer,
	type WasmSession,
	type WasmTransportManager,
} from "../../../src/wasm/api.js";
import { WasmWebTransport } from "../../../src/wasm/facade/wasm-webtransport.js";
import { createDatagramReadable } from "../../../src/wasm/facade/wt-datagrams.js";
import { toWasmServerSession } from "../../../src/wasm/server/wasm-server-session.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import {
	readWithTimeout,
	waitFor,
	withTimeout,
} from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

// PARITY_MATRIX.md, incomingDatagrams: 256 datagrams and 256 KiB.
const QUEUE_BOUND = 256;
const QUEUE_BYTES_BOUND = 256 * 1024;
const WAIT_MS = 10_000;

const OPEN_RATE_LIMITS = {
	handshakesPerSec: 1000,
	handshakesBurst: 1000,
	streamOpensPerSec: 100_000,
	streamOpensBurst: 100_000,
	datagramsIngressPerSec: 1_000_000,
	datagramsIngressBurst: 1_000_000,
};

type Pair = {
	serverSession: WasmSession;
	clientSession: WasmSession;
	serverManager: WasmTransportManager;
	clientManager: WasmTransportManager;
	cleanup: () => Promise<void>;
};

async function connectedPair(): Promise<Pair> {
	const serverUdp = await BunUdpTransport.bind("127.0.0.1", 0);
	const port = serverUdp.localPort as number;
	let accepted: WasmSession | null = null;
	const serverManager = createWasmServer(
		wasm,
		serverUdp,
		(s) => {
			accepted = s;
		},
		`127.0.0.1:${port}`,
		"127.0.0.1:0",
		{ rateLimits: OPEN_RATE_LIMITS },
	);
	const clientUdp = await BunUdpTransport.connect("127.0.0.1", port);
	const { session, manager } = await connectWasm(
		wasm,
		clientUdp,
		"localhost",
		"127.0.0.1:0",
		`127.0.0.1:${port}`,
	);
	await withTimeout(session.ready, WAIT_MS, "client session ready");
	await waitFor(
		() => accepted,
		(s) => s !== null,
		WAIT_MS,
		5,
		"server accepted a session",
	);
	return {
		serverSession: accepted as unknown as WasmSession,
		clientSession: session,
		serverManager,
		clientManager: manager,
		cleanup: async () => {
			await Promise.all([manager.close(), serverManager.close()]);
		},
	};
}

function indexed(index: number, size = 1000): Uint8Array {
	const data = new Uint8Array(size);
	new DataView(data.buffer).setUint32(0, index);
	return data;
}

function indexOf(data: Uint8Array): number {
	return new DataView(data.buffer, data.byteOffset, data.byteLength).getUint32(
		0,
	);
}

async function sendPaced(
	session: WasmSession,
	count: number,
	size: number,
	first = 0,
): Promise<void> {
	for (let i = 0; i < count; i += 1) {
		await withTimeout(
			session.sendDatagram(indexed(first + i, size)),
			WAIT_MS,
			`send datagram ${first + i}`,
		);
		if (i % 20 === 19) await Bun.sleep(1);
	}
}

async function readAllFromStream(
	stream: ReadableStream<Uint8Array>,
	expected: number,
	byte: number,
): Promise<number> {
	const reader = stream.getReader();
	let total = 0;
	try {
		for (;;) {
			const { done, value } = await readWithTimeout(
				reader,
				WAIT_MS,
				"server stream read",
			);
			if (done) break;
			total += value.byteLength;
			if (total > expected || !value.every((b) => b === byte))
				throw new Error("unexpected stream data");
		}
	} finally {
		reader.releaseLock();
	}
	return total;
}

describe.skipIf(!wasmAvailable)("wasm facade datagram readable", () => {
	test("a streams-only server keeps its connection and streams while datagrams go unread", async () => {
		const pair = await connectedPair();
		try {
			const serverFacade = toWasmServerSession(pair.serverSession);
			const incoming = serverFacade.incomingBidirectionalStreams.getReader();
			let serverClosed = false;
			let clientClosed = false;
			void pair.serverSession.closed.then(() => {
				serverClosed = true;
			});
			void pair.clientSession.closed.then(() => {
				clientClosed = true;
			});

			const datagrams = Math.ceil((2.6 * 1024 * 1024) / 1000);
			await sendPaced(pair.clientSession, datagrams, 1000);

			const stream = pair.clientSession.createBidirectionalStream();
			const total = 100 * 1024;
			const chunk = new Uint8Array(1024).fill(7);
			for (let i = 0; i < total / chunk.length; i += 1) {
				await withTimeout(
					stream.writeAll(chunk),
					WAIT_MS,
					"client stream write",
				);
			}
			stream.finish();

			const { value: bidi } = await readWithTimeout(
				incoming,
				WAIT_MS,
				"server accepted a bidi stream",
			);
			expect(bidi).toBeDefined();
			const received = await readAllFromStream(
				bidi?.readable as ReadableStream<Uint8Array>,
				total,
				7,
			);
			expect(received).toBe(total);
			expect(serverClosed).toBe(false);
			expect(clientClosed).toBe(false);

			const metrics = pair.serverManager.metricsSnapshot();
			expect(metrics.datagramsDropped).toBeGreaterThan(0);
			// The facade keeps at most its bound of unread datagrams; every other
			// reservation has been released.
			const resources = await waitFor(
				() => pair.serverManager.resourceSnapshot(),
				(r) =>
					r.hostReservationsActive <= QUEUE_BOUND &&
					r.hostQueuedBytesGlobal <= QUEUE_BYTES_BOUND,
				WAIT_MS,
				10,
				"server host reservations bounded",
			);
			expect(resources.hostReservationsActive).toBeLessThanOrEqual(QUEUE_BOUND);
			expect(resources.hostQueuedBytesGlobal).toBeLessThanOrEqual(
				QUEUE_BYTES_BOUND,
			);
		} finally {
			await pair.cleanup();
		}
	}, 30_000);

	test("a slow reader sees a bounded queue: oldest dropped, newest delivered in order, streams unaffected", async () => {
		const pair = await connectedPair();
		try {
			const facade = new WasmWebTransport(pair.serverSession);
			const reader = facade.datagrams.readable.getReader();
			const total = 800;
			const firstRead = readWithTimeout(reader, WAIT_MS, "first datagram read");
			await sendPaced(pair.clientSession, 1, 1000);
			const first = await firstRead;
			expect(first.done).toBe(false);
			expect(first.value, "exact first datagram").toEqual(indexed(0));

			await sendPaced(pair.clientSession, total - 1, 1000, 1);
			await waitFor(
				() => pair.serverSession.metricsSnapshot().datagramsIn,
				(n) => n >= total - 5,
				WAIT_MS,
				10,
				"server received the burst",
			);

			const backlog = pair.serverManager.resourceSnapshot();
			expect(backlog.hostReservationsActive).toBe(QUEUE_BOUND);
			expect(backlog.hostQueuedBytesGlobal).toBe(QUEUE_BOUND * 1000);
			const seen: number[] = [];
			while (seen.length < QUEUE_BOUND + 8) {
				const { done, value } = await readWithTimeout(
					reader,
					WAIT_MS,
					"queued datagram read",
				);
				if (done) break;
				expect(value).toEqual(indexed(indexOf(value)));
				seen.push(indexOf(value));
				if (indexOf(value) >= total - 5) break;
			}
			expect(seen.length).toBeLessThanOrEqual(QUEUE_BOUND + 1);
			expect(seen.length).toBeGreaterThanOrEqual(QUEUE_BOUND - 5);
			for (let i = 1; i < seen.length; i += 1) {
				expect(seen[i] as number).toBeGreaterThan(seen[i - 1] as number);
			}
			expect(seen[seen.length - 1] as number).toBeGreaterThanOrEqual(total - 5);
			expect(seen[0] as number).toBeGreaterThan(1);
			expect(
				pair.serverManager.metricsSnapshot().datagramsDropped,
			).toBeGreaterThan(0);

			const incoming = facade.incomingBidirectionalStreams.getReader();
			const stream = pair.clientSession.createBidirectionalStream();
			await withTimeout(
				stream.writeAll(new Uint8Array(10 * 1024).fill(3)),
				WAIT_MS,
				"client stream write",
			);
			stream.finish();
			const { value: bidi } = await readWithTimeout(
				incoming,
				WAIT_MS,
				"server accepted a bidi stream",
			);
			const got = await readAllFromStream(
				bidi?.readable as ReadableStream<Uint8Array>,
				10 * 1024,
				3,
			);
			expect(got).toBe(10 * 1024);
		} finally {
			await pair.cleanup();
		}
	}, 30_000);

	test("cancel() releases the queue and every later datagram", async () => {
		const pair = await connectedPair();
		try {
			const facade = new WasmWebTransport(pair.serverSession);
			const reader = facade.datagrams.readable.getReader();
			const firstRead = readWithTimeout(reader, WAIT_MS, "first datagram read");
			await sendPaced(pair.clientSession, 5, 1000);
			await firstRead;
			await waitFor(
				() => pair.serverSession.metricsSnapshot().datagramsIn,
				(n) => n >= 5,
				WAIT_MS,
				10,
				"server received the first batch",
			);
			expect(pair.serverManager.resourceSnapshot().hostReservationsActive).toBe(
				4,
			);
			await withTimeout(reader.cancel(), WAIT_MS, "cancel datagram readable");
			expect(pair.serverManager.resourceSnapshot().hostReservationsActive).toBe(
				0,
			);
			const dropped = pair.serverManager.metricsSnapshot().datagramsDropped;

			await sendPaced(pair.clientSession, 500, 1000, 5);
			await waitFor(
				() => pair.serverSession.metricsSnapshot().datagramsIn,
				(n) => n >= 495,
				WAIT_MS,
				10,
				"server received the post-cancel burst",
			);
			const received = pair.serverSession.metricsSnapshot().datagramsIn;
			expect(
				pair.serverManager.metricsSnapshot().datagramsDropped - dropped,
			).toBe(received - 5);
			const resources = pair.serverManager.resourceSnapshot();
			expect(resources.hostReservationsActive).toBe(0);
			expect(resources.hostQueuedBytesGlobal).toBe(0);
		} finally {
			await pair.cleanup();
		}
	}, 30_000);

	test("datagrams that arrive before the first read are delivered in order", async () => {
		const pair = await connectedPair();
		try {
			const facade = new WasmWebTransport(pair.serverSession);
			await sendPaced(pair.clientSession, 5, 100);
			await waitFor(
				() => pair.serverSession.metricsSnapshot().datagramsIn,
				(n) => n >= 5,
				WAIT_MS,
				10,
				"server received the early datagrams",
			);
			await Bun.sleep(300);
			const reader = facade.datagrams.readable.getReader();
			const seen: number[] = [];
			for (let i = 0; i < 5; i += 1) {
				const { done, value } = await readWithTimeout(
					reader,
					WAIT_MS,
					"late datagram read",
				);
				expect(done).toBe(false);
				expect(value, "exact early datagram").toEqual(indexed(i, 100));
				seen.push(indexOf(value as Uint8Array));
			}
			expect(seen).toEqual([0, 1, 2, 3, 4]);
		} finally {
			await pair.cleanup();
		}
	}, 30_000);

	describe.each(["default", "bytes"] as const)("readable type %s", (type) => {
		test("a read after session close settles done", async () => {
			const pair = await connectedPair();
			try {
				const facade = new WasmWebTransport(pair.serverSession, {
					datagramsReadableType: type,
				});
				pair.clientSession.close({ code: 0, reason: "bye" });
				await withTimeout(facade.closed, WAIT_MS, "facade closed");
				const reader = facade.datagrams.readable.getReader();
				const result = await readWithTimeout(
					reader,
					WAIT_MS,
					"read after close",
				);
				expect(result.done).toBe(true);
			} finally {
				await pair.cleanup();
			}
		}, 30_000);

		test("a read pending at session close settles done", async () => {
			const pair = await connectedPair();
			try {
				const facade = new WasmWebTransport(pair.serverSession, {
					datagramsReadableType: type,
				});
				const pending =
					type === "bytes"
						? readWithTimeout(
								facade.datagrams.readable.getReader({ mode: "byob" }),
								WAIT_MS,
								"pending read at close",
								new Uint8Array(1500),
							)
						: readWithTimeout(
								facade.datagrams.readable.getReader(),
								WAIT_MS,
								"pending read at close",
							);
				let settled = false;
				void pending.then(
					() => {
						settled = true;
					},
					() => {
						settled = true;
					},
				);
				await Bun.sleep(20);
				expect(settled).toBe(false);
				pair.clientSession.close({ code: 0, reason: "bye" });
				const result = await pending;
				expect(result.done).toBe(true);
			} finally {
				await pair.cleanup();
			}
		}, 30_000);
	});

	test("a datagram that arrives after the first read call is echoed, none lost", async () => {
		const pair = await connectedPair();
		try {
			const facade = new WasmWebTransport(pair.serverSession);
			const reader = facade.datagrams.readable.getReader();
			const count = 60;
			const echoed: Uint8Array[] = [];
			pair.clientSession.onDatagram((data) => echoed.push(data.slice()));
			const echo = async () => {
				for (let i = 0; i < count; i++) {
					const { done, value } = await readWithTimeout(
						reader,
						WAIT_MS,
						"echo loop read",
					);
					if (done) throw new Error("echo reader ended early");
					await withTimeout(
						pair.serverSession.sendDatagram(value),
						WAIT_MS,
						"send echo",
					);
				}
			};
			await Promise.all([echo(), sendPaced(pair.clientSession, count, 200)]);
			await waitFor(
				() => echoed.length,
				(n) => n >= count,
				WAIT_MS,
				10,
				"all datagrams echoed",
			);
			expect(
				echoed.sort((a, b) => indexOf(a) - indexOf(b)),
				"echoed payloads are complete",
			).toEqual(Array.from({ length: count }, (_, i) => indexed(i, 200)));
		} finally {
			await pair.cleanup();
		}
	}, 30_000);
});

// Isolate the byte ceiling from item pressure and from UDP delivery loss.
test("facade enforces byte limit independently of the 256-item ceiling", async () => {
	for (const extra of [0, 1]) {
		let receive!: Parameters<WasmSession["onDatagram"]>[0];
		let drops = 0;
		const source = {
			onDatagram(callback: typeof receive) {
				receive = callback;
			},
			recordDatagramDropped() {
				drops++;
			},
			maxQueuedBytesPerSession: 2 * 1024 * 1024,
		} as unknown as WasmSession;
		const queue = createDatagramReadable(source, "default");
		const releases: number[] = [];
		const reader = queue.readable.getReader();
		try {
			for (let i = 0; i < 256; i++) {
				const size = i === 255 ? 769 + extra : 1025;
				receive(indexed(i, size), {
					bytes: size,
					released: false,
					release() {
						releases.push(i);
						return true;
					},
				});
			}
			// 255 * 1025 + 769 = 262144. One extra byte must evict only ID 0.
			expect(
				drops,
				extra ? "evict on one extra byte" : "retain exact byte limit",
			).toBe(extra);
			expect(releases).toEqual(extra ? [0] : []);
			const head = await readWithTimeout(
				reader,
				WAIT_MS,
				"first retained datagram",
			);
			expect(head.value).toEqual(indexed(extra, 1025));
			await withTimeout(
				reader.cancel(),
				WAIT_MS,
				"release remaining reservations",
			);
			expect(releases.sort((a, b) => a - b)).toEqual(
				Array.from({ length: 256 }, (_, i) => i),
			);
		} finally {
			queue.close();
			reader.releaseLock();
		}
	}
});

/**
 * Real-engine coverage for per-connection manager state: sibling connections
 * on one server do not disturb each other's stream accounting, and a session's
 * own datagram overflow drops (and counts) instead of closing the session.
 * Everything runs `createWasmServer` + `connectWasm` over loopback
 * `BunUdpTransport`; every wait is bounded.
 */

import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createWasmServer,
	type WasmEndpointOptions,
	type WasmPayloadReservation,
	type WasmSession,
	type WasmStream,
	type WasmTransportManager,
} from "../../../src/wasm/api.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import { waitFor, withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const WAIT_MS = 10_000;

const OPEN_RATE_LIMITS = {
	handshakesPerSec: 1000,
	handshakesBurst: 1000,
	streamOpensPerSec: 100_000,
	streamOpensBurst: 100_000,
	datagramsIngressPerSec: 1_000_000,
	datagramsIngressBurst: 1_000_000,
};

type Harness = {
	serverManager: WasmTransportManager;
	serverSessions: WasmSession[];
	connect: () => Promise<{
		session: WasmSession;
		manager: WasmTransportManager;
	}>;
	cleanup: () => Promise<void>;
};

async function startServer(
	options: Omit<WasmEndpointOptions, "log" | "debug"> = {},
	onSession?: (session: WasmSession) => void,
): Promise<Harness> {
	const serverUdp = await BunUdpTransport.bind("127.0.0.1", 0);
	const port = serverUdp.localPort as number;
	const serverSessions: WasmSession[] = [];
	const serverManager = createWasmServer(
		wasm,
		serverUdp,
		(s) => {
			serverSessions.push(s);
			onSession?.(s);
		},
		`127.0.0.1:${port}`,
		"127.0.0.1:0",
		{ rateLimits: OPEN_RATE_LIMITS, ...options },
	);
	const clientManagers: WasmTransportManager[] = [];
	return {
		serverManager,
		serverSessions,
		connect: async () => {
			const clientUdp = await BunUdpTransport.connect("127.0.0.1", port);
			const { session, manager } = await connectWasm(
				wasm,
				clientUdp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${port}`,
				options,
			);
			clientManagers.push(manager);
			await withTimeout(session.ready, WAIT_MS, "client session ready");
			return { session, manager };
		},
		cleanup: async () => {
			try {
				await Promise.all(
					[...clientManagers, serverManager].map((m) => m.close()),
				);
			} finally {
				serverUdp.close();
			}
		},
	};
}

function echoIncoming(session: WasmSession): void {
	session.onIncomingStream((stream: WasmStream) => {
		// Leave unidirectional streams unread: they are parked on purpose.
		if (!stream.bidi) return;
		stream.onData((data) => {
			if (data.length > 0) void stream.writeAll(data.slice());
		});
	});
}

/** Open a bidi stream and wait for one echoed byte string. */
async function echoRoundTrip(
	session: WasmSession,
	payload: Uint8Array,
): Promise<WasmStream> {
	const stream = session.createBidirectionalStream();
	const got: number[] = [];
	stream.onData((data) => {
		got.push(...data);
	});
	await withTimeout(stream.writeAll(payload), WAIT_MS, "client stream write");
	await waitFor(
		() => got.length,
		(n) => n >= payload.length,
		WAIT_MS,
		5,
		"echo received",
	);
	expect(got).toEqual(Array.from(payload));
	return stream;
}

async function sendPaced(
	session: WasmSession,
	count: number,
	size: number,
): Promise<void> {
	for (let i = 0; i < count; i += 1) {
		await withTimeout(
			session.sendDatagram(new Uint8Array(size).fill(i & 0xff)),
			WAIT_MS,
			`send datagram ${i}`,
		);
		if (i % 20 === 19) await Bun.sleep(1);
	}
}

describe.skipIf(!wasmAvailable)("wasm manager per-connection state", () => {
	test("one client closing its session does not reset a sibling connection's stream accounting", async () => {
		const h = await startServer({}, echoIncoming);
		try {
			const a = await h.connect();
			await waitFor(
				() => h.serverSessions.length,
				(n) => n === 1,
				WAIT_MS,
				5,
				"server accepted A",
			);
			const b = await h.connect();
			await waitFor(
				() => h.serverSessions.length,
				(n) => n === 2,
				WAIT_MS,
				5,
				"server accepted B",
			);
			const serverA = h.serverSessions[0] as WasmSession;
			const serverB = h.serverSessions[1] as WasmSession;
			// Every client's first session has the same id; that is the collision.
			expect(serverA.sessionId).toBe(serverB.sessionId);

			const payload = new Uint8Array(100).fill(9);
			await echoRoundTrip(a.session, payload);
			await echoRoundTrip(b.session, payload);
			await echoRoundTrip(b.session, payload);

			await waitFor(
				() => serverB.metricsSnapshot().streamsActive,
				(n) => n === 2,
				WAIT_MS,
				5,
				"server B sees two streams",
			);
			// A real unread payload keeps the queue check from passing at zero.
			await withTimeout(
				b.session.sendDatagram(payload),
				WAIT_MS,
				"queue B payload",
			);
			await waitFor(
				() => serverB.metricsSnapshot().queuedBytes,
				(n) => n === payload.length,
				WAIT_MS,
				5,
				"B holds the datagram",
			);

			a.session.close();
			await withTimeout(serverA.closed, WAIT_MS, "server A session closed");

			expect(serverB.metricsSnapshot().streamsActive).toBe(2);
			expect(serverB.metricsSnapshot().queuedBytes).toBe(payload.length);

			await echoRoundTrip(b.session, payload);
			await waitFor(
				() => serverB.metricsSnapshot().streamsActive,
				(n) => n === 3,
				WAIT_MS,
				5,
				"server B sees a third stream",
			);

			b.session.close();
			await withTimeout(serverB.closed, WAIT_MS, "server B session closed");
			const metrics = await waitFor(
				() => h.serverManager.metricsSnapshot(),
				(m) => m.streamsActive === 0 && m.sessionsActive === 0,
				WAIT_MS,
				10,
				"server manager drained",
			);
			expect(metrics.streamsActive).toBe(0);
		} finally {
			await withTimeout(h.cleanup(), WAIT_MS, "server and client cleanup");
		}
	}, 30_000);
});

describe.skipIf(!wasmAvailable)("wasm session datagram overflow", () => {
	const SMALL = {
		limits: {
			maxQueuedBytesPerSession: 64 * 1024,
			maxQueuedBytesPerStream: 32 * 1024,
		},
	};

	test("an unsubscribed session drops overflowing datagrams and stays open", async () => {
		const h = await startServer(SMALL);
		try {
			const client = await h.connect();
			await waitFor(
				() => h.serverSessions.length,
				(n) => n === 1,
				WAIT_MS,
				5,
				"server accepted a session",
			);
			const server = h.serverSessions[0] as WasmSession;
			let serverClosed = false;
			let clientClosed = false;
			void server.closed.then(() => {
				serverClosed = true;
			});
			void client.session.closed.then(() => {
				clientClosed = true;
			});

			// The engine and the manager enforce the same byte budget, so the
			// manager refusing a datagram the engine admitted is a defensive path.
			// Tighten only the manager's copy to reach it on the real engine.
			(
				h.serverManager.options.limits as { maxQueuedBytesPerSession: number }
			).maxQueuedBytesPerSession = 16 * 1024;

			const count = 150;
			await sendPaced(client.session, count, 1000);
			await waitFor(
				() => h.serverManager.metricsSnapshot().datagramsDropped,
				(n) => n > 0,
				WAIT_MS,
				10,
				"server counted dropped datagrams",
			);
			await Bun.sleep(100);
			expect(serverClosed).toBe(false);
			expect(clientClosed).toBe(false);

			// A stream on the same session still works.
			echoIncoming(server);
			await echoRoundTrip(client.session, new Uint8Array(64).fill(3));

			// Subscribing now delivers what was queued.
			const received: number[] = [];
			server.onDatagram((data, reservation) => {
				received.push(data.length);
				reservation?.release();
			});
			expect(received).toEqual(Array(16).fill(1000));
			expect(serverClosed).toBe(false);
		} finally {
			await withTimeout(h.cleanup(), WAIT_MS, "server and client cleanup");
		}
	}, 30_000);

	// As native: a server whose session budget is full stops pulling, so the
	// rest wait in the transport and arrive once the reservations are released
	// (until 1.0.0 the engine read and dropped them).
	test("retained reservations past the budget hold datagrams in the transport until released", async () => {
		const h = await startServer(SMALL);
		try {
			const client = await h.connect();
			await waitFor(
				() => h.serverSessions.length,
				(n) => n === 1,
				WAIT_MS,
				5,
				"server accepted a session",
			);
			const server = h.serverSessions[0] as WasmSession;
			let serverClosed = false;
			void server.closed.then(() => {
				serverClosed = true;
			});
			const held: WasmPayloadReservation[] = [];
			const delivered: number[] = [];
			server.onDatagram(
				(data, reservation) => {
					delivered.push(data[0] ?? -1);
					if (reservation) held.push(reservation);
				},
				{ retainReservation: true },
			);

			const SENT = 150;
			await sendPaced(client.session, SENT, 1000);
			await Bun.sleep(200);
			// 64 KiB takes 65 of them and then has no room for a 1200-byte one.
			expect(delivered).toHaveLength(65);
			expect(held).toHaveLength(65);
			expect(h.serverManager.metricsSnapshot().datagramsDropped).toBe(0);
			expect(serverClosed).toBe(false);

			await waitFor(
				() => {
					for (const r of held.splice(0)) r.release();
					return delivered.length;
				},
				(n) => n === SENT,
				WAIT_MS,
				10,
				"held datagrams delivered after release",
			);
			expect(h.serverManager.metricsSnapshot().datagramsDropped).toBe(0);
			expect(delivered.toSorted((a, b) => a - b)).toEqual(
				Array.from({ length: SENT }, (_, i) => i),
			);
			for (const r of held.splice(0)) r.release();
			expect(server.metricsSnapshot().queuedBytes).toBe(0);
		} finally {
			await withTimeout(h.cleanup(), WAIT_MS, "server and client cleanup");
		}
	}, 30_000);
});

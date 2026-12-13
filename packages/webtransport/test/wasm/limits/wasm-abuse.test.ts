import { describe, expect, test } from "bun:test";
import {
	normalizeWasmEndpointOptions,
	WasmTransportManager,
} from "../../../src/wasm/api.js";
import {
	WasmEndpoint,
	type WasmModule,
} from "../../../src/wasm/endpoint/endpoint.js";
import { E_RATE_LIMITED } from "../../../src/shared/errors.js";
import {
	InMemoryRelay,
	type UdpAddr,
	type UdpTransport,
} from "../../../src/wasm/transport/wasm-relay.js";
import { waitFor } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

// Soft-skip when pkg is absent (local `bun test packages/`). With
// WEBTRANSPORT_REQUIRE_WASM=1 the helper throws at import time instead.
const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

function addr(address: string, port: number): UdpAddr {
	return { address, port };
}

function parseSnapshot(endpoint: WasmEndpoint) {
	return JSON.parse(endpoint.governorSnapshot()) as {
		rateLimitBucketCount?: number;
		rateLimitPrefixBucketCount?: number;
		rateLimitedHandshakeCount?: number;
		rateLimitedStreamOpenCount?: number;
		rateLimitedDatagramIngressCount?: number;
		rateLimitedByPrefixCount?: number;
	};
}

describe.skipIf(!wasmAvailable)("real wasm abuse controls", () => {
	test("handshake rate limits normalize source ports while preserving another peer", async () => {
		const relay = new InMemoryRelay();
		const options = normalizeWasmEndpointOptions({
			rateLimits: {
				handshakesPerSec: 1,
				handshakesBurst: 1,
				streamOpensPerSec: 8,
				streamOpensBurst: 8,
				datagramsIngressPerSec: 8,
				datagramsIngressBurst: 8,
			},
		});
		const serverAddr = addr("127.0.0.1", 4433);
		const aAddr = addr("127.0.0.1", 5544);
		const sameIpOtherPort = addr("127.0.0.1", 5545);
		const bAddr = addr("127.0.0.2", 5544);

		const serverEstablished: number[] = [];
		const clientEstablished = { a: false, a2: false, b: false };
		const server = WasmEndpoint.create(
			wasm,
			relay.endpoint(serverAddr),
			true,
			"127.0.0.1:4433",
			"127.0.0.1:5544",
			options,
			{
				onEstablished: (conn) => serverEstablished.push(conn),
			},
		);
		const clientA = WasmEndpoint.create(
			wasm,
			relay.endpoint(aAddr),
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			options,
			{ onEstablished: () => (clientEstablished.a = true) },
		);
		const clientA2 = WasmEndpoint.create(
			wasm,
			relay.endpoint(sameIpOtherPort),
			false,
			"127.0.0.1:5545",
			"127.0.0.1:4433",
			options,
			{ onEstablished: () => (clientEstablished.a2 = true) },
		);
		const clientB = WasmEndpoint.create(
			wasm,
			relay.endpoint(bAddr),
			false,
			"127.0.0.2:5544",
			"127.0.0.1:4433",
			options,
			{ onEstablished: () => (clientEstablished.b = true) },
		);

		try {
			clientA.connect("localhost");
			clientA2.connect("localhost");
			clientB.connect("localhost");

			await waitFor(
				() => ({
					serverEstablished: serverEstablished.length,
					clientA: clientEstablished.a,
					clientB: clientEstablished.b,
				}),
				(state) =>
					state.serverEstablished === 2 && state.clientA && state.clientB,
				3_000,
				5,
				"two peers establish while same-ip different-port peer is rejected",
			);

			expect(clientEstablished.a2).toBe(false);
			const serverError = server.takeLastError();
			expect(serverError).toContain(E_RATE_LIMITED);
			expect(serverError).not.toContain("127.0.0.1");
			expect(serverError).not.toContain("5545");

			expect(parseSnapshot(server)).toMatchObject({
				rateLimitBucketCount: 2,
				rateLimitedHandshakeCount: 1,
			});
		} finally {
			clientA.close();
			clientA2.close();
			clientB.close();
			server.close();
		}
	});

	test("a handshake flood spread across one /24 is capped by the prefix bucket", async () => {
		const relay = new InMemoryRelay();
		const options = normalizeWasmEndpointOptions({
			rateLimits: {
				handshakesPerSec: 1,
				handshakesBurst: 1,
				streamOpensPerSec: 8,
				streamOpensBurst: 8,
				datagramsIngressPerSec: 8,
				datagramsIngressBurst: 8,
			},
		});
		const serverAddr = addr("203.0.113.1", 4433);
		const serverEstablished: number[] = [];
		const server = WasmEndpoint.create(
			wasm,
			relay.endpoint(serverAddr),
			true,
			"203.0.113.1:4433",
			"203.0.113.10:5544",
			options,
			{ onEstablished: (conn) => serverEstablished.push(conn) },
		);

		// Every attacker address is distinct, so the per-IP bucket (burst 1)
		// would admit all 24. They share a /24, whose aggregate bucket is
		// burst * 8, so only 8 handshakes may land.
		const ATTACKERS = 24;
		const clients = Array.from({ length: ATTACKERS }, (_, i) =>
			WasmEndpoint.create(
				wasm,
				relay.endpoint(addr(`203.0.113.${100 + i}`, 5544)),
				false,
				`203.0.113.${100 + i}:5544`,
				"203.0.113.1:4433",
				options,
			),
		);

		// At eight tokens per second a loaded runner can legitimately admit
		// a ninth peer after 125 ms. Freeze the WASM monotonic clock for this
		// burst only. Bound the poll by count because waitFor uses that clock.
		const now = performance.now;
		const instant = performance.now();
		try {
			performance.now = () => instant;
			for (const client of clients) client.connect("localhost");
			for (let poll = 0; poll < 500; poll++) {
				const rejected = parseSnapshot(server).rateLimitedByPrefixCount ?? 0;
				if (serverEstablished.length + rejected >= ATTACKERS) break;
				await Bun.sleep(5);
			}

			const snapshot = parseSnapshot(server);
			expect(serverEstablished).toHaveLength(8);
			expect(new Set(serverEstablished).size).toBe(8);
			expect(snapshot.rateLimitedByPrefixCount).toBe(ATTACKERS - 8);
			expect(snapshot.rateLimitPrefixBucketCount).toBe(1);
			expect(snapshot.rateLimitedHandshakeCount).toBe(ATTACKERS - 8);

			// The error names the prefix, not the peer's address.
			const serverError = server.takeLastError();
			expect(serverError).toContain(E_RATE_LIMITED);
			expect(serverError).not.toContain("203.0.113.");
		} finally {
			performance.now = now;
			for (const client of clients) client.close();
			server.close();
		}
	});

	test("stream-open rate limits are peer-local and metrics omit addresses", async () => {
		const relay = new InMemoryRelay();
		const options = normalizeWasmEndpointOptions({
			rateLimits: {
				handshakesPerSec: 8,
				handshakesBurst: 8,
				streamOpensPerSec: 1,
				streamOpensBurst: 1,
				datagramsIngressPerSec: 8,
				datagramsIngressBurst: 8,
			},
		});
		const serverAddr = addr("127.0.0.1", 4433);
		const aAddr = addr("127.0.0.1", 5544);
		const bAddr = addr("127.0.0.2", 5544);

		const serverEstablished: number[] = [];
		const serverOpened: Array<{ conn: number; stream: number }> = [];
		const clientConns: number[] = [];
		const clientEstablished = { a: false, b: false };
		const server = WasmEndpoint.create(
			wasm,
			relay.endpoint(serverAddr),
			true,
			"127.0.0.1:4433",
			"127.0.0.1:5544",
			options,
			{
				onEstablished: (conn) => serverEstablished.push(conn),
				onStreamOpened: (conn, _sessionId, stream) =>
					serverOpened.push({ conn, stream }),
			},
		);
		const clientA = WasmEndpoint.create(
			wasm,
			relay.endpoint(aAddr),
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			options,
			{
				onConnected: (conn) => (clientConns[0] = conn),
				onEstablished: () => (clientEstablished.a = true),
			},
		);
		const clientB = WasmEndpoint.create(
			wasm,
			relay.endpoint(bAddr),
			false,
			"127.0.0.2:5544",
			"127.0.0.1:4433",
			options,
			{
				onConnected: (conn) => (clientConns[1] = conn),
				onEstablished: () => (clientEstablished.b = true),
			},
		);

		try {
			const connA = clientA.connect("localhost");
			const connB = clientB.connect("localhost");
			expect(connA).toBeGreaterThan(0);
			expect(connB).toBeGreaterThan(0);
			// The server establishes when it sends its 200, the client only once
			// it reads it, and a client opens nothing before that (-1).
			await waitFor(
				() => ({
					server: serverEstablished.length,
					a: clientEstablished.a,
					b: clientEstablished.b,
				}),
				(state) => state.server === 2 && state.a && state.b,
				3_000,
				5,
				"both peers establish",
			);

			const aStream1 = clientA.openStream(connA, 0n, true);
			expect(aStream1).toBeGreaterThan(0);
			clientA.streamWrite(aStream1, Uint8Array.of(0x41));
			await waitFor(
				() => serverOpened.length,
				(opened) => opened === 1,
				3_000,
				5,
				"first peer-opened stream",
			);
			const aStream2 = clientA.openStream(connA, 0n, true);
			expect(aStream2).toBeGreaterThan(0);
			clientA.streamWrite(aStream2, Uint8Array.of(0x42));
			const streamLimitError = await waitFor(
				() => server.takeLastError(),
				(error) => error.includes(E_RATE_LIMITED),
				3_000,
				5,
				"same peer second stream is rate limited",
			);
			expect(streamLimitError).not.toContain("127.0.0.");
			expect(streamLimitError).not.toContain("5544");
			const bStream = clientB.openStream(connB, 0n, true);
			expect(bStream).toBeGreaterThan(0);
			clientB.streamWrite(bStream, Uint8Array.of(0x43));
			await waitFor(
				() => serverOpened.length,
				(opened) => opened === 2,
				3_000,
				5,
				"other peer can still open a stream",
			);

			const snapshot = parseSnapshot(server);
			expect(snapshot).toMatchObject({
				rateLimitBucketCount: 2,
				rateLimitedStreamOpenCount: 1,
			});
			expect(JSON.stringify(snapshot)).not.toContain("127.0.0.");
		} finally {
			clientA.close();
			clientB.close();
			server.close();
		}
	});

	test("datagram ingress rate limits drop only the abusive peer's excess and redact addresses", async () => {
		const relay = new InMemoryRelay();
		const options = normalizeWasmEndpointOptions({
			rateLimits: {
				handshakesPerSec: 8,
				handshakesBurst: 8,
				streamOpensPerSec: 8,
				streamOpensBurst: 8,
				datagramsIngressPerSec: 1,
				datagramsIngressBurst: 1,
			},
		});
		const serverAddr = addr("127.0.0.1", 4433);
		const aAddr = addr("127.0.0.1", 5544);
		const bAddr = addr("127.0.0.2", 5544);

		const serverEstablished: number[] = [];
		const serverDatagrams: Array<{ conn: number; payload: Uint8Array }> = [];
		const clientClosed = { a: false, b: false };
		const clientEstablished = { a: false, b: false };
		const server = WasmEndpoint.create(
			wasm,
			relay.endpoint(serverAddr),
			true,
			"127.0.0.1:4433",
			"127.0.0.1:5544",
			options,
			{
				onEstablished: (conn) => serverEstablished.push(conn),
				onDatagram: (conn, sessionId, data) =>
					serverDatagrams.push({ conn, payload: data.slice() }),
			},
		);
		const clientA = WasmEndpoint.create(
			wasm,
			relay.endpoint(aAddr),
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			options,
			{
				onClosed: () => (clientClosed.a = true),
				onEstablished: () => (clientEstablished.a = true),
			},
		);
		const clientB = WasmEndpoint.create(
			wasm,
			relay.endpoint(bAddr),
			false,
			"127.0.0.2:5544",
			"127.0.0.1:4433",
			options,
			{
				onClosed: () => (clientClosed.b = true),
				onEstablished: () => (clientEstablished.b = true),
			},
		);

		try {
			const connA = clientA.connect("localhost");
			const connB = clientB.connect("localhost");
			expect(connA).toBeGreaterThan(0);
			expect(connB).toBeGreaterThan(0);
			await waitFor(
				() => ({
					server: serverEstablished.length,
					a: clientEstablished.a,
					b: clientEstablished.b,
				}),
				(state) => state.server === 2 && state.a && state.b,
				3_000,
				5,
				"both peers establish for datagram abuse",
			);

			const sessionId = 0n;
			expect(clientA.sendDatagram(connA, sessionId, Uint8Array.of(0x01))).toBe(
				true,
			);
			await waitFor(
				() => serverDatagrams.length,
				(count) => count === 1,
				3_000,
				5,
				"first abusive-peer datagram arrives",
			);
			expect(clientA.sendDatagram(connA, sessionId, Uint8Array.of(0x02))).toBe(
				true,
			);
			const datagramLimitError = await waitFor(
				() => server.takeLastError(),
				(error) => error.includes(E_RATE_LIMITED),
				3_000,
				5,
				"second abusive-peer datagram is rate limited",
			);
			expect(datagramLimitError).not.toContain("127.0.0.");
			expect(datagramLimitError).not.toContain("5544");

			expect(clientB.sendDatagram(connB, sessionId, Uint8Array.of(0x03))).toBe(
				true,
			);
			await waitFor(
				() => ({
					datagrams: serverDatagrams.length,
					aClosed: clientClosed.a,
					bClosed: clientClosed.b,
				}),
				(state) => state.datagrams === 2 && !state.bClosed,
				3_000,
				5,
				"non-abusive peer stays alive and delivers its datagram",
			);
			// The over-rate datagram is dropped and counted; its connection
			// lives on, as on native.
			expect(clientClosed.a).toBe(false);
			expect(serverDatagrams.map((d) => d.payload[0])).toEqual([0x01, 0x03]);

			// Once the 1/s bucket refills, the abusive peer delivers again.
			await Bun.sleep(1_100);
			expect(clientA.sendDatagram(connA, sessionId, Uint8Array.of(0x04))).toBe(
				true,
			);
			await waitFor(
				() => serverDatagrams.length,
				(count) => count === 3,
				3_000,
				5,
				"rate-limited peer delivers after the bucket refills",
			);
			expect(serverDatagrams[2]?.payload[0]).toBe(0x04);
			expect(clientClosed.a).toBe(false);

			const snapshot = parseSnapshot(server);
			expect(snapshot).toMatchObject({
				rateLimitBucketCount: 2,
				rateLimitedDatagramIngressCount: 1,
			});
			expect(JSON.stringify(snapshot)).not.toContain("127.0.0.");
		} finally {
			clientA.close();
			clientB.close();
			server.close();
		}
	});

	test("a rate-limited datagram counts as dropped and rate limited in metricsSnapshot", async () => {
		const relay = new InMemoryRelay();
		const delivered: number[] = [];
		const server = WasmTransportManager.create(
			wasm,
			relay.endpoint(addr("127.0.0.1", 4433)),
			true,
			"127.0.0.1:4433",
			"127.0.0.1:5544",
			(session) => session.onDatagram((data) => delivered.push(data[0] ?? -1)),
			normalizeWasmEndpointOptions({
				rateLimits: { datagramsIngressPerSec: 1, datagramsIngressBurst: 1 },
			}),
		);
		const client = WasmTransportManager.create(
			wasm,
			relay.endpoint(addr("127.0.0.1", 5544)),
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			null,
			normalizeWasmEndpointOptions({}),
		);
		try {
			const session = client.connectClient("localhost");
			await Promise.race([
				session.ready,
				Bun.sleep(3_000).then(() => {
					throw new Error("timeout: session ready");
				}),
			]);
			let closed = false;
			void session.closed.then(
				() => (closed = true),
				() => (closed = true),
			);
			await session.sendDatagram(Uint8Array.of(1));
			await session.sendDatagram(Uint8Array.of(2));
			const metrics = await waitFor(
				() => server.metricsSnapshot(),
				(m) => m.datagramsDropped === 1,
				3_000,
				5,
				"the over-rate datagram is counted as dropped",
			);
			expect(metrics.rateLimitedCount).toBe(1);
			expect(metrics.sessionsActive).toBe(1);
			expect(delivered).toEqual([1]);
			expect(closed).toBe(false);
		} finally {
			client.close();
			server.close();
		}
	});

	test("invalid source metadata is rejected without peer fallback", () => {
		let receive: ((data: Uint8Array, source: UdpAddr) => void) | undefined;
		const transport: UdpTransport = {
			send() {},
			onPacket(callback) {
				receive = callback;
			},
		};
		const options = normalizeWasmEndpointOptions();
		const server = WasmEndpoint.create(
			wasm,
			transport,
			true,
			"127.0.0.1:4433",
			"127.0.0.1:5544",
			options,
		);

		try {
			expect(receive).toBeDefined();
			receive?.(Uint8Array.of(0x01, 0x02), {
				address: "",
				port: Number.NaN,
			});

			const error = server.takeLastError();
			expect(error).toBe("E_INTERNAL: invalid source address");
			expect(error).not.toContain("127.0.0.1");
			expect(error).not.toContain("5544");
			expect(parseSnapshot(server)).toMatchObject({
				rateLimitBucketCount: 0,
				rateLimitedHandshakeCount: 0,
				rateLimitedStreamOpenCount: 0,
				rateLimitedDatagramIngressCount: 0,
			});
		} finally {
			server.close();
		}
	});
});

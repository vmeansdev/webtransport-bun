/**
 * P0-C: Queue saturation, backpressure timeout, and recovery.
 * P1.2: Backpressure metrics (backpressureWaitCount, backpressureTimeoutCount).
 */

import { describe, expect, it } from "bun:test";
import {
	createServer,
	E_BACKPRESSURE_TIMEOUT,
	E_QUEUE_FULL,
	E_SESSION_CLOSED,
} from "../../../src/index.js";
import {
	forEachWithTimeout,
	nextWithTimeout,
	waitFor,
} from "../../helpers/harness.js";
import { connectWithRetry } from "../../helpers/network.js";

async function expectPending(
	promise: Promise<unknown>,
	waitMs = 150,
): Promise<"pending" | "settled"> {
	return Promise.race([
		promise.then(
			() => "settled" as const,
			() => "settled" as const,
		),
		Bun.sleep(waitMs).then(() => "pending" as const),
	]);
}

type ServerSessionForBackpressure = {
	sendDatagram(data: Uint8Array): Promise<void>;
	sendDatagramBatch(
		datagrams: readonly Uint8Array[],
	): Promise<{ sent: number; error?: { code?: string } }>;
	incomingDatagrams(): AsyncIterable<Uint8Array>;
	metricsSnapshot(): { queuedBytes: number };
	close(info?: { code?: number; reason?: string }): void;
};

describe("backpressure (P0-C)", () => {
	it("datagram size over max is rejected", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: async (s) => {
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"backpressure oversized incoming datagram",
					async () => undefined,
				);
			},
		});

		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			const big = new Uint8Array(1500);
			await expect(client.sendDatagram(big)).rejects.toMatchObject({
				code: E_QUEUE_FULL,
			});
		} finally {
			client.close();
			await server.close();
		}
	}, 10000);

	it("rapid datagram sends refuse a full client budget and recover after draining", async () => {
		const payload = new Uint8Array(512).fill(0x61);
		let peer!: ServerSessionForBackpressure;
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: "", keyPem: "" },
			onSession: (session) => {
				peer = session;
				return session.sendDatagram(payload);
			},
		});
		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
				limits: { maxQueuedBytesGlobal: 512, maxQueuedBytesPerSession: 512 },
			},
		);
		try {
			// The unread incoming datagram holds the client's shared byte budget.
			await waitFor(
				() => client.metricsSnapshot().queuedBytes,
				(n) => n === 512,
			);
			const burst = await Promise.allSettled(
				Array.from({ length: 16 }, () => client.sendDatagram(payload)),
			);
			for (const result of burst) {
				expect(result).toMatchObject({
					status: "rejected",
					reason: { code: E_QUEUE_FULL },
				});
			}
			const incoming = client.incomingDatagrams()[Symbol.asyncIterator]();
			const held = await nextWithTimeout(
				incoming,
				3000,
				"client budget holder",
			);
			expect(held.value).toEqual(payload);
			await waitFor(
				() => client.metricsSnapshot().queuedBytes,
				(n) => n === 0,
			);
			const recovery = new Uint8Array([0x42]);
			await client.sendDatagram(recovery);
			const received = await nextWithTimeout(
				peer.incomingDatagrams()[Symbol.asyncIterator](),
				3000,
				"client send recovery",
			);
			expect(received.value).toEqual(recovery);
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("send and receive works when server echoes", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: async (s) => {
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"backpressure echo incoming datagram",
					async (d) => {
						await s.sendDatagram(d);
					},
				);
			},
		});

		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			const dgram = new Uint8Array([1, 2, 3]);
			await client.sendDatagram(dgram);
			const iter = client.incomingDatagrams()[Symbol.asyncIterator]();
			const first = await nextWithTimeout(
				iter,
				1500,
				"backpressure echoed datagram read",
			);
			expect(first.done).toBe(false);
			expect(first.value).toEqual(dgram);
		} finally {
			client.close();
			await server.close();
		}
	}, 10000);

	it("client send_datagram enforces configured queued byte budget", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: async (s) => {
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"backpressure client send budget incoming datagram",
					async () => undefined,
				);
			},
		});

		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
				limits: {
					maxQueuedBytesGlobal: 511,
					maxQueuedBytesPerSession: 511,
				},
			},
		);
		try {
			// Keep both payloads below the transport limit and straddle the byte cap.
			await expect(
				client.sendDatagram(new Uint8Array(512)),
			).rejects.toMatchObject({ code: E_QUEUE_FULL });
			expect(client.metricsSnapshot().queuedBytes).toBe(0);
			await expect(
				client.sendDatagram(new Uint8Array(511)),
			).resolves.toBeUndefined();
			await waitFor(
				() => client.metricsSnapshot().queuedBytes,
				(n) => n === 0,
			);
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("client receive queue respects configured queued byte budget", async () => {
		const payload = new Uint8Array(256);
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: async (s) => {
				for (let i = 0; i < 16; i++) {
					await s.sendDatagram(payload);
				}
			},
		});

		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
				limits: {
					maxQueuedBytesGlobal: 512,
					maxQueuedBytesPerSession: 512,
				},
			},
		);
		try {
			const queued = await waitFor(
				() => client.metricsSnapshot().queuedBytes,
				(value) => value >= 512,
				3000,
				10,
				"backpressure client receive queued bytes",
			);
			expect(queued).toBe(512);
			for (let i = 0; i < 10; i++) {
				await Bun.sleep(10);
				expect(client.metricsSnapshot().queuedBytes).toBe(512);
			}
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("server sendDatagram waits for queued datagram capacity to be released", async () => {
		const inbound = new Uint8Array(256).fill(0x61);
		const outbound = new Uint8Array([0x62, 0x63, 0x64]);
		let serverSession!: ServerSessionForBackpressure;
		let resolveSession!: (session: ServerSessionForBackpressure) => void;
		const sessionReady = new Promise<ServerSessionForBackpressure>(
			(resolve) => {
				resolveSession = resolve;
			},
		);
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: {
				maxDatagramSize: inbound.byteLength,
				maxQueuedBytesGlobal: inbound.byteLength,
				maxQueuedBytesPerSession: inbound.byteLength,
				backpressureTimeoutMs: 1000,
			},
			onSession: async (s) => {
				serverSession = s;
				resolveSession(s);
			},
		});

		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			await sessionReady;
			await client.sendDatagram(inbound);
			await waitFor(
				() => serverSession.metricsSnapshot().queuedBytes,
				(queued) => queued === inbound.byteLength,
			);

			// Exact per-session capacity leaves no slack for another receive.
			// A second packet distinguishes parking from a receiver that pulls
			// again and drops the packet when the reservation fails.
			await client.sendDatagram(new Uint8Array([0x65]));
			const full = await waitFor(
				() => server.metricsSnapshot(),
				(m) => (m.datagramsSkippedQueueFull ?? 0) >= 1 || m.datagramsIn > 1,
				3_000,
				5,
				"full session receive decision",
			);
			expect(
				full.datagramsSkippedQueueFull,
				"full session must park before a second receive",
			).toBeGreaterThanOrEqual(1);
			expect(full.datagramsIn).toBe(1);
			const serverSend = serverSession.sendDatagram(outbound);
			expect(await expectPending(serverSend, 150)).toBe("pending");

			const serverIncoming = serverSession
				.incomingDatagrams()
				[Symbol.asyncIterator]();
			const received = await nextWithTimeout(
				serverIncoming,
				1000,
				"backpressure server datagram consumption",
			);
			expect(received.done).toBe(false);
			expect(Array.from(received.value)).toEqual(Array.from(inbound));

			await expect(serverSend).resolves.toBeUndefined();

			const clientIncoming = client.incomingDatagrams()[Symbol.asyncIterator]();
			const echoed = await nextWithTimeout(
				clientIncoming,
				1500,
				"backpressure server datagram send",
			);
			expect(echoed.done).toBe(false);
			expect(Array.from(echoed.value)).toEqual(Array.from(outbound));
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("server sendDatagramBatch is refused at the call when its bytes would pass the session cap behind a parked send", async () => {
		const inbound = new Uint8Array(256).fill(0x71);
		let serverSession!: ServerSessionForBackpressure;
		let resolveSession!: (session: ServerSessionForBackpressure) => void;
		const sessionReady = new Promise<ServerSessionForBackpressure>(
			(resolve) => {
				resolveSession = resolve;
			},
		);
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: {
				maxDatagramSize: inbound.byteLength,
				maxQueuedBytesGlobal: inbound.byteLength,
				maxQueuedBytesPerSession: inbound.byteLength,
				backpressureTimeoutMs: 1000,
			},
			onSession: async (s) => {
				serverSession = s;
				resolveSession(s);
			},
		});

		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			await sessionReady;
			await client.sendDatagram(inbound);
			await waitFor(
				() => serverSession.metricsSnapshot().queuedBytes,
				(queued) => queued === inbound.byteLength,
			);
			const parked = serverSession.sendDatagram(
				new Uint8Array([0x72, 0x73, 0x74]),
			);
			expect(await expectPending(parked, 150)).toBe("pending");

			// Each element fits on its own; together they pass the 256-byte cap
			// on top of the 3 bytes already waiting. Only the charge taken at the
			// call refuses them before they wait out the backpressure timeout.
			const batch = serverSession.sendDatagramBatch([
				new Uint8Array(100),
				new Uint8Array(100),
				new Uint8Array(100),
			]);
			expect(
				await expectPending(batch, 500),
				"a batch past the session cap must be refused at the call",
			).toBe("settled");
			const result = await batch;
			expect(result.sent).toBe(0);
			expect(result.error?.code).toBe(E_QUEUE_FULL);
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("server sendDatagram times out under queue pressure instead of failing immediately", async () => {
		const inbound = new Uint8Array(256).fill(0x41);
		let serverSession!: ServerSessionForBackpressure;
		let resolveSession!: (session: ServerSessionForBackpressure) => void;
		const sessionReady = new Promise<ServerSessionForBackpressure>(
			(resolve) => {
				resolveSession = resolve;
			},
		);
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: {
				maxQueuedBytesGlobal: inbound.byteLength,
				maxQueuedBytesPerSession: inbound.byteLength,
				backpressureTimeoutMs: 100,
			},
			onSession: async (s) => {
				serverSession = s;
				resolveSession(s);
			},
		});

		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			await sessionReady;
			await client.sendDatagram(inbound);
			await waitFor(
				() => serverSession.metricsSnapshot().queuedBytes,
				(queued) => queued === inbound.byteLength,
			);

			const before = server.metricsSnapshot();
			const startedAt = performance.now();
			await expect(
				serverSession.sendDatagram(new Uint8Array([0x99])),
			).rejects.toMatchObject({
				code: E_BACKPRESSURE_TIMEOUT,
			});
			expect(performance.now() - startedAt).toBeGreaterThanOrEqual(99);

			const after = server.metricsSnapshot();
			expect(after.backpressureWaitCount).toBe(
				before.backpressureWaitCount + 1,
			);
			expect(after.backpressureTimeoutCount).toBe(
				before.backpressureTimeoutCount + 1,
			);
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("closing a session wakes a blocked server send and balances queued bytes", async () => {
		const inbound = new Uint8Array(256).fill(0x71);
		let serverSession!: ServerSessionForBackpressure;
		let resolveSession!: (session: ServerSessionForBackpressure) => void;
		const sessionReady = new Promise<ServerSessionForBackpressure>(
			(resolve) => {
				resolveSession = resolve;
			},
		);
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: {
				maxQueuedBytesGlobal: inbound.byteLength,
				maxQueuedBytesPerSession: inbound.byteLength,
				backpressureTimeoutMs: 1000,
			},
			onSession: async (session) => {
				serverSession = session;
				resolveSession(session);
			},
		});

		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			await sessionReady;
			await client.sendDatagram(inbound);
			await waitFor(
				() => server.metricsSnapshot().queuedBytesGlobal,
				(queued) => queued === inbound.byteLength,
			);

			const blockedSend = serverSession.sendDatagram(new Uint8Array([0x72]));
			expect(await expectPending(blockedSend, 150)).toBe("pending");

			const closedAt = Date.now();
			serverSession.close({ code: 0x100, reason: "backpressure-close" });
			await expect(blockedSend).rejects.toMatchObject({
				code: E_SESSION_CLOSED,
			});
			expect(Date.now() - closedAt).toBeLessThan(500);
			await waitFor(
				() => server.metricsSnapshot().queuedBytesGlobal,
				(queued) => queued === 0,
				1000,
			);
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);
});

describe("backpressure observability (P1.2)", () => {
	it("backpressure counters exist and have correct shape", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: async (s) => {
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"backpressure observability incoming datagram",
					async (d) => {
						await s.sendDatagram(d);
					},
				);
			},
		});
		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			const data = new Uint8Array([1, 2, 3]);
			await client.sendDatagram(data);
			const iter = client.incomingDatagrams()[Symbol.asyncIterator]();
			const echoed = await nextWithTimeout(iter, 3000, "observability echo");
			expect(echoed.value).toEqual(data);
			const m = server.metricsSnapshot();
			expect(m.backpressureWaitCount).toBe(0);
			expect(m.backpressureTimeoutCount).toBe(0);
		} finally {
			client.close();
			await server.close();
		}
	}, 10000);
});

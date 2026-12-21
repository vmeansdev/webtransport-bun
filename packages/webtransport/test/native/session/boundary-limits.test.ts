/**
 * P0.4: Boundary correctness for limits/rate gates.
 * Tests exact semantics: at limit succeeds, at limit+1 fails.
 */
import { describe, expect, it } from "bun:test";
import {
	connect,
	createServer,
	E_LIMIT_EXCEEDED,
	WebTransportError,
} from "../../../src/index.js";
import {
	forEachWithTimeout,
	nextWithTimeout,
	withTimeout,
} from "../../helpers/harness.js";

async function connectWithRetry(
	url: string,
	opts: Parameters<typeof connect>[1],
	timeoutMs = 6000,
): Promise<Awaited<ReturnType<typeof connect>>> {
	const deadline = Date.now() + timeoutMs;
	let lastErr: unknown;
	while (Date.now() < deadline) {
		try {
			return await connect(url, opts);
		} catch (err) {
			if (!(err instanceof WebTransportError) || err.code !== E_LIMIT_EXCEEDED)
				throw err;
			lastErr = err;
			await Bun.sleep(100);
		}
	}
	throw lastErr ?? new Error("connectWithRetry: timed out");
}

describe("limit boundaries (P0.4)", () => {
	it("maxHandshakesInFlight: excess concurrent handshakes are rejected, capacity recovers", async () => {
		const limit = 2;
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: { maxHandshakesInFlight: limit, maxSessions: 100 },
			onSession: () => {},
		});

		try {
			// A tiny in-flight cap (2) against a large concurrent burst forces the
			// server to reject the overflow: many handshakes are simultaneously past
			// incoming_session.await before any complete, so in-flight exceeds the cap.
			// Single-shot connects (no retry) with a short timeout so rejected attempts
			// — which receive CONNECTION_REFUSED — fail fast instead of retrying.
			const attempts = 24;
			const results = await Promise.all(
				Array.from({ length: attempts }, () =>
					connect(`https://127.0.0.1:${server.address.port}`, {
						tls: { insecureSkipVerify: true },
						limits: { handshakeTimeoutMs: 1500 },
					}).then(
						(s) => ({ ok: true as const, session: s }),
						(e) => ({ ok: false as const, err: e }),
					),
				),
			);

			const succeeded = results.filter(
				(r): r is { ok: true; session: Awaited<ReturnType<typeof connect>> } =>
					r.ok,
			);
			const failed = results.filter((r) => !r.ok);
			for (const s of succeeded) s.session.close();

			// Rejections must occur, and the server must account for them.
			expect(succeeded.length, "burst must also admit clients").toBeGreaterThan(
				0,
			);
			expect(failed.length).toBeGreaterThan(0);
			for (const result of failed) {
				expect(result.err).toBeInstanceOf(WebTransportError);
				expect(result.err).toMatchObject({
					code: E_LIMIT_EXCEEDED,
				});
			}
			const m = server.metricsSnapshot();
			expect(m.limitExceededCount, "one count per burst refusal").toBe(
				failed.length,
			);

			// Successes complete: once the burst drains and in-flight returns to zero,
			// a fresh handshake proceeds normally, proving the cap is not permanent.
			const late = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { insecureSkipVerify: true },
				},
			);
			expect(late).toBeDefined();
			late.close();
		} finally {
			await server.close();
		}
	}, 15000);

	it("maxHandshakesInFlight: a refused burst fully establishes under jittered retry — refusal is load-shaping, not rejection", async () => {
		// The documented client contract (OPERATIONS.md "Admission control"):
		// CONNECTION_REFUSED from this server is a transient admission signal.
		// A synchronized wave deeper than the cap must fully establish once
		// every dial retries with jittered backoff — the same event that reads
		// as an outage to single-shot clients (the test above) is a sub-second
		// hiccup to retrying ones. Measured here so the semantics cannot drift
		// silently: refusals MUST occur AND every client MUST get in.

		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: { maxHandshakesInFlight: 2, maxSessions: 100 },
			onSession: () => {},
		});

		let refusals = 0;
		const dialWithJitteredRetry = async (): Promise<
			Awaited<ReturnType<typeof connect>>
		> => {
			const attempts = 8;
			let lastErr: unknown;
			for (let attempt = 1; attempt <= attempts; attempt += 1) {
				try {
					return await connect(`https://127.0.0.1:${server.address.port}`, {
						tls: { insecureSkipVerify: true },
						limits: { handshakeTimeoutMs: 1500 },
					});
				} catch (err) {
					if (
						!(err instanceof WebTransportError) ||
						err.code !== E_LIMIT_EXCEEDED
					)
						throw err;
					refusals++;
					lastErr = err;
					// Jitter is load-bearing: a fixed timer re-arrives as the
					// same synchronized wave the server just refused.
					const base = 100 * attempt;
					await Bun.sleep(base * (0.5 + Math.random()));
				}
			}
			throw lastErr;
		};

		try {
			const burst = 24;
			const started = performance.now();
			const settled = await Promise.allSettled(
				Array.from({ length: burst }, () => dialWithJitteredRetry()),
			);
			const elapsedMs = performance.now() - started;
			const sessions = settled.map((result) => {
				if (result.status === "rejected") throw result.reason;
				return result.value;
			});

			// Every client established — zero terminal failures.
			expect(sessions.length).toBe(burst);
			// The wave really was refused at the boundary (the retry path was
			// exercised, not bypassed by a lucky drain).
			const m = server.metricsSnapshot();
			expect(
				refusals,
				"retry path must observe capacity errors",
			).toBeGreaterThan(0);
			expect(m.limitExceededCount, "one count per retried refusal").toBe(
				refusals,
			);
			expect(m.sessionsActive).toBe(burst);
			// "Hiccup, not outage": the whole burst clears well inside the
			// retry schedule's own worst case.
			expect(elapsedMs).toBeLessThan(10_000);

			for (const s of sessions) s.close();
		} finally {
			await server.close();
		}
	}, 20000);

	it("maxSessions: exactly limit sessions accepted, limit+1 rejected", async () => {
		const limit = 2;
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: { maxSessions: limit, maxHandshakesInFlight: 10 },
			onSession: () => {},
		});

		try {
			const accepted = [];
			for (let i = 0; i < limit; i++) {
				accepted.push(
					await connectWithRetry(`https://127.0.0.1:${server.address.port}`, {
						tls: { insecureSkipVerify: true },
					}),
				);
			}
			expect(accepted.length).toBe(limit);

			const beforeRefusal = server.metricsSnapshot().limitExceededCount;
			// A single excess CONNECT must account for exactly one refusal.
			await expect(
				connect(`https://127.0.0.1:${server.address.port}`, {
					tls: { insecureSkipVerify: true },
				}),
			).rejects.toMatchObject({ code: E_LIMIT_EXCEEDED });

			// The cap held: only the admitted sessions are live, and both of them
			// are still open.
			const m = server.metricsSnapshot();
			expect(m.sessionsActive).toBe(limit);
			expect(
				m.limitExceededCount - beforeRefusal,
				"single excess admission count",
			).toBe(1);
			for (const session of accepted) {
				const ended = await Promise.race([
					session.closed.then(() => true),
					Bun.sleep(0).then(() => false),
				]);
				expect(ended).toBe(false);
			}

			for (const session of accepted) session.close();
		} finally {
			await server.close();
		}
	}, 15000);

	it("maxStreamsPerSessionBidi: exactly limit streams succeed, limit+1 returns E_LIMIT_EXCEEDED", async () => {
		const cap = 3;
		let serverSession: any = null;
		let resolveServerReady!: () => void;
		const serverReady = new Promise<void>((resolve) => {
			resolveServerReady = resolve;
		});
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: { maxStreamsPerSessionBidi: cap, maxStreamsGlobal: 50000 },
			onSession: async (s) => {
				serverSession = s;
				resolveServerReady();
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"boundary limits server bidi incoming datagram",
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
			await withTimeout(serverReady, 3000, "server stream session");
			expect(serverSession).not.toBeNull();

			const opened: any[] = [];
			for (let i = 0; i < cap; i++) {
				opened.push(await serverSession.createBidirectionalStream());
			}
			expect(opened.length).toBe(cap);

			await expect(
				serverSession.createBidirectionalStream(),
			).rejects.toMatchObject({
				code: E_LIMIT_EXCEEDED,
			});
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("maxStreamsPerSessionUni: exactly limit streams succeed, limit+1 returns E_LIMIT_EXCEEDED", async () => {
		const cap = 3;
		let serverSession: any = null;
		let resolveServerReady!: () => void;
		const serverReady = new Promise<void>((resolve) => {
			resolveServerReady = resolve;
		});
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: { maxStreamsPerSessionUni: cap, maxStreamsGlobal: 50000 },
			onSession: async (s) => {
				serverSession = s;
				resolveServerReady();
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"boundary limits server uni incoming datagram",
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
			await withTimeout(serverReady, 3000, "server stream session");
			expect(serverSession).not.toBeNull();

			const opened: any[] = [];
			for (let i = 0; i < cap; i++) {
				opened.push(await serverSession.createUnidirectionalStream());
			}
			expect(opened.length).toBe(cap);

			await expect(
				serverSession.createUnidirectionalStream(),
			).rejects.toMatchObject({
				code: E_LIMIT_EXCEEDED,
			});
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("waitUntilAvailable: createBidirectionalStream waits for capacity and succeeds before timeout", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: {
				maxStreamsPerSessionBidi: 1,
				maxStreamsGlobal: 50000,
				backpressureTimeoutMs: 1500,
			},
			onSession: async (s) => {
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"boundary limits waitUntilAvailable incoming datagram",
					async () => undefined,
				);
			},
		});

		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
				limits: { maxStreamsPerSessionBidi: 1, backpressureTimeoutMs: 1500 },
			},
		);
		try {
			const first = await client.createBidirectionalStream();
			const secondPromise = withTimeout(
				client.createBidirectionalStream({ waitUntilAvailable: true }),
				1500,
				"waitUntilAvailable stream",
			);
			expect(
				await Promise.race([
					secondPromise.then(() => "opened"),
					Bun.sleep(100).then(() => "pending"),
				]),
			).toBe("pending");
			first.destroy();
			const second = await secondPromise;
			expect(second).toBeDefined();
			second.destroy();
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("server session datagram limits are isolated per server instance", async () => {
		let resolveA!: (
			session: import("../../../src/index.js").ServerSession,
		) => void;
		const readyA = new Promise<import("../../../src/index.js").ServerSession>(
			(resolve) => {
				resolveA = resolve;
			},
		);
		const serverA = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: { maxDatagramSize: 8 },
			onSession: async (s) => {
				resolveA(s);
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"boundary limits serverA incoming datagram",
					async () => undefined,
				);
			},
		});

		let serverBSession: any = null;
		let resolveServerBReady!: () => void;
		const serverBReady = new Promise<void>((r) => {
			resolveServerBReady = r;
		});
		const serverB = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: { maxDatagramSize: 1200 },
			onSession: async (s) => {
				serverBSession = s;
				resolveServerBReady();
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"boundary limits serverB incoming datagram",
					async () => undefined,
				);
			},
		});

		let clientA: Awaited<ReturnType<typeof connect>> | undefined;
		const clientB = await connectWithRetry(
			`https://127.0.0.1:${serverB.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			clientA = await connectWithRetry(
				`https://127.0.0.1:${serverA.address.port}`,
				{
					tls: { insecureSkipVerify: true },
				},
			);
			const sessionA = await Promise.race([
				readyA,
				Bun.sleep(2000).then(() => {
					throw new Error("timeout waiting for server A session");
				}),
			]);
			await expect(
				sessionA.sendDatagram(new Uint8Array(64)),
			).rejects.toMatchObject({ code: "E_QUEUE_FULL" });
			await Promise.race([
				serverBReady,
				Bun.sleep(2000).then(() => {
					throw new Error("timeout waiting for server B session");
				}),
			]);
			await expect(
				serverBSession.sendDatagram(new Uint8Array(64)),
			).resolves.toBe(undefined);
		} finally {
			clientA?.close();
			clientB.close();
			await serverB.close();
			await serverA.close();
		}
	}, 15000);

	it("server.close only closes sessions owned by that server instance", async () => {
		const serverA = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		let resolveB!: (s: import("../../../src/index.js").ServerSession) => void;
		const readyB = new Promise<import("../../../src/index.js").ServerSession>(
			(resolve) => {
				resolveB = resolve;
			},
		);
		const serverB = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: resolveB,
		});
		let clientA: Awaited<ReturnType<typeof connect>> | undefined;
		let clientB: Awaited<ReturnType<typeof connect>> | undefined;
		try {
			clientB = await connectWithRetry(
				`https://127.0.0.1:${serverB.address.port}`,
				{ tls: { insecureSkipVerify: true } },
			);
			const sessionB = await withTimeout(readyB, 2000, "server B accepted");
			clientA = await connectWithRetry(
				`https://127.0.0.1:${serverA.address.port}`,
				{ tls: { insecureSkipVerify: true } },
			);
			expect(serverA.metricsSnapshot().sessionsActive).toBe(1);
			expect(serverB.metricsSnapshot().sessionsActive).toBe(1);
			await serverA.close();
			expect(
				await withTimeout(clientA.closed, 5000, "owned session closed"),
			).toMatchObject({ code: 3993, reason: "E_SERVER_CLOSING" });
			expect(serverA.metricsSnapshot().sessionsActive).toBe(0);
			expect(
				serverB.metricsSnapshot().sessionsActive,
				"other server retains its session",
			).toBe(1);
			const payload = new Uint8Array(64).fill(0x5a);
			await expect(sessionB.sendDatagram(payload)).resolves.toBeUndefined();
			const packet = await nextWithTimeout(
				clientB.incomingDatagrams()[Symbol.asyncIterator](),
				2000,
				"B remains usable after A shutdown",
			);
			expect(packet.done).toBe(false);
			expect(packet.value).toEqual(new Uint8Array(64).fill(0x5a));
		} finally {
			clientA?.close();
			clientB?.close();
			await Promise.all([serverA.close(), serverB.close()]);
		}
	}, 15000);
});

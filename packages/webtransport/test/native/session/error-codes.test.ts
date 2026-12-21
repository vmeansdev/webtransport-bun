/**
 * P0.2: Tests that stable error codes E_RATE_LIMITED, E_SESSION_IDLE_TIMEOUT,
 * and E_STOP_SENDING are emitted by runtime paths.
 */

import { describe, expect, it } from "bun:test";
import {
	connect,
	createServer,
	E_RATE_LIMITED,
	E_SESSION_IDLE_TIMEOUT,
	E_STOP_SENDING,
	E_STREAM_RESET,
	WebTransportError,
	WT_RESET,
	WT_STOP_SENDING,
} from "../../../src/index.js";
import {
	nextWithTimeout,
	readWithTimeout,
	waitFor,
	withHarness,
	withTimeout,
} from "../../helpers/harness.js";

async function connectWithRateLimitRetry(
	url: string,
	timeoutMs: number,
): Promise<Awaited<ReturnType<typeof connect>>> {
	const deadline = Date.now() + timeoutMs;
	let lastErr: unknown = null;
	while (Date.now() < deadline) {
		try {
			return await connect(url, {
				tls: { insecureSkipVerify: true },
			});
		} catch (e) {
			lastErr = e;
			if (!(e instanceof WebTransportError) || e.code !== E_RATE_LIMITED) {
				throw e;
			}
			await Bun.sleep(150);
		}
	}
	throw lastErr ?? new Error("timed out waiting for connect");
}

describe("P0.2 stable error codes", () => {
	it("E_SESSION_IDLE_TIMEOUT: session closed due to idle has E_SESSION_IDLE_TIMEOUT in close info", async () => {
		await withHarness(async (h) => {
			let serverSession: any = null;
			const server = h.track(
				createServer({
					port: 0,
					tls: { certPem: "", keyPem: "" },
					limits: { idleTimeoutMs: 1000 },
					onSession: (s) => {
						serverSession = s;
					},
				}),
			);
			await Bun.sleep(1500);

			const beforeConnect = performance.now();
			const client = h.track(
				await connectWithRateLimitRetry(
					`https://127.0.0.1:${server.address.port}`,
					4000,
				),
			);
			await waitFor(
				() => serverSession,
				Boolean,
				4000,
				25,
				"server onSession acceptance",
			);
			const info = await withTimeout(serverSession.closed, 5000, "idle close");
			client.close();

			expect(performance.now() - beforeConnect).toBeGreaterThanOrEqual(1000);
			expect(info).toMatchObject({
				code: 3990,
				reason: E_SESSION_IDLE_TIMEOUT,
			});
		});
	}, 15000);

	it("E_RATE_LIMITED: handshake rate limit rejects with E_RATE_LIMITED", async () => {
		await withHarness(async (h) => {
			const logs: Array<{ level: string; msg: string }> = [];
			let accepted = 0;
			const server = h.track(
				createServer({
					port: 0,
					tls: { certPem: "", keyPem: "" },
					debug: true,
					rateLimits: {
						// A token takes 20 s to refill, beyond the entire test deadline.
						handshakesPerSec: 0.05,
						handshakesBurst: 1,
						handshakesBurstPerPrefix: 1,
					},
					log: (event) => {
						logs.push({ level: event.level, msg: event.msg });
					},
					onSession: () => {
						accepted++;
					},
				}),
			);
			await Bun.sleep(1500);

			const c1 = h.track(
				await connectWithRateLimitRetry(
					`https://127.0.0.1:${server.address.port}`,
					4000,
				),
			);
			await waitFor(
				() => accepted,
				(count) => count === 1,
				2000,
				10,
				"first admission",
			);
			const baseline = server.metricsSnapshot();
			expect(baseline.sessionsActive).toBe(1);
			const refused = async () => {
				const error = await withTimeout(
					connect(`https://127.0.0.1:${server.address.port}`, {
						tls: { insecureSkipVerify: true },
					}).then(
						(c) => {
							h.track(c);
							return null;
						},
						(reason: unknown) => reason,
					),
					3000,
					"handshake refusal",
				);
				expect(error, "dial must be refused with a typed error").toBeInstanceOf(
					WebTransportError,
				);
				expect(error, "handshake refusal code").toMatchObject({
					code: E_RATE_LIMITED,
				});
			};
			await refused();
			expect(server.metricsSnapshot().sessionsActive).toBe(1);
			expect(
				server.metricsSnapshot().rateLimitedCount - baseline.rateLimitedCount,
			).toBe(1);
			// The first refusal can also arise from per-IP or prefix occupancy.
			// Release the original session so only the depleted token bucket binds.
			c1.close();
			await withTimeout(c1.closed, 3000, "client releases IP slot");
			await waitFor(
				() => server.metricsSnapshot().sessionsActive,
				(n) => n === 0,
				3000,
				10,
				"free IP and prefix slots",
			);
			await refused();
			const after = server.metricsSnapshot();
			expect(after.sessionsActive).toBe(0);
			expect(
				after.rateLimitedCount - baseline.rateLimitedCount,
				"two separately counted handshake refusals",
			).toBe(2);
			expect(after.limitExceededCount).toBe(baseline.limitExceededCount);
			expect(accepted, "refused connections never reach onSession").toBe(1);
			const acceptedLogs = logs.filter((entry) =>
				entry.msg.includes("session accepted"),
			);
			expect(acceptedLogs).toHaveLength(1);
		});
	}, 15000);

	it("E_STOP_SENDING: write after peer stopSending throws E_STOP_SENDING", async () => {
		await withHarness(async (h) => {
			let stopSendingCalled = false;
			const server = h.track(
				createServer({
					port: 0,
					tls: { certPem: "", keyPem: "" },
					onSession: async (s) => {
						const incoming =
							s.incomingBidirectionalStreams[Symbol.asyncIterator]();
						const next = await nextWithTimeout(
							incoming,
							5000,
							"stopSending server incoming bidi",
						);
						if (!next.done && next.value) {
							const duplex = next.value;
							const reader = duplex.readable.getReader();
							const first = await readWithTimeout(
								reader,
								5000,
								"stopSending server first bidi chunk",
							);
							if (!first.done) {
								(duplex as any)[WT_STOP_SENDING](0);
								stopSendingCalled = true;
							}
							reader.releaseLock();
						}
					},
				}),
			);
			await Bun.sleep(1500);

			const client = h.track(
				await connect(`https://127.0.0.1:${server.address.port}`, {
					tls: { insecureSkipVerify: true },
				}),
			);
			const stream = await client.createBidirectionalStream();
			const event = new Promise<unknown>((resolve) =>
				stream.once("error", resolve),
			);
			stream.write(Buffer.from("hello"));
			await waitFor(
				() => stopSendingCalled,
				Boolean,
				4000,
				50,
				"stopSending callback",
			);
			await Bun.sleep(300);

			const callback = new Promise<unknown>((resolve) => {
				stream.write(Buffer.from("x"), (error) => resolve(error));
			});
			const expected = {
				code: E_STOP_SENDING,
				source: "stream",
				streamErrorCode: 0,
			};
			const callbackError = await withTimeout(
				callback,
				3000,
				"write callback after STOP_SENDING",
			);
			expect(
				callbackError,
				"first write must fail independently of the error event",
			).toBeInstanceOf(WebTransportError);
			expect(
				callbackError,
				"first write carries peer STOP_SENDING",
			).toMatchObject(expected);
			const eventError = await withTimeout(
				event,
				3000,
				"error event after STOP_SENDING",
			);
			expect(eventError).toBeInstanceOf(WebTransportError);
			expect(eventError, "error event carries peer STOP_SENDING").toMatchObject(
				expected,
			);
		});
	}, 15000);

	it("E_STREAM_RESET: read errors when peer resets stream", async () => {
		await withHarness(async (h) => {
			const server = h.track(
				createServer({
					port: 0,
					tls: { certPem: "", keyPem: "" },
					onSession: async (s) => {
						const incoming =
							s.incomingBidirectionalStreams[Symbol.asyncIterator]();
						const next = await nextWithTimeout(
							incoming,
							5000,
							"E_STREAM_RESET incoming bidi",
						);
						if (!next.done && next.value) {
							const duplex = next.value;
							(duplex as any)[WT_RESET](42);
						}
					},
				}),
			);
			await Bun.sleep(300);

			const client = h.track(
				await connect(`https://127.0.0.1:${server.address.port}`, {
					tls: { insecureSkipVerify: true },
				}),
			);
			const stream = await client.createBidirectionalStream();
			let err: unknown = null;
			const errPromise = new Promise<void>((resolve) => {
				stream.once("error", (e) => {
					err = e;
					resolve();
				});
			});
			await new Promise<void>((resolve, reject) => {
				stream.write(Buffer.from("trigger"), (e?: Error | null) =>
					e ? reject(e) : resolve(),
				);
			});

			stream.resume();
			await Promise.race([errPromise, Bun.sleep(3000)]);

			expect(err).toBeInstanceOf(WebTransportError);
			expect(err).toMatchObject({
				code: E_STREAM_RESET,
				source: "stream",
				streamErrorCode: 42,
			});
		});
	}, 15000);
});

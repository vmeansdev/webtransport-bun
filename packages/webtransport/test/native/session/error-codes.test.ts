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
import { nextPort } from "../../helpers/network.js";

const BASE_PORT = 14700;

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
			const port = nextPort(BASE_PORT, 400);
			let serverSession: any = null;
			h.track(
				createServer({
					port,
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
				await connectWithRateLimitRetry(`https://127.0.0.1:${port}`, 4000),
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
			const port = nextPort(BASE_PORT, 400);
			const logs: Array<{ level: string; msg: string }> = [];
			h.track(
				createServer({
					port,
					tls: { certPem: "", keyPem: "" },
					debug: true,
					rateLimits: {
						handshakesPerSec: 2,
						handshakesBurst: 1,
						handshakesBurstPerPrefix: 1,
					},
					log: (event) => {
						logs.push({ level: event.level, msg: event.msg });
					},
					onSession: () => {},
				}),
			);
			await Bun.sleep(1500);

			const c1 = h.track(
				await connectWithRateLimitRetry(`https://127.0.0.1:${port}`, 4000),
			);
			await Bun.sleep(10);
			let err: unknown = null;
			for (let i = 0; i < 4; i++) {
				try {
					const c = h.track(
						await connect(`https://127.0.0.1:${port}`, {
							tls: { insecureSkipVerify: true },
						}),
					);
					c.close();
				} catch (e) {
					if (e instanceof WebTransportError && e.code === E_RATE_LIMITED) {
						err = e;
						break;
					}
					err = e;
				}
				await Bun.sleep(20);
			}
			c1.close();

			expect(err).toBeInstanceOf(WebTransportError);
			expect(err).toMatchObject({ code: E_RATE_LIMITED });
			const acceptedLogs = logs.filter((entry) =>
				entry.msg.includes("session accepted"),
			);
			expect(acceptedLogs).toHaveLength(1);
		});
	}, 15000);

	it("E_STOP_SENDING: write after peer stopSending throws E_STOP_SENDING", async () => {
		await withHarness(async (h) => {
			const port = nextPort(BASE_PORT, 400);
			let stopSendingCalled = false;
			h.track(
				createServer({
					port,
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
				await connect(`https://127.0.0.1:${port}`, {
					tls: { insecureSkipVerify: true },
				}),
			);
			const stream = await client.createBidirectionalStream();
			let err: unknown;
			const errPromise = new Promise<void>((r) => {
				stream.on("error", (e: any) => {
					err = e;
					r();
				});
			});
			stream.write(Buffer.from("hello"));
			await waitFor(
				() => stopSendingCalled,
				Boolean,
				4000,
				50,
				"stopSending callback",
			);
			await Bun.sleep(300);

			const writeWithCallback = (): Promise<void> =>
				new Promise((resolve, reject) => {
					stream.write(Buffer.from("x"), (e: any) => {
						if (e) {
							err = e;
							reject(e);
						} else resolve();
					});
				});
			for (let i = 0; i < 20; i++) {
				try {
					await writeWithCallback();
				} catch {
					break;
				}
				await Bun.sleep(50);
			}
			if (!err) await Promise.race([errPromise, Bun.sleep(500)]);
			expect(err).toBeInstanceOf(WebTransportError);
			expect(err).toMatchObject({
				code: E_STOP_SENDING,
				source: "stream",
				streamErrorCode: 0,
			});
		});
	}, 15000);

	it("E_STREAM_RESET: read errors when peer resets stream", async () => {
		await withHarness(async (h) => {
			const port = nextPort(BASE_PORT, 400);
			h.track(
				createServer({
					port,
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
				await connect(`https://127.0.0.1:${port}`, {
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

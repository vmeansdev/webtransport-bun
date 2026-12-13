/**
 * P2.3 / P2.3-A: Fairness and abuse resistance validation.
 * - Contention tests prove non-starvation for compliant clients.
 * - Rate-limit enforcement returns correct stable codes and metrics.
 * - Explicit non-starvation: compliant makes forward progress after abusive burst.
 */

import { afterEach, describe, expect, it } from "bun:test";
import { connect, createServer } from "../../../src/index.js";
import {
	createHarness,
	forEachWithTimeout,
	nextWithTimeout,
} from "../../helpers/harness.js";
import { connectWithRetry, nextPort } from "../../helpers/network.js";

const harness = createHarness();

afterEach(async () => {
	await harness.cleanup();
});

function trackedCreateServer(...args: Parameters<typeof createServer>) {
	return harness.track(createServer(...args));
}

function trackedCreateServerWithPortRetry(
	base: number,
	spread: number,
	makeOptions: (port: number) => Parameters<typeof createServer>[0],
	maxAttempts = 8,
) {
	let lastErr: unknown;
	for (let attempt = 0; attempt < maxAttempts; attempt++) {
		const port = nextPort(base, spread);
		try {
			return {
				port,
				server: trackedCreateServer(makeOptions(port)),
			};
		} catch (err) {
			lastErr = err;
			if (!String(err).includes("Address already in use")) {
				throw err;
			}
		}
	}
	throw lastErr ?? new Error("failed to allocate server port");
}

async function trackedConnect(...args: Parameters<typeof connect>) {
	return harness.track(await connectWithRetry(args[0], args[1]));
}

async function tryConnectOnce(
	url: string,
	opts: Parameters<typeof connect>[1],
): Promise<Awaited<ReturnType<typeof connect>> | null> {
	try {
		return await connect(url, opts);
	} catch (error) {
		if ((error as { code?: string })?.code !== "E_RATE_LIMITED") throw error;
		return null;
	}
}

async function assertUsable(c: Awaited<ReturnType<typeof connect>>) {
	const payload = Uint8Array.of(1, 2, 3);
	await c.sendDatagram(payload);
	const echoed = await nextWithTimeout(
		c.incomingDatagrams()[Symbol.asyncIterator](),
		2000,
		"fairness datagram echo",
	);
	expect(echoed.done).toBe(false);
	expect(Array.from(echoed.value ?? [])).toEqual([1, 2, 3]);
}

describe("fairness and abuse resistance (P2.3)", () => {
	it("compliant client recovers after rate limit: tokens refill, new connections succeed", async () => {
		const { port, server } = trackedCreateServerWithPortRetry(
			12100,
			1000,
			(port) => ({
				port,
				tls: { certPem: "", keyPem: "" },
				rateLimits: {
					handshakesPerSec: 10,
					handshakesBurst: 2,
					handshakesBurstPerPrefix: 5,
				},
				onSession: (s) => {
					void (async () => {
						await forEachWithTimeout(
							s.incomingDatagrams(),
							5000,
							"fairness refill incoming datagram",
							async (d) => {
								await s.sendDatagram(d);
							},
						);
					})().catch(() => {});
				},
			}),
		);

		const c1 = await trackedConnect(`https://127.0.0.1:${port}`, {
			tls: { insecureSkipVerify: true },
		});
		const c2 = await trackedConnect(`https://127.0.0.1:${port}`, {
			tls: { insecureSkipVerify: true },
		});
		const burstAttempts = await Promise.all(
			Array.from({ length: 3 }, () =>
				tryConnectOnce(`https://127.0.0.1:${port}`, {
					tls: { insecureSkipVerify: true },
					limits: { handshakeTimeoutMs: 400 },
				}),
			),
		);
		const burstSucceeded = burstAttempts.filter((s) => s !== null);
		for (const s of burstSucceeded) harness.track(s);
		const failedCount = burstAttempts.length - burstSucceeded.length;
		const rateLimitedCount = server.metricsSnapshot().rateLimitedCount;
		expect(failedCount).toBeGreaterThanOrEqual(1);
		expect(rateLimitedCount).toBeGreaterThanOrEqual(1);

		for (const client of burstSucceeded) client.close();

		c1.close();
		c2.close();
		await Bun.sleep(1500);

		const c3 = await trackedConnect(`https://127.0.0.1:${port}`, {
			tls: { insecureSkipVerify: true },
		});
		await assertUsable(c3);
		c3.close();

		await server.close();
	}, 15000);

	it("rate limit returns E_RATE_LIMITED and increments rateLimitedCount", async () => {
		const { port, server } = trackedCreateServerWithPortRetry(
			12100,
			1000,
			(port) => ({
				port,
				tls: { certPem: "", keyPem: "" },
				rateLimits: {
					handshakesPerSec: 2,
					handshakesBurst: 1,
					handshakesBurstPerPrefix: 1,
				},
				onSession: () => {},
			}),
		);
		try {
			await Bun.sleep(1500);

			const first = await trackedConnect(`https://127.0.0.1:${port}`, {
				tls: { insecureSkipVerify: true },
				limits: { handshakeTimeoutMs: 1500 },
			});

			let sawReject = false;
			for (let i = 0; i < 5; i++) {
				const c = await tryConnectOnce(`https://127.0.0.1:${port}`, {
					tls: { insecureSkipVerify: true },
					limits: { handshakeTimeoutMs: 500 },
				});
				if (c) {
					harness.track(c);
					c.close();
				} else {
					sawReject = true;
					break;
				}
				await Bun.sleep(50);
			}
			expect(sawReject).toBe(true);

			const m = server.metricsSnapshot();
			expect(m.rateLimitedCount).toBeGreaterThanOrEqual(1);
			first.close();
		} finally {
			await server.close();
		}
	}, 15000);

	it("per-IP burst: successes respect the burst plus elapsed refill periods, excess rejected with rate limit", async () => {
		const burst = 3;
		const { port, server } = trackedCreateServerWithPortRetry(
			12100,
			1000,
			(port) => ({
				port,
				tls: { certPem: "", keyPem: "" },
				rateLimits: {
					// Keep refill slow so this remains a true burst-boundary test.
					handshakesPerSec: 1,
					handshakesBurst: burst,
					handshakesBurstPerPrefix: burst + 10,
				},
				onSession: () => {},
			}),
		);

		const started = performance.now();
		const results = await Promise.all(
			Array.from({ length: burst + 5 }, () =>
				tryConnectOnce(`https://127.0.0.1:${port}`, {
					tls: { insecureSkipVerify: true },
					limits: { handshakeTimeoutMs: 500 },
				}),
			),
		);
		const succeeded = results.filter((r) => r !== null).length;
		const rejected = results.filter((r) => r === null).length;

		const refills = Math.floor((performance.now() - started) / 1000);
		expect(succeeded).toBeGreaterThan(0);
		expect(succeeded).toBeLessThanOrEqual(burst + refills);
		expect(rejected).toBeGreaterThanOrEqual(1);

		const m = server.metricsSnapshot();
		expect(m.rateLimitedCount).toBeGreaterThanOrEqual(1);

		for (const c of results) {
			if (c) {
				harness.track(c);
				c.close();
			}
		}
		await server.close();
	}, 15000);

	describe("P2.3-A: non-starvation under contention", () => {
		it("compliant connects within refill window after abusive burst (tokens refill, no permanent starvation)", async () => {
			const burst = 2;
			const { port, server } = trackedCreateServerWithPortRetry(
				12100,
				1000,
				(port) => ({
					port,
					tls: { certPem: "", keyPem: "" },
					rateLimits: {
						handshakesPerSec: 5,
						handshakesBurst: burst,
						handshakesBurstPerPrefix: burst + 5,
					},
					onSession: (s) => {
						void forEachWithTimeout(
							s.incomingDatagrams(),
							5000,
							"refill datagrams",
							async (d) => {
								await s.sendDatagram(d);
							},
						).catch(() => {});
					},
				}),
			);

			const abusive: Promise<Awaited<ReturnType<typeof connect>> | null>[] = [];
			for (let i = 0; i < burst + 3; i++) {
				abusive.push(
					tryConnectOnce(`https://127.0.0.1:${port}`, {
						tls: { insecureSkipVerify: true },
						limits: { handshakeTimeoutMs: 500 },
					}),
				);
			}
			const abusiveResults = await Promise.all(abusive);
			for (const c of abusiveResults) {
				if (c) {
					harness.track(c);
					c.close();
				}
			}

			const mAfterBurst = server.metricsSnapshot();
			expect(mAfterBurst.rateLimitedCount).toBeGreaterThanOrEqual(1);

			const refillMs = 1200;
			await Bun.sleep(refillMs);

			const compliant = await trackedConnect(`https://127.0.0.1:${port}`, {
				tls: { insecureSkipVerify: true },
			});
			await assertUsable(compliant);
			compliant.close();

			await server.close();
		}, 15000);

		it("high-contention: abusive hammer vs compliant retries; compliant eventually succeeds", async () => {
			const { port, server } = trackedCreateServerWithPortRetry(
				12100,
				1000,
				(port) => ({
					port,
					tls: { certPem: "", keyPem: "" },
					rateLimits: {
						handshakesPerSec: 4,
						handshakesBurst: 2,
						handshakesBurstPerPrefix: 6,
					},
					onSession: (s) => {
						void (async () => {
							await forEachWithTimeout(
								s.incomingDatagrams(),
								5000,
								"fairness contention incoming datagram",
								async (d) => {
									await s.sendDatagram(d);
								},
							);
						})().catch(() => {});
					},
				}),
			);

			// Deterministic trip: fire a concurrent burst that exceeds both the
			// per-IP burst (2) and per-prefix burst (6) in a single refill window,
			// so the token bucket rejects some handshakes for certain.
			const burst = await Promise.all(
				Array.from({ length: 12 }, () =>
					tryConnectOnce(`https://127.0.0.1:${port}`, {
						tls: { insecureSkipVerify: true },
						limits: { handshakeTimeoutMs: 500 },
					}),
				),
			);
			for (const c of burst) c?.close();
			expect(burst.filter((c) => c === null).length).toBeGreaterThan(0);
			// Begin the compliant trial only after witnessing an abusive rejection.
			// Keep issuing bounded attempts while the compliant caller retries.
			const pressure = (async () => {
				for (let i = 0; i < 15; i++) {
					const client = await tryConnectOnce(`https://127.0.0.1:${port}`, {
						tls: { insecureSkipVerify: true },
						limits: { handshakeTimeoutMs: 500 },
					});
					client?.close();
					await Bun.sleep(200);
				}
			})();
			const progress = (async () => {
				const deadline = Date.now() + 8000;
				while (Date.now() < deadline) {
					const c = await tryConnectOnce(`https://127.0.0.1:${port}`, {
						tls: { insecureSkipVerify: true },
						limits: { handshakeTimeoutMs: 1000 },
					});
					if (c) {
						try {
							await assertUsable(c);
						} finally {
							c.close();
						}
						return;
					}
					await Bun.sleep(400);
				}
				throw Error("compliant client starved after burst");
			})();
			await Promise.all([pressure, progress]);

			// The abusive burst deterministically exceeded the rate limit.
			const m = server.metricsSnapshot();
			expect(m.rateLimitedCount).toBeGreaterThanOrEqual(1);

			await server.close();
		}, 20000);
	});
});

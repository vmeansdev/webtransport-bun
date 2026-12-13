/**
 * P3.2: Adversarial transport tests — malformed/fuzz-like sequences, churn patterns.
 * Verifies server withstands abuse without panic; metrics and drain behavior remain sane.
 */

import { describe, expect, it } from "bun:test";
import { type connect, createServer } from "../../../src/index.js";
import {
	collectWithTimeout,
	forEachWithTimeout,
	nextWithTimeout,
	waitFor,
	withHarness,
	withTimeout,
} from "../../helpers/harness.js";
import { connectWithRetry, nextPort } from "../../helpers/network.js";

const BASE_PORT = 14800;

describe("adversarial transport (P3.2)", () => {
	it("connection churn: rapid connect/disconnect does not panic, metrics drain", async () => {
		await withHarness(async (h) => {
			const port = nextPort(BASE_PORT, 400);
			let accepted = 0;
			const server = h.track(
				createServer({
					port,
					tls: { certPem: "", keyPem: "" },
					onSession: () => {
						accepted++;
					},
				}),
			);
			const cycles = 20;
			for (let i = 0; i < cycles; i++) {
				const client = h.track(
					await connectWithRetry(`https://127.0.0.1:${port}`, {
						tls: { insecureSkipVerify: true },
					}),
				);
				client.close();
				await Bun.sleep(30);
			}

			const m = await waitFor(
				() => server.metricsSnapshot(),
				(snapshot) =>
					snapshot.sessionsActive === 0 && snapshot.streamsActive === 0,
				5000,
				20,
				"churn drained",
			);
			expect(accepted).toBe(cycles);
			expect(m.sessionsActive).toBe(0);
			expect(m.streamsActive).toBe(0);
		});
	}, 30000);

	it("stream churn: rapid stream open/close under limit does not panic", async () => {
		await withHarness(async (h) => {
			const port = nextPort(BASE_PORT, 400);
			const server = h.track(
				createServer({
					port,
					tls: { certPem: "", keyPem: "" },
					limits: { maxStreamsPerSessionBidi: 10, maxStreamsPerSessionUni: 10 },
					onSession: () => {},
				}),
			);
			const client = h.track(
				await connectWithRetry(`https://127.0.0.1:${port}`, {
					tls: { insecureSkipVerify: true },
				}),
			);

			const endings = Array.from({ length: 8 }, async (_, i) => {
				const stream = await client.createBidirectionalStream();
				await new Promise<void>((resolve, reject) => {
					stream.once("error", reject);
					stream.end(Buffer.from([i]), (error?: Error | null) => {
						if (error) reject(error);
						else resolve();
					});
				});
			});
			await withTimeout(Promise.all(endings), 5000, "stream churn FINs");

			// Unaccepted incoming streams retain their slots, even after peer FIN.
			const mDuring = await waitFor(
				() => server.metricsSnapshot(),
				(snapshot) => snapshot.streamsActive === 8,
				5000,
				20,
				"eight unaccepted streams",
			);
			expect(mDuring.streamsActive).toBe(8);

			client.close();
			const mAfter = await waitFor(
				() => server.metricsSnapshot(),
				(snapshot) =>
					snapshot.sessionsActive === 0 && snapshot.streamsActive === 0,
				5000,
				20,
				"stream churn drained",
			);
			expect(mAfter.streamsActive).toBe(0);
			expect(mAfter.sessionsActive).toBe(0);
		});
	}, 25000);

	it("mixed churn: concurrent connect/disconnect + stream + datagram stress", async () => {
		await withHarness(async (h) => {
			const port = nextPort(BASE_PORT, 400);
			const server = h.track(
				createServer({
					port,
					tls: { certPem: "", keyPem: "" },
					limits: { maxSessions: 8, maxStreamsPerSessionBidi: 5 },
					onSession: async (s) => {
						// An echo proves both transport paths reached this session.
						const [data, stream] = await Promise.all([
							nextWithTimeout(
								s.incomingDatagrams()[Symbol.asyncIterator](),
								5000,
								"mixed datagram",
							),
							nextWithTimeout(
								s.incomingBidirectionalStreams[Symbol.asyncIterator](),
								5000,
								"mixed stream",
							),
						]);
						if (data.done || stream.done)
							throw new Error("session ended before mixed traffic");
						const chunks = await collectWithTimeout(
							stream.value.readable,
							5000,
							"mixed stream body",
						);
						if (!Buffer.concat(chunks).equals(Buffer.alloc(100, data.value[0])))
							throw new Error("mixed stream payload mismatch");
						await s.sendDatagram(data.value);
					},
				}),
			);
			const connectDisconnect = async (id: number) => {
				const c = h.track(
					await connectWithRetry(`https://127.0.0.1:${port}`, {
						tls: { insecureSkipVerify: true },
					}),
				);
				const payload = new Uint8Array(64).fill(id);
				await c.sendDatagram(payload);
				const stream = await c.createBidirectionalStream();
				stream.write(Buffer.alloc(100, id));
				stream.end();
				const echo = await nextWithTimeout(
					c.incomingDatagrams()[Symbol.asyncIterator](),
					5000,
					"mixed echo",
				);
				expect(echo.done).toBe(false);
				expect(Array.from(echo.value)).toEqual(Array.from(payload));
				c.close();
			};

			await Promise.all(
				Array.from({ length: 6 }, (_, id) => connectDisconnect(id + 1)),
			);

			const m = await waitFor(
				() => server.metricsSnapshot(),
				(snapshot) =>
					snapshot.sessionsActive === 0 && snapshot.streamsActive === 0,
				5000,
				20,
				"churn drained",
			);
			expect(m.sessionsActive).toBe(0);
			expect(m.streamsActive).toBe(0);
		});
	}, 25000);

	it("edge payloads: empty datagram and max-size datagram accepted cleanly", async () => {
		const port = nextPort(BASE_PORT, 400);
		const maxSize = 256;
		const server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			limits: { maxDatagramSize: maxSize },
			onSession: async (s) => {
				void (async () => {
					await forEachWithTimeout(
						s.incomingDatagrams(),
						5000,
						"adversarial edge payload incoming datagram",
						async (d) => {
							await s.sendDatagram(d);
						},
					);
				})().catch(() => {});
			},
		});
		let client: Awaited<ReturnType<typeof connect>> | null = null;
		try {
			client = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { insecureSkipVerify: true },
			});

			await client.sendDatagram(new Uint8Array(0));
			const iter = client.incomingDatagrams()[Symbol.asyncIterator]();
			const r0 = await nextWithTimeout(
				iter,
				2000,
				"adversarial edge payload empty datagram echo",
			);
			if (r0.done || r0.value === undefined) {
				throw new Error("timed out waiting for echoed datagram");
			}
			expect(r0.done).toBe(false);
			expect(r0.value.length).toBe(0);

			await client.sendDatagram(new Uint8Array(maxSize).fill(0x41));
			const r1 = await nextWithTimeout(
				iter,
				2000,
				"adversarial edge payload max datagram echo",
			);
			if (r1.done || r1.value === undefined) {
				throw new Error("timed out waiting for echoed datagram");
			}
			expect(r1.done).toBe(false);
			expect(Array.from(r1.value)).toEqual(Array(maxSize).fill(0x41));
		} finally {
			client?.close();
			await server.close();
		}
	}, 15000);
});

/**
 * A native root `connect()` session counts the inbound datagrams it drops
 * before the application reads them in `metricsSnapshot()
 * .datagramsDroppedIncoming`, so every datagram delivered to this client is either
 * read or counted, as the facade's `getStats()` already reports; the count is
 * kept after close. Until 1.0.0 the root session had no such counter.
 */
import { describe, expect, test } from "bun:test";
import {
	connect,
	createServer,
	type ServerSession,
} from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import {
	nextWithTimeout,
	waitFor,
	withTimeout,
} from "../../helpers/harness.js";

describe("native client inbound datagram drops", () => {
	for (const [pressure, sent, size, delivered] of [
		["byte budget", 30, 1000, 4],
		["receive slots", 264, 8, 256],
	] as const)
		test(`metricsSnapshot counts refused datagrams under ${pressure} pressure and resumes`, async () => {
			const cert = generateCertForNames(["localhost", "127.0.0.1"]);
			if (!cert) throw new Error("certificate generation failed");
			const sessions: ServerSession[] = [];
			const server = createServer({
				host: "127.0.0.1",
				port: 0,
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				rateLimits: { datagramsPerSec: 100_000, datagramsBurst: 100_000 },
				onSession: (s) => {
					sessions.push(s);
				},
			});
			try {
				const client = await withTimeout(
					connect(`https://127.0.0.1:${server.address.port}`, {
						tls: { insecureSkipVerify: true },
						limits: {
							maxQueuedBytesPerSession: 4096,
							maxQueuedBytesPerStream: 4096,
						},
					}),
					8000,
					"connect",
				);
				try {
					await waitFor(
						() => sessions.length,
						(count) => count === 1,
						5000,
						5,
						"server session",
					);
					const session = sessions[0] as ServerSession;
					// Wait for each loopback admission decision while application reads are paused.
					const packet = (id: number) => {
						const bytes = new Uint8Array(size).fill(id);
						new DataView(bytes.buffer).setUint32(0, id);
						return bytes;
					};
					const send = async (id: number) => {
						await withTimeout(
							session.sendDatagram(packet(id)),
							1000,
							"bounded datagram send",
						);
						await waitFor(
							() => {
								const m = client.metricsSnapshot();
								return m.datagramsIn + (m.datagramsDroppedIncoming ?? 0);
							},
							(n) => n === id + 1,
							2000,
							2,
							"client admission decision",
						);
					};
					for (let i = 0; i < sent; i++) await send(i);
					const dropped = sent - delivered;
					expect(client.metricsSnapshot()).toMatchObject({
						datagramsIn: delivered,
						datagramsDroppedIncoming: dropped,
					});
					const iterator = client.incomingDatagrams()[Symbol.asyncIterator]();
					for (let i = 0; i < delivered; i++) {
						const item = await nextWithTimeout(
							iterator,
							1000,
							"admitted datagram",
						);
						expect(item.done).toBe(false);
						expect(item.value).toEqual(packet(i));
					}
					await send(sent);
					const recovered = await nextWithTimeout(
						iterator,
						1000,
						"recovery datagram",
					);
					expect(recovered.done).toBe(false);
					expect(recovered.value).toEqual(packet(sent));
					expect(client.metricsSnapshot()).toMatchObject({
						datagramsIn: delivered + 1,
						datagramsDroppedIncoming: dropped,
					});
					client.close();
					await withTimeout(client.closed, 5000, "client closed");
					expect(client.metricsSnapshot().datagramsDroppedIncoming).toBe(
						dropped,
					);
				} finally {
					client.close();
				}
			} finally {
				await withTimeout(server.close(), 5000, "server close");
				cert.cleanup();
			}
		}, 20_000);
});

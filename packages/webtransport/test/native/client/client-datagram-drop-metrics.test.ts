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
	sleep,
	waitFor,
	withTimeout,
} from "../../helpers/harness.js";

describe("native client inbound datagram drops", () => {
	test("metricsSnapshot counts every datagram the session dropped unread", async () => {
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
				const SENT = 30;
				for (let i = 0; i < SENT; i++) {
					await session.sendDatagram(new Uint8Array(1000).fill(i));
					await sleep(5);
				}
				await sleep(300);
				const iterator = client.incomingDatagrams()[Symbol.asyncIterator]();
				const seen = new Set<number>();
				while (seen.size < SENT) {
					let expired = false;
					const next = await nextWithTimeout(iterator, 300, "datagram", () => {
						expired = true;
					}).catch((error: unknown) => {
						if (!expired) throw error;
						return null;
					});
					if (next === null) break;
					if (next.done) throw new Error("unexpected EOF on a live session");
					const id = next.value[0]!;
					expect(id).toBeLessThan(SENT);
					expect(seen.has(id)).toBe(false);
					expect(next.value).toEqual(new Uint8Array(1000).fill(id));
					seen.add(id);
				}
				const delivered = seen.size;
				// The metric counts local drops. Equality to SENT also tests the
				// loopback fixture's no-network-loss assumption under paced sends.
				expect(client.metricsSnapshot().datagramsIn).toBe(delivered);
				const dropped = client.metricsSnapshot().datagramsDroppedIncoming ?? -1;
				expect({
					accounted: delivered + dropped,
					someDropped: dropped > 0,
					someDelivered: delivered > 0,
				}).toEqual({ accounted: SENT, someDropped: true, someDelivered: true });
				client.close();
				await withTimeout(client.closed, 5000, "client closed");
				expect(client.metricsSnapshot().datagramsDroppedIncoming).toBe(dropped);
			} finally {
				client.close();
			}
		} finally {
			await withTimeout(server.close(), 5000, "server close");
			cert.cleanup();
		}
	}, 20_000);
});

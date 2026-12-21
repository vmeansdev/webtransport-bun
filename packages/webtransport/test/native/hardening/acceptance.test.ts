/**
 * Acceptance tests for Task.md gates.
 * - P0-2: Sustained multi-stream traffic; verify stream payloads and datagram echoes
 */

import { describe, expect, it } from "bun:test";
import { connect, createServer } from "../../../src/index.js";
import {
	collectWithTimeout,
	forEachWithTimeout,
	nextWithTimeout,
	waitFor,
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
			lastErr = err;
			await Bun.sleep(100);
		}
	}
	throw lastErr ?? new Error("connectWithRetry: timed out");
}

describe("acceptance (Task gates)", () => {
	it("P0-2: sustained multi-stream and datagram traffic", async () => {
		const streamPayloads: string[] = [];
		let datagramsEchoed = 0;

		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: async (s) => {
				void (async () => {
					await forEachWithTimeout(
						s.incomingDatagrams(),
						5000,
						"acceptance sustained traffic incoming datagram",
						async (d) => {
							await s.sendDatagram(d);
							datagramsEchoed++;
						},
					);
				})().catch(() => {});
				void (async () => {
					await forEachWithTimeout(
						s.incomingBidirectionalStreams,
						5000,
						"acceptance sustained traffic incoming bidi",
						async (stream) => {
							const chunks = await collectWithTimeout(
								stream.readable,
								2000,
								"accepted ping bytes",
							);
							streamPayloads.push(Buffer.concat(chunks).toString());
						},
					);
				})().catch(() => {});
			},
		});
		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			// Open multiple bidi streams (write-only; server accepts but doesn't echo)
			const streamPromises = Array.from({ length: 5 }, async () => {
				const stream = await client.createBidirectionalStream();
				stream.write(Buffer.from("ping"));
				await new Promise<void>((r) => stream.end(r));
			});
			await Promise.all(streamPromises);

			// Send many datagrams and verify echo
			for (let i = 0; i < 10; i++) {
				await client.sendDatagram(new Uint8Array([i]));
			}
			const received: number[] = [];
			const iter = client.incomingDatagrams()[Symbol.asyncIterator]();
			while (received.length < 10) {
				const next = await nextWithTimeout(
					iter,
					1200,
					"acceptance sustained traffic echoed datagram",
				);
				if (next.done) break;
				expect(next.value).toHaveLength(1);
				received.push(next.value[0]!);
			}
			expect(received.sort((a, b) => a - b)).toEqual([
				0, 1, 2, 3, 4, 5, 6, 7, 8, 9,
			]);
			await waitFor(
				() => streamPayloads.length,
				(count) => count >= 5,
				3000,
				25,
				"acceptance sustained traffic streams accepted",
			);
			await waitFor(
				() => datagramsEchoed,
				(count) => count >= 10,
				3000,
				25,
				"acceptance sustained traffic datagrams echoed",
			);
			expect(streamPayloads).toEqual(Array(5).fill("ping"));
			expect(datagramsEchoed).toBe(10);
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("P1-4: metricsSnapshot reflects activity", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: async (s) => {
				void (async () => {
					await forEachWithTimeout(
						s.incomingDatagrams(),
						5000,
						"acceptance metrics incoming datagram",
						async (d) => {
							await s.sendDatagram(d);
						},
					);
				})().catch(() => {});
			},
		});
		let client: Awaited<ReturnType<typeof connect>> | undefined;
		try {
			client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { insecureSkipVerify: true },
				},
			);
			await client.sendDatagram(new Uint8Array([1, 2, 3]));

			const echoed = await nextWithTimeout(
				client.incomingDatagrams()[Symbol.asyncIterator](),
				3000,
				"metrics echo",
			);
			expect(echoed.done).toBe(false);
			expect(echoed.value).toEqual(new Uint8Array([1, 2, 3]));
			const metrics = server.metricsSnapshot();
			expect(metrics.sessionsActive).toBe(1);
			expect(metrics.datagramsIn).toBe(1);
			expect(metrics.datagramsOut).toBe(1);
		} finally {
			client?.close();
			await server.close();
		}
	}, 15000);

	it("P1-6: repeated open/close cycles do not hang", async () => {
		for (let i = 0; i < 3; i++) {
			const server = createServer({
				port: 0,
				tls: { certPem: "", keyPem: "" },
				onSession: () => {},
			});
			let client: Awaited<ReturnType<typeof connect>> | undefined;
			try {
				client = await connectWithRetry(
					`https://127.0.0.1:${server.address.port}`,
					{
						tls: { insecureSkipVerify: true },
					},
				);
			} finally {
				client?.close();
				await server.close();
			}
		}
	}, 25000);

	it("P3-10: moderate load completes without panic", async () => {
		const echoes: Promise<void>[] = [];
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: (session) => {
				const echo = async () => {
					const first = await nextWithTimeout(
						session.incomingDatagrams()[Symbol.asyncIterator](),
						5000,
						"moderate load server receive",
					);
					if (first.done)
						throw new Error("session ended before the first datagram");
					await session.sendDatagram(first.value);
				};
				const task = echo();
				echoes.push(task);
				return task;
			},
		});
		const clients: Awaited<ReturnType<typeof connect>>[] = [];
		try {
			for (let i = 0; i < 4; i++) {
				clients.push(
					await connectWithRetry(
						`https://127.0.0.1:${server.address.port}`,
						{ tls: { insecureSkipVerify: true } },
						10_000,
					),
				);
			}
			await waitFor(
				() => server.metricsSnapshot().sessionsActive,
				(count) => count >= 4,
				8000,
				25,
				"acceptance moderate load sessions visible",
			);

			const payloads = clients.map((_, i) => new Uint8Array(100).fill(i + 1));
			await Promise.all(
				clients.flatMap((client, i) =>
					Array.from({ length: 20 }, () => client.sendDatagram(payloads[i]!)),
				),
			);
			await waitFor(
				() => echoes.length,
				(count) => count === clients.length,
				3000,
			);
			await Promise.all(echoes);
			await Promise.all(
				clients.map(async (client, i) => {
					const reply = await nextWithTimeout(
						client.incomingDatagrams()[Symbol.asyncIterator](),
						3000,
						"moderate load echo",
					);
					expect(reply.done).toBe(false);
					expect(reply.value).toEqual(payloads[i]);
				}),
			);
		} finally {
			for (const c of clients) c.close();
			await server.close();
		}
	}, 40000);

	it("P3-1: latency histograms populated and metricsToPrometheus emits them", async () => {
		let reply: Promise<Uint8Array[]> | undefined;
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: async (s) => {
				void (async () => {
					await forEachWithTimeout(
						s.incomingDatagrams(),
						5000,
						"acceptance histogram incoming datagram",
						async (d) => {
							await s.sendDatagram(d);
						},
					);
				})().catch(() => {});
				const stream = await s.createBidirectionalStream();
				reply = collectWithTimeout<Uint8Array>(
					stream,
					4000,
					"server histogram response",
				);
				stream.end(Buffer.from("hi"));
				await reply;
			},
		});
		let client: Awaited<ReturnType<typeof connect>> | undefined;
		try {
			client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { insecureSkipVerify: true },
				},
			);
			await client.sendDatagram(new Uint8Array([1, 2, 3]));
			const dgIter = client.incomingDatagrams()[Symbol.asyncIterator]();
			const dgNext = await nextWithTimeout(
				dgIter,
				1500,
				"acceptance histogram echoed datagram",
			);
			expect(dgNext.done).toBe(false);
			expect(dgNext.value).toEqual(new Uint8Array([1, 2, 3]));
			const iter = client
				.incomingBidirectionalStreams()
				[Symbol.asyncIterator]();
			const streamNext = await nextWithTimeout(
				iter,
				2000,
				"acceptance histogram incoming bidi",
			);
			expect(streamNext.done).toBe(false);
			if (streamNext.done) throw new Error("expected histogram stream");
			streamNext.value.end(Buffer.from("ack"));
			const chunks = await collectWithTimeout<Uint8Array>(
				streamNext.value,
				2000,
				"histogram stream bytes",
			);
			expect(Buffer.concat(chunks).toString()).toBe("hi");
			if (!reply) throw new Error("missing stream reply");
			expect(Buffer.concat(await reply).toString()).toBe("ack");
			const m = await waitFor(
				() => server.metricsSnapshot(),
				(snapshot) => snapshot.streamsActive === 0,
				3000,
				10,
				"histogram stream FIN acknowledgement",
			);
			expect(m.handshakeLatency?.count).toBe(1);
			expect(m.datagramEnqueueLatency?.count).toBe(1);
			expect(m.streamOpenLatency?.count).toBe(1);
			const { metricsToPrometheus } = await import("../../../src/index.js");
			const lines = metricsToPrometheus(m).split("\n");
			for (const kind of ["handshake", "datagram_enqueue", "stream_open"]) {
				const metric = `webtransport_${kind}_latency_seconds`;
				expect(lines).toContain(`${metric}_count 1`);
				const buckets = lines.filter((line) =>
					line.startsWith(`${metric}_bucket{`),
				);
				expect(buckets).toHaveLength(23);
				for (const le of ["0.000001", "0.0005", "0.01", "0.02", "0.3"]) {
					const prefix = `${metric}_bucket{le="${le}"} `;
					expect(
						buckets.filter((line) => line.startsWith(prefix)),
					).toHaveLength(1);
				}
				expect(
					lines.some(
						(line) =>
							line.startsWith(`${metric}_bucket{`) &&
							line.includes('le="+Inf"') &&
							line.endsWith(" 1"),
					),
				).toBe(true);
			}
		} finally {
			client?.close();
			await server.close();
		}
	}, 15000);
});

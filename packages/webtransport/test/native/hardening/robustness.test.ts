/**
 * Phase 4: Robustness - lifecycle edge cases, cancel iterators, mixed action sequences.
 */

import { describe, expect, it } from "bun:test";
import { createServer, WebTransportError } from "../../../src/index.js";
import {
	nextWithTimeout,
	withTimeout,
	waitFor,
} from "../../helpers/harness.js";
import { connectWithRetry } from "../../helpers/network.js";

describe("robustness (Phase 4)", () => {
	it("close during write does not hang", async () => {
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { insecureSkipVerify: true },
				},
			);
			try {
				const stream = await withTimeout(
					client.createBidirectionalStream(),
					2000,
					"open before close during write",
				);

				stream.on("error", () => {});

				const submitted: number[] = [];
				let callbacks = 0;
				const writes = Array.from(
					{ length: 20 },
					() =>
						new Promise<void>((resolve, reject) => {
							const payload = Buffer.alloc(512, "x");
							submitted.push(payload.length);
							stream.write(payload, (err) => {
								callbacks++;
								return err ? reject(err) : resolve();
							});
						}),
				);

				const settled = Promise.allSettled(writes);
				expect(submitted, "twenty callback writes").toHaveLength(20);
				expect(submitted, "each write must be 512 bytes").toEqual(
					Array(20).fill(512),
				);
				expect(callbacks).toBeLessThan(20);
				client.close();
				const outcomes = await withTimeout(
					settled,
					4000,
					"writes settle after close",
				);
				expect(callbacks).toBe(20);
				for (const outcome of outcomes) {
					if (outcome.status === "fulfilled") continue;
					const cause =
						outcome.reason?.code === "ERR_STREAM_DESTROYED"
							? stream.errored
							: outcome.reason;
					expect(cause, "close must explain write failure").toBeInstanceOf(
						WebTransportError,
					);
					expect(cause.code).toBe("E_SESSION_CLOSED");
				}
				const finalError = await withTimeout(
					new Promise<unknown>((resolve) => {
						stream.write(Buffer.of(9), (err) =>
							resolve(
								(err as NodeJS.ErrnoException | null | undefined)?.code ===
									"ERR_STREAM_DESTROYED"
									? stream.errored
									: err,
							),
						);
					}),
					2000,
					"post-close write",
				);
				expect(finalError).toBeInstanceOf(WebTransportError);
				expect(finalError).toMatchObject({ code: "E_SESSION_CLOSED" });
			} finally {
				client.close();
			}
		} finally {
			await withTimeout(server.close(), 3000, "server shutdown");
		}
	}, 10000);

	it("abandon datagram iterator (close while iterating)", async () => {
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { insecureSkipVerify: true },
				},
			);
			try {
				// A quiet peer cannot satisfy the read before close wakes it.
				const iter = client.incomingDatagrams()[Symbol.asyncIterator]();
				const pending = nextWithTimeout(iter, 2000, "parked datagram at close");
				expect(
					await Promise.race([
						pending.then(() => "early"),
						Bun.sleep(20).then(() => "pending"),
					]),
				).toBe("pending");
				client.close();
				const terminal = await pending;
				expect(terminal.done).toBe(true);
				expect(
					terminal.value,
					"closed iterator must not yield data",
				).toBeUndefined();
				expect(
					(await nextWithTimeout(iter, 2000, "closed iterator remains closed"))
						.done,
				).toBe(true);
			} finally {
				client.close();
			}
		} finally {
			await withTimeout(server.close(), 3000, "server shutdown");
		}
	}, 8000);

	it("mixed datagrams and stream writes finish without hanging or rejecting", async () => {
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { insecureSkipVerify: true },
				},
			);
			try {
				// Repeat a fixed mix instead of letting chance omit one operation.
				const sent: number[] = [];
				const held = new Set<object>();
				let calls = 0;
				const submit = async (bytes: Uint8Array) => {
					await client.sendDatagram(bytes);
					calls++;
					sent.push(bytes.length);
				};
				for (const size of [
					10, 100, 0, 0, 10, 100, 0, 100, 100, 10, 0, 10, 100, 0, 10,
				]) {
					if (size) {
						await withTimeout(
							submit(new Uint8Array(size)),
							2000,
							"send datagram",
						);
						continue;
					}
					const stream = await withTimeout(
						client.createBidirectionalStream(),
						2000,
						"open bidi",
					);
					stream.on("error", () => {});
					await withTimeout(
						new Promise<void>((resolve, reject) => {
							const bytes = Buffer.alloc(50);
							sent.push(0);
							held.add(stream);
							expect(bytes.length, "mixed stream write length").toBe(50);
							stream.write(bytes, (error) =>
								error ? reject(error) : resolve(),
							);
						}),
						2000,
						"write bidi",
					);
				}
				expect(held.size, "fixed mixed traffic").toBe(5);
				expect(calls, "ten actual datagram submissions").toBe(10);
				expect(sent, "fixed mixed traffic").toEqual([
					10, 100, 0, 0, 10, 100, 0, 100, 100, 10, 0, 10, 100, 0, 10,
				]);
				await waitFor(
					() => client.metricsSnapshot().datagramsOut,
					(n) => n === 10,
					2000,
					5,
					"ten actual datagram submissions",
				);

				expect(client.metricsSnapshot().streamsActive).toBe(5);
			} finally {
				client.close();
			}
		} finally {
			await withTimeout(server.close(), 3000, "server shutdown");
		}
	}, 15000);
});

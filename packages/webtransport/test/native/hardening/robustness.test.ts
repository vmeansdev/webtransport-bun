/**
 * Phase 4: Robustness - lifecycle edge cases, cancel iterators, mixed action sequences.
 */

import { describe, expect, it } from "bun:test";
import { createServer } from "../../../src/index.js";
import { nextWithTimeout, withTimeout } from "../../helpers/harness.js";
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

				const writes = Array.from(
					{ length: 20 },
					() =>
						new Promise<void>((resolve, reject) => {
							stream.write(Buffer.alloc(512, "x"), (err) =>
								err ? reject(err) : resolve(),
							);
						}),
				);

				client.close();
				await withTimeout(
					Promise.allSettled(writes),
					4000,
					"writes settle after close",
				);
			} finally {
				client.close();
			}
		} finally {
			await server.close();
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
				expect((await pending).done).toBe(true);
			} finally {
				client.close();
			}
		} finally {
			await server.close();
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
				for (const size of [
					10, 100, 0, 0, 10, 100, 0, 100, 100, 10, 0, 10, 100, 0, 10,
				]) {
					if (size) {
						await withTimeout(
							client.sendDatagram(new Uint8Array(size)),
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
							stream.write(Buffer.alloc(50), (error) =>
								error ? reject(error) : resolve(),
							);
						}),
						2000,
						"write bidi",
					);
				}
			} finally {
				client.close();
			}
		} finally {
			await server.close();
		}
	}, 15000);
});

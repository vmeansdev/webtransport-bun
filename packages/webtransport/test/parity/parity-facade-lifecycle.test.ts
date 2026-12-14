/**
 * Parity tests: WebTransport facade lifecycle (Phase P1).
 * Verifies ready, closed, draining behavior.
 */

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { toWebTransport } from "../../src/index.js";
import {
	collectWithTimeout,
	nextWithTimeout,
	withTimeout,
} from "../helpers/harness.js";
import { connectWithRetry } from "../helpers/network.js";
import {
	createParityHarness,
	isWasmParityBackend,
	type ParityHarness,
	type ParityServerSession,
	skipWasmParityIfUnavailable,
} from "../helpers/parity-backend.js";

const TOKEN_DATAGRAM_TIMEOUT_MS = 5000;

// Identifies which server session backs this client: `open()` retries, so more
// than one can exist. Bounded so a session that never sees the token fails the
// wait instead of parking the loop forever.
async function markOnTokenDatagram(
	session: ParityServerSession,
	token: string,
	onMatch: (session: ParityServerSession) => void,
): Promise<void> {
	const iter = session.incomingDatagrams()[Symbol.asyncIterator]();
	const decoder = new TextDecoder();
	try {
		while (true) {
			const received = await nextWithTimeout(
				iter,
				TOKEN_DATAGRAM_TIMEOUT_MS,
				"parity lifecycle server token datagram",
			);
			if (received.done) {
				return;
			}
			if (decoder.decode(received.value) === token) {
				onMatch(session);
				return;
			}
		}
	} finally {
		await iter.return?.();
	}
}

describe.skipIf(skipWasmParityIfUnavailable)(
	"parity facade lifecycle (P1)",
	() => {
		let harness: ParityHarness;
		let onServerSession: (session: ParityServerSession) => void = () => {};

		beforeAll(async () => {
			harness = await createParityHarness({
				onSession: (session) => onServerSession(session),
			});
		});

		afterAll(async () => {
			await harness.close();
		});

		test("WebTransport constructor + ready resolves when connected", async () => {
			const wt = await harness.open();
			await expect(wt.ready).resolves.toBeUndefined();
			wt.close();
		});

		test("WebTransport closed resolves with WebTransportCloseInfo when session closes", async () => {
			const wt = await harness.open();
			wt.close({ closeCode: 0, reason: "test done" });
			const info = await wt.closed;
			expect(info).toEqual({ closeCode: 0, reason: "test done" });
		});

		test("WebTransport draining resolves when close() is called (before closed)", async () => {
			const wt = await harness.open();
			const settled: string[] = [];
			void wt.draining.then(() => settled.push("draining"));
			void wt.closed.then(() => settled.push("closed"));
			const drainStart = Date.now();
			wt.close();
			await wt.draining;
			const drainElapsed = Date.now() - drainStart;
			expect(drainElapsed).toBeLessThan(500); // draining should resolve promptly when close() is called
			await wt.closed;
			expect(settled).toEqual(["draining", "closed"]);
		});

		test("draining resolves on a peer drain, and the session stays usable", async () => {
			// The local-close test above cannot tell a wire-driven `draining` from
			// one the facade resolved itself. Here nothing closes: the server sends
			// a WT_DRAIN_SESSION capsule and the session must keep working, which
			// only the real signal can produce.
			// `open()` retries, so more than one server session can exist; a
			// token round-trip identifies the one actually backing this client.
			const token = `drain-${Math.random().toString(36).slice(2)}`;
			let server: ParityServerSession | undefined;
			onServerSession = (session) => {
				void markOnTokenDatagram(session, token, (matched) => {
					server = matched;
				}).catch(() => {});
			};
			try {
				const wt = await harness.open();
				await wt.ready;
				const writer = wt.datagrams.writable.getWriter();
				const deadline = Date.now() + 5000;
				// Datagrams are unreliable; resend until the server has one.
				while (!server && Date.now() < deadline) {
					await writer.write(new TextEncoder().encode(token));
					await new Promise((r) => setTimeout(r, 25));
				}
				writer.releaseLock();
				expect(server).toBeDefined();

				let closedEarly = false;
				void wt.closed.then(
					() => {
						closedEarly = true;
					},
					() => {
						closedEarly = true;
					},
				);

				server?.drain();
				await withTimeout(wt.draining, 5000, "parity peer drain");

				// A drain is a warning, not an ending: the session must still be
				// open and still able to carry a new stream.
				expect(closedEarly).toBe(false);
				const stream = await wt.createBidirectionalStream();
				const streamWriter = stream.writable.getWriter();
				await streamWriter.write(new Uint8Array([1, 2, 3]));
				streamWriter.releaseLock();

				wt.close();
				await wt.closed;
			} finally {
				onServerSession = () => {};
			}
		});

		test("createBidirectionalStream rejects with E_SESSION_CLOSED after close()", async () => {
			const wt = await harness.open();
			wt.close();
			await expect(wt.createBidirectionalStream()).rejects.toMatchObject({
				code: "E_SESSION_CLOSED",
			});
		});

		test("lifecycle ordering: ready resolves first, draining and closed resolve after close()", async () => {
			const wt = await harness.open();
			const order: string[] = [];
			void wt.draining.then(() => order.push("draining"));
			void wt.closed.then(() => order.push("closed"));
			await wt.ready;
			expect(order).toEqual([]);
			wt.close({ closeCode: 1000, reason: "ordering test" });
			const [drainResult, closeInfo] = await Promise.all([
				wt.draining,
				wt.closed,
			]);
			expect(drainResult).toBeUndefined();
			expect(closeInfo).toEqual({ closeCode: 1000, reason: "ordering test" });
			expect(order).toEqual(["draining", "closed"]);
		});

		test.skipIf(isWasmParityBackend())(
			"toWebTransport wraps ClientSession with same lifecycle shape",
			async () => {
				// toWebTransport wraps a native ClientSession; no wasm equivalent exists.
				const session = await connectWithRetry(harness.url, {
					tls: { insecureSkipVerify: true },
				});
				const wt = toWebTransport(session);
				await wt.ready;
				session.close({ code: 123, reason: "wrapper" });
				await expect(wt.draining).resolves.toBeUndefined();
				const info = await wt.closed;
				expect(info).toEqual({ closeCode: 123, reason: "wrapper" });
			},
		);

		test("WebTransport.datagrams exists (readable + writable)", async () => {
			const wt = await harness.open();
			expect(wt.datagrams).toBeDefined();
			expect(wt.datagrams.readable).toBeInstanceOf(ReadableStream);
			expect(wt.datagrams.writable).toBeInstanceOf(WritableStream);
			wt.close();
		});

		test("WebTransport.incomingBidirectionalStreams and incomingUnidirectionalStreams exist", async () => {
			const wt = await harness.open();
			expect(wt.incomingBidirectionalStreams).toBeInstanceOf(ReadableStream);
			expect(wt.incomingUnidirectionalStreams).toBeInstanceOf(ReadableStream);
			wt.close();
		});

		test.skipIf(isWasmParityBackend())(
			"incomingDatagrams iterator terminates when session closes",
			async () => {
				// connectWithRetry yields a native ClientSession; no wasm equivalent.
				const session = await connectWithRetry(harness.url, {
					tls: { insecureSkipVerify: true },
				});
				session.close({ code: 1000, reason: "termination test" });
				const count = (
					await collectWithTimeout(
						session.incomingDatagrams(),
						5000,
						"parity facade lifecycle incoming datagrams termination",
					)
				).length;
				expect(count).toBe(0);
			},
		);

		test.skipIf(isWasmParityBackend())(
			"incomingBidirectionalStreams iterator terminates when session closes",
			async () => {
				// connectWithRetry yields a native ClientSession; no wasm equivalent.
				const session = await connectWithRetry(harness.url, {
					tls: { insecureSkipVerify: true },
				});
				session.close({ code: 1000, reason: "bidi termination test" });
				const count = (
					await collectWithTimeout(
						session.incomingBidirectionalStreams(),
						5000,
						"parity facade lifecycle incoming bidi termination",
					)
				).length;
				expect(count).toBe(0);
			},
		);

		test.skipIf(isWasmParityBackend())(
			"incomingUnidirectionalStreams iterator terminates when session closes",
			async () => {
				// connectWithRetry yields a native ClientSession; no wasm equivalent.
				const session = await connectWithRetry(harness.url, {
					tls: { insecureSkipVerify: true },
				});
				session.close({ code: 1000, reason: "uni termination test" });
				const count = (
					await collectWithTimeout(
						session.incomingUnidirectionalStreams(),
						5000,
						"parity facade lifecycle incoming uni termination",
					)
				).length;
				expect(count).toBe(0);
			},
		);
	},
);

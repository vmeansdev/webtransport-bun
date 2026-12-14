/**
 * Parity tests: Error and close-info mapping (Phase P4).
 * Verifies WebTransportCloseInfo shape, closeCode/reason normalization.
 */

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import {
	E_HANDSHAKE_TIMEOUT,
	E_STOP_SENDING,
	E_STREAM_RESET,
	WebTransport,
	WebTransportError,
} from "../../src/index.js";
import {
	SERVER_CLOSING_CLOSE_CODE,
	SERVER_CLOSING_CLOSE_REASON,
} from "../../src/native/server/server-close.js";
import { nextWithTimeout } from "../helpers/harness.js";
import {
	createParityHarness,
	isWasmParityBackend,
	type ParityHarness,
	type ParityServerSession,
	skipWasmParityIfUnavailable,
	wasmParityReady,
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
				"parity close server token datagram",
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
	"parity error and close mapping (P4)",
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

		test("closed resolves with WebTransportCloseInfo (closeCode, reason)", async () => {
			const wt = await harness.open();
			wt.close({ closeCode: 1000, reason: "normal closure" });
			const info = await wt.closed;
			expect(info).toBeDefined();
			expect(typeof info).toBe("object");
			expect(info.closeCode).toBe(1000);
			expect(info.reason).toBe("normal closure");
		});

		test("close code and reason cross the wire from the peer", async () => {
			// The local-close test above proves only that the facade echoes what it
			// was handed. This one proves the CLOSE_WEBTRANSPORT_SESSION capsule
			// carries both fields: nothing on the client ever sees 4242 or the
			// reason string, so they can only have arrived from the server.
			// `open()` retries, so more than one server session can exist; a
			// token round-trip identifies the one actually backing this client.
			const token = `close-${Math.random().toString(36).slice(2)}`;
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
				server?.close({ code: 4242, reason: "peer said so" });
				const info = await wt.closed;
				expect(info.closeCode).toBe(4242);
				expect(info.reason).toBe("peer said so");
			} finally {
				onServerSession = () => {};
			}
		});

		test("server shutdown close values are backend-specific and pinned", async () => {
			// `server.close()` puts a close code and reason on the wire, and the
			// two backends put DIFFERENT ones there. That divergence is recorded
			// in docs/PARITY_MATRIX.md ("Session shutdown on the wire"); this
			// test is what stops either side of it from drifting silently.
			//
			// Native names the event: 3993 / E_SERVER_CLOSING, so a peer can
			// tell "the server took this session down" from "the session was
			// lost" (docs/SPEC.md, "Server shutdown close semantics").
			// Wasm cannot name it — WasmTransportManager.close() is the same
			// call for a client releasing its own endpoint — so it stays on a
			// plain application close.
			//
			// A dedicated harness: closing the shared one would end the suite.
			const own = await createParityHarness();
			const wt = await own.open();
			await wt.ready;
			const closed = wt.closed;
			await own.close();
			const info = await closed;
			if (isWasmParityBackend()) {
				expect(wasmParityReady()).toBe(true);
				// Wasm sends `wt_close_all(eid, 0, "endpoint closed")`, and the
				// client reads back the code and the CONNECTION_CLOSE reason, as
				// a native client does (test/cross-engine.test.ts).
				expect(info.closeCode).toBe(0);
				expect(info.reason).toBe("endpoint closed");
				return;
			}
			expect(info.closeCode).toBe(SERVER_CLOSING_CLOSE_CODE);
			expect(info.reason).toBe(SERVER_CLOSING_CLOSE_REASON);
			// The literals, not just the constants — the values a peer reads.
			expect(info.closeCode).toBe(3993);
			expect(info.reason).toBe("E_SERVER_CLOSING");
		}, 30_000);

		test("WebTransportError has code, message, source (spec-like shape)", () => {
			const err = new WebTransportError(
				E_HANDSHAKE_TIMEOUT,
				"connect timed out",
			);
			expect(err).toBeInstanceOf(WebTransportError);
			expect(err).toBeInstanceOf(Error);
			expect(err.code).toBe(E_HANDSHAKE_TIMEOUT);
			expect(err.code).toMatch(/^E_/);
			expect(typeof err.message).toBe("string");
			expect(err.source).toBe("session");
			expect(err.streamErrorCode).toBe(null);
		});

		test("WebTransportError source is stream for E_STREAM_RESET and E_STOP_SENDING", () => {
			const resetErr = new WebTransportError(E_STREAM_RESET, "reset");
			expect(resetErr.source).toBe("stream");
			const stopErr = new WebTransportError(E_STOP_SENDING, "stop");
			expect(stopErr.source).toBe("stream");
		});

		test("constructor accepts allowPooling and requireUnreliable booleans", () => {
			expect(() => {
				const pooled = harness.construct({ allowPooling: true });
				pooled.close();
			}).not.toThrow();
			expect(() => {
				const unreliable = harness.construct({ requireUnreliable: true });
				unreliable.close();
			}).not.toThrow();
		});

		test("serverCertificateHashes: valid format accepted, empty array and allowPooling combination rejected", () => {
			// `tls: {}` drops the harness's insecureSkipVerify, which native
			// refuses beside a pin.
			expect(() => {
				const wt = harness.construct({
					tls: {},
					serverCertificateHashes: [
						{ algorithm: "sha-256", value: new Uint8Array(32) },
					],
				});
				wt.close();
			}).not.toThrow();
			expect(() =>
				harness.construct({
					strictW3CErrors: true,
					allowPooling: true,
					serverCertificateHashes: [
						{ algorithm: "sha-256", value: new Uint8Array(32) },
					],
				}),
			).toThrow(
				expect.objectContaining({
					code: "E_UNSUPPORTED_ARGUMENT",
					name: "NotSupportedError",
					message: expect.stringMatching(
						/cannot be used with allowPooling=true/,
					),
				}),
			);
			// An empty array is a silent pinning downgrade — must be rejected.
			expect(() =>
				harness.construct({
					strictW3CErrors: true,
					serverCertificateHashes: [],
				}),
			).toThrow(
				expect.objectContaining({
					code: "E_INVALID_ARGUMENT",
					name: "TypeError",
					message: expect.stringMatching(/must be a non-empty array/),
				}),
			);
		});

		test("serverCertificateHashes: invalid algorithm and wrong digest size throw", () => {
			// `tls: {}` drops the native harness's insecureSkipVerify; wasm pins
			// with these entries through connectWasm.
			expect(() =>
				harness.construct({
					strictW3CErrors: true,
					tls: {},
					serverCertificateHashes: [
						{ algorithm: "sha-384" as "sha-256", value: new Uint8Array(32) },
					],
				}),
			).toThrow(
				expect.objectContaining({
					code: "E_UNSUPPORTED_ARGUMENT",
					name: "NotSupportedError",
					message: expect.stringMatching(/only supports algorithm "sha-256"/),
				}),
			);
			// A SHA-256 digest is exactly 32 bytes. Previously an empty value passed
			// validation.
			for (const size of [0, 16, 31, 33]) {
				expect(() =>
					harness.construct({
						strictW3CErrors: true,
						tls: {},
						serverCertificateHashes: [
							{ algorithm: "sha-256", value: new Uint8Array(size) },
						],
					}),
				).toThrow(
					expect.objectContaining({
						code: "E_INVALID_ARGUMENT",
						name: "TypeError",
						message: expect.stringMatching(/must be exactly 32 bytes/),
					}),
				);
			}
		});

		test.skipIf(isWasmParityBackend())(
			"closed rejects (not resolves) when the connection fails to establish",
			async () => {
				// Needs a real unreachable UDP endpoint; the wasm harness runs over an
				// in-memory relay with no way to address a dead peer.
				// Port 1 is unbindable/unreachable — connect must fail. Per W3C both
				// ready and closed reject with the same error, so a consumer can tell a
				// failed connect from a clean close.
				const wt = new WebTransport("https://127.0.0.1:1", {
					tls: { insecureSkipVerify: true },
					limits: { handshakeTimeoutMs: 1500 },
				});
				await expect(wt.ready).rejects.toBeInstanceOf(WebTransportError);
				await expect(wt.closed).rejects.toBeInstanceOf(WebTransportError);
			},
		);

		test.skipIf(isWasmParityBackend())(
			"draining resolves (does not hang) when the session closes without a local close()",
			async () => {
				// Same reason as above: the failed-connect trigger needs a real socket.
				// `draining` must resolve when the session enters its closing phase from
				// something other than a local close() — here a failed connect settles
				// `closed`, which resolves `draining`. Previously it only resolved via
				// local close() and would hang forever otherwise.
				const wt = new WebTransport("https://127.0.0.1:1", {
					tls: { insecureSkipVerify: true },
					limits: { handshakeTimeoutMs: 1500 },
				});
				wt.closed.catch(() => {});
				wt.ready.catch(() => {});
				await expect(
					Promise.race([
						wt.draining,
						new Promise((_, reject) =>
							setTimeout(() => reject(new Error("draining hung")), 5000),
						),
					]),
				).resolves.toBeUndefined();
			},
		);

		test.skipIf(isWasmParityBackend())(
			"connect failure: observing only closed (never awaiting ready) does not leak an unhandled rejection",
			async () => {
				// Same reason as above: the failed-connect trigger needs a real socket.
				// Both #ready and #closed reject on connect failure; awaiting only one
				// must not leave the other as an unhandled rejection (process-aborting
				// under --unhandled-rejections=strict).
				const wt = new WebTransport("https://127.0.0.1:1", {
					tls: { insecureSkipVerify: true },
					limits: { handshakeTimeoutMs: 1500 },
				});
				await expect(wt.closed).rejects.toBeInstanceOf(WebTransportError);
				// Give any unhandled-rejection microtask a tick to fire before the test ends.
				await Bun.sleep(50);
			},
		);

		test("createBidirectionalStream accepts sendOrder and validates sendGroup ownership", async () => {
			const wt = await harness.open();
			// Both backends have a nominally-private send-group class, so the union
			// needs a cast even though each half is self-consistent.
			const group = wt.createSendGroup() as never;
			const withSendOrder = await wt.createBidirectionalStream({
				sendOrder: 1,
			});
			expect(withSendOrder.readable).toBeInstanceOf(ReadableStream);
			expect(withSendOrder.writable).toBeInstanceOf(WritableStream);
			const withSendGroup = await wt.createBidirectionalStream({
				sendGroup: group,
			});
			expect(withSendGroup.readable).toBeInstanceOf(ReadableStream);
			expect(withSendGroup.writable).toBeInstanceOf(WritableStream);
			await expect(
				wt.createBidirectionalStream({ sendGroup: {} as unknown as never }),
			).rejects.toThrow(/sendGroup belongs to another transport/);
			const other = await harness.open();
			try {
				await expect(
					wt.createBidirectionalStream({
						sendGroup: other.createSendGroup() as never,
					}),
				).rejects.toThrow(/sendGroup belongs to another transport/);
			} finally {
				other.close();
			}
			wt.close();
		});

		test("createUnidirectionalStream accepts sendOrder and validates sendGroup ownership", async () => {
			const wt = await harness.open();
			const group = wt.createSendGroup() as never;
			const withSendOrder = await wt.createUnidirectionalStream({
				sendOrder: 1,
			});
			expect(withSendOrder).toBeInstanceOf(WritableStream);
			const withSendGroup = await wt.createUnidirectionalStream({
				sendGroup: group,
			});
			expect(withSendGroup).toBeInstanceOf(WritableStream);
			await expect(
				wt.createUnidirectionalStream({ sendGroup: {} as unknown as never }),
			).rejects.toThrow(/sendGroup belongs to another transport/);
			const other = await harness.open();
			try {
				await expect(
					wt.createUnidirectionalStream({
						sendGroup: other.createSendGroup() as never,
					}),
				).rejects.toThrow(/sendGroup belongs to another transport/);
			} finally {
				other.close();
			}
			wt.close();
		});
	},
);

/**
 * Native GOAWAY send path.
 *
 * A native server sends an H3 `GOAWAY` (connection-scoped: "don't open new
 * sessions on this connection") and the native client peer observes it — its
 * `draining` settles, since the fork folds a received GOAWAY into the same
 * signal as `WT_DRAIN_SESSION`. The session stays usable afterwards: GOAWAY is a
 * warning, not an ending.
 *
 * Scope note: native is single-session-per-connection, so the "refuse a second
 * session" enforcement is not reachable through the public API. What is testable
 * — and all this proves — is the send capability plus the peer observably
 * receiving it. The negative control shows that without the send, nothing on the
 * wire settles the peer's `draining`.
 */

import { describe, expect, it, spyOn } from "bun:test";
import { createServer, type ServerSession } from "../../../src/index.js";
import { __TESTING__ } from "../../../src/internal.js";
import {
	nextWithTimeout,
	readWithTimeout,
	withHarness,
	withTimeout,
} from "../../helpers/harness.js";
import { connectWithRetry } from "../../helpers/network.js";

const TOKEN_DATAGRAM_TIMEOUT_MS = 5000;

// Watches one server session for the token datagram that identifies it as the
// one backing this client. Bounded so a session that never sees the token fails
// the wait instead of parking the loop forever.
async function markOnTokenDatagram(
	session: ServerSession,
	token: string,
	onMatch: (session: ServerSession) => void,
): Promise<void> {
	const iter = session.incomingDatagrams()[Symbol.asyncIterator]();
	const decoder = new TextDecoder();
	try {
		const deadline = Date.now() + TOKEN_DATAGRAM_TIMEOUT_MS;
		while (Date.now() < deadline) {
			const received = await nextWithTimeout(
				iter,
				TOKEN_DATAGRAM_TIMEOUT_MS,
				"native goaway server token datagram",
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
		await withTimeout(
			Promise.resolve(iter.return?.()),
			TOKEN_DATAGRAM_TIMEOUT_MS,
			"release token reader",
		);
	}
}

// `connectWithRetry` may open more than one session; a token datagram
// round-trip identifies the server session actually backing this client.
async function captureServerSession(
	client: { sendDatagram(d: Uint8Array): Promise<void> },
	getSession: () => ServerSession | undefined,
	token: string,
): Promise<ServerSession> {
	const deadline = Date.now() + 5000;
	while (!getSession() && Date.now() < deadline) {
		await withTimeout(
			client.sendDatagram(new TextEncoder().encode(token)),
			TOKEN_DATAGRAM_TIMEOUT_MS,
			"send token",
		);
		await Bun.sleep(25);
	}
	const session = getSession();
	if (!session) throw new Error("server never saw the token datagram");
	return session;
}

describe("native GOAWAY send path", () => {
	it("server goAway() settles the client's draining, and the session stays usable", async () => {
		await withHarness(async (h) => {
			const token = `goaway-${Math.random().toString(36).slice(2)}`;
			let serverSession: ServerSession | undefined;

			const server = h.track(
				createServer({
					port: 0,
					tls: { certPem: "", keyPem: "" },
					onSession: (s) => {
						void markOnTokenDatagram(s, token, (matched) => {
							serverSession = matched;
						}).catch(() => {});
					},
				}),
			);

			const client = h.track(
				await connectWithRetry(`https://127.0.0.1:${server.address.port}`, {
					tls: { insecureSkipVerify: true },
				}),
			);

			const session = await captureServerSession(
				client,
				() => serverSession,
				token,
			);

			let closedEarly = false;
			void client.closed.then(
				() => {
					closedEarly = true;
				},
				() => {
					closedEarly = true;
				},
			);

			// The peer merges two wire signals. Witness which handle method is called too.
			const proto = __TESTING__.nativeAddonForTests?.SessionHandle.prototype;
			if (!proto) throw new Error("native server handle unavailable");
			const goAway = spyOn(proto, "goAway");
			const drain = spyOn(proto, "drain");
			try {
				session.goAway();
				expect(
					goAway,
					"GOAWAY must be requested on the native handle",
				).toHaveBeenCalledTimes(1);
				expect(drain).not.toHaveBeenCalled();
			} finally {
				goAway.mockRestore();
				drain.mockRestore();
			}
			await withTimeout(client.draining, 5000, "native goaway peer observe");

			// A GOAWAY is a warning, not an ending: the session must still be open
			// and still able to carry a fresh stream.
			expect(closedEarly).toBe(false);
			const stream = await client.createBidirectionalStream();
			const incoming = session.incomingBidirectionalStreams.getReader();
			const payload = Buffer.from([1, 2, 3]);
			stream.end(payload);
			const accepted = await readWithTimeout(
				incoming,
				5000,
				"accept after GOAWAY",
			);
			if (accepted.done) throw new Error("GOAWAY ended incoming streams");
			const reader = accepted.value.readable.getReader();
			const chunks: Uint8Array[] = [];
			for (;;) {
				const part = await readWithTimeout(reader, 5000, "stream after GOAWAY");
				if (part.done) break;
				if (!part.value.byteLength || chunks.length >= 3)
					throw new Error("unexpected GOAWAY stream data");
				chunks.push(part.value);
			}
			expect(
				Buffer.concat(chunks),
				"GOAWAY stream payload must remain intact",
			).toEqual(Buffer.from([1, 2, 3]));
			await withTimeout(
				accepted.value.writable.close(),
				5000,
				"finish after GOAWAY",
			);
			expect(closedEarly).toBe(false);

			client.close();
			await server.close();
		});
	}, 20000);

	it("negative control: without goAway(), draining does not settle from the wire", async () => {
		await withHarness(async (h) => {
			const token = `nogoaway-${Math.random().toString(36).slice(2)}`;
			let serverSession: ServerSession | undefined;

			const server = h.track(
				createServer({
					port: 0,
					tls: { certPem: "", keyPem: "" },
					onSession: (s) => {
						void markOnTokenDatagram(s, token, (matched) => {
							serverSession = matched;
						}).catch(() => {});
					},
				}),
			);

			const client = h.track(
				await connectWithRetry(`https://127.0.0.1:${server.address.port}`, {
					tls: { insecureSkipVerify: true },
				}),
			);

			await captureServerSession(client, () => serverSession, token);

			// No goAway() and no close(): the session stays open, so `draining`
			// (which also races `closed`) must stay pending. A resolved draining
			// here would mean the positive test proved nothing.
			const sentinel = Symbol("pending");
			const raced = await Promise.race([
				client.draining.then(() => "settled" as const),
				Bun.sleep(1500).then(() => sentinel),
			]);
			expect(raced).toBe(sentinel);

			client.close();
			await server.close();
		});
	}, 20000);
});

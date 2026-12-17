/**
 * A server app that never reads datagrams must not pin its sessions.
 *
 * The native datagram forwarder is the only task that releases a session's
 * counters when the peer closes. It used to `await` a send into the bounded
 * JS-facing channel, so once the app left that channel full the task parked
 * forever and `sessionsActive` never returned to 0 (SPEC "Incoming datagram
 * delivery": overflow is dropped, never awaited).
 */

import { describe, expect, it } from "bun:test";
import { connect, createServer } from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { waitFor, withTimeout } from "../../helpers/harness.js";

async function runUnreadSession(count: number) {
	const cert = generateCertForNames(["localhost", "127.0.0.1"]);
	expect(cert).not.toBeNull();
	if (!cert) throw new Error("certificate generation failed");

	let serverClosed: Promise<unknown> | undefined;
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		// Stream-only style app: incomingDatagrams() is never iterated.
		onSession: (session) => {
			serverClosed = session.closed.then(
				(info) => ({ info }),
				(failure) => ({ failure }),
			);
		},
	});
	try {
		const client = await connect(
			`https://127.0.0.1:${server.address.port}/unread`,
			{ tls: { insecureSkipVerify: true } },
		);
		const payload = new Uint8Array(16);
		for (let i = 0; i < count; i += 1) {
			await client.sendDatagram(payload);
			// Stay under the default 2000/s per-IP datagram ingress bucket.
			if (i % 200 === 199) await Bun.sleep(150);
		}
		// Let the tail of the burst reach the server before the peer closes.
		await Bun.sleep(500);
		expect(
			client.metricsSnapshot().datagramsOut,
			"client must submit every scheduled unread datagram",
		).toBe(count);
		const live = server.metricsSnapshot();
		expect(live.sessionsActive, "one live unread session before close").toBe(1);
		expect(
			live.datagramsIn,
			"unread test must exercise native ingress",
		).toBeGreaterThan(0);
		expect(live.datagramsIn).toBeLessThanOrEqual(count);
		expect(
			live.queuedBytesGlobal,
			"unread datagrams must retain a receive budget before close",
		).toBeGreaterThan(0);
		if (count > 2048)
			expect(
				live.datagramsIn,
				"overflow requires more than one full channel",
			).toBeGreaterThan(2048);
		await client.close({ code: 77, reason: "unread" });
		await waitFor(
			() => server.metricsSnapshot().sessionsActive,
			(n) => n === 0,
			8000,
			50,
			"sessionsActive returns to 0",
		);
		expect(serverClosed).toBeDefined();
		const closed = await withTimeout(
			serverClosed as Promise<unknown>,
			5000,
			"server-side session.closed settles",
		);
		expect(
			closed,
			"unread session must resolve with peer close details",
		).toMatchObject({ info: { code: 77, reason: "unread" } });
		const final = server.metricsSnapshot();
		expect(
			final.queuedBytesGlobal,
			"unread datagrams release receive budget",
		).toBe(0);
		return final;
	} finally {
		await server.close();
		cert.cleanup();
	}
}

describe("unread datagrams do not pin the session", () => {
	it("releases the session after 500 unread datagrams (control)", async () => {
		const m = await runUnreadSession(500);
		expect(m.sessionsActive).toBe(0);
		expect(m.datagramsDroppedQueueSession).toBe(0);
	}, 30_000);

	it("releases the session after 2300 unread datagrams and counts the drops", async () => {
		const m = await runUnreadSession(2300);
		expect(m.sessionsActive).toBe(0);
		// An unrelated drop (e.g. the ingress rate limit) must not be
		// mistaken for an overflow of the unread JS-facing channel.
		expect(m.datagramsDroppedQueueSession).toBeGreaterThan(0);
		expect(m.datagramsDroppedRateLimited).toBe(0);
		expect(m.datagramsDroppedTooLarge).toBe(0);
		expect(m.datagramsDroppedQueueGlobal).toBe(0);
		expect(m.datagramsDropped).toBe(
			(m.datagramsDroppedQueueSession as number) +
				(m.datagramsDroppedTransportBuffer as number),
		);
	}, 40_000);
});

/**
 * The per-server datagram reflector: a matched datagram is answered in
 * native and never reaches JavaScript; everything else takes the ordinary
 * path untouched. Pinned from the outside: the reply bytes, the metrics,
 * the non-delivery, and the clear.
 *
 * The reflector is excluded from the 1.0 public surface: it is reached here
 * through `__TESTING__.serverInternals(server)`, and the last case pins that
 * the public server object and its public snapshot carry none of it.
 */

import { describe, expect, it } from "bun:test";
import type {
	ClientSession,
	ServerSession,
	WebTransportServer,
} from "../../../src/index.js";
import { __TESTING__, createServer } from "../../../src/index.js";
import {
	INTERNAL_METRIC_KEYS,
	type ServerInternals,
} from "../../../src/native/server/server-internals.js";
import {
	nextWithTimeout,
	waitFor,
	withTimeout,
} from "../../helpers/harness.js";
import { connectWithRetry } from "../../helpers/network.js";

const G6_RULE = {
	minLength: 48,
	replyLength: 48,
	match: [
		{ offset: 0, bytes: new Uint8Array([0x54, 0x4c]) },
		{ offset: 2, bytes: new Uint8Array([3, 0]) },
		{ offset: 44, bytes: new Uint8Array([1]) },
	],
	rewrite: [
		{ op: "copy", from: 12, to: 28, length: 8 },
		{ op: "zero", at: 4, length: 8 },
		{ op: "nowNs", at: 12 },
		{ op: "holdNs", at: 36 },
		{ op: "set", at: 44, value: 2 },
	],
} as const;

function readU64(bytes: Uint8Array, offset: number): bigint {
	return new DataView(
		bytes.buffer,
		bytes.byteOffset,
		bytes.byteLength,
	).getBigUint64(offset, true);
}

function readU16(bytes: Uint8Array, offset: number): number {
	return new DataView(
		bytes.buffer,
		bytes.byteOffset,
		bytes.byteLength,
	).getUint16(offset, true);
}

function actionStamp(actual: bigint, sequence: bigint): Uint8Array {
	const bytes = new Uint8Array(64);
	const view = new DataView(bytes.buffer);
	view.setUint16(0, 0x4c54, true);
	view.setUint16(2, 3, true);
	view.setBigUint64(4, 7n, true);
	view.setBigUint64(12, actual, true);
	view.setBigUint64(20, sequence, true);
	bytes[44] = 1;
	return bytes;
}

type Fixture = {
	/** The internal accessor: the reflector is not on the public server. */
	server: ServerInternals;
	/** The same server as the application sees it. */
	publicServer: WebTransportServer;
	session: ServerSession;
	client: ClientSession;
	fromClient: AsyncIterator<Uint8Array>;
	toClient: AsyncIterator<Uint8Array>;
};

async function next(
	iter: AsyncIterator<Uint8Array>,
	label: string,
): Promise<Uint8Array> {
	const result = await nextWithTimeout(iter, 2_000, label);
	if (result.done || result.value === undefined) {
		throw new Error(`${label}: stream ended before a datagram arrived`);
	}
	return result.value;
}

async function withSession(body: (f: Fixture) => Promise<void>): Promise<void> {
	const accepted = Promise.withResolvers<ServerSession>();
	const server = createServer({
		port: 0,
		tls: { certPem: "", keyPem: "" },
		onSession: (s) => accepted.resolve(s),
	});
	let client: ClientSession | undefined;
	let fromClient: AsyncIterator<Uint8Array> | undefined;
	let toClient: AsyncIterator<Uint8Array> | undefined;
	try {
		client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		const session = await withTimeout(
			accepted.promise,
			3000,
			"reflector accepted session",
		);
		fromClient = session.incomingDatagrams()[Symbol.asyncIterator]();
		toClient = client.incomingDatagrams()[Symbol.asyncIterator]();
		await body({
			server: __TESTING__.serverInternals(server),
			publicServer: server,
			session,
			client,
			fromClient,
			toClient,
		});
	} finally {
		await fromClient?.return?.();
		await toClient?.return?.();
		client?.close();
		await server.close();
	}
}

describe("native datagram reflector", () => {
	it("answers a matched datagram in native and never delivers it to JS", async () => {
		await withSession(async (fixture) => {
			const { server, session, client, fromClient, toClient } = fixture;
			server.setDatagramReflector(G6_RULE);
			await client.sendDatagram(actionStamp(123_456n, 9n));
			// Observe either routing decision before waiting for a reply. A bypass
			// queues the matched payload on the server instead of reflecting it.
			const hits = await waitFor(
				() => server.metricsSnapshot().datagramReflectHits,
				(count) => count === 1 || session.metricsSnapshot().queuedBytes > 0,
				2_000,
				5,
				"matched datagram routing",
			);
			expect(hits, "matched datagram must take the native reflector path").toBe(
				1,
			);
			const reply = await next(toClient, "reflected ack");
			expect(reply.byteLength).toBe(48);
			expect(readU16(reply, 0)).toBe(0x4c54);
			expect(readU16(reply, 2)).toBe(3);
			expect(readU64(reply, 4)).toBe(0n); // intended zeroed
			const firstTimestamp = readU64(reply, 12); // The first sample may be the clock origin.
			expect(readU64(reply, 20)).toBe(9n); // sequence kept
			expect(readU64(reply, 28)).toBe(123_456n); // client actual echoed
			const holdNs = readU64(reply, 36);
			expect(reply[44]).toBe(2); // CLASS_ACK

			// A non-matching datagram still reaches JS.
			await client.sendDatagram(new Uint8Array([9, 9, 9]));
			const delivered = await next(fromClient, "unmatched passthrough");
			expect(Array.from(delivered)).toEqual([9, 9, 9]);

			// The peer can receive the reply before the sending worker
			// increments its completion counter. Inspect one settled snapshot.
			const m = await waitFor(
				() => server.metricsSnapshot(),
				(metrics) =>
					(metrics.datagramReflectSent ?? 0) > 0 ||
					(metrics.datagramReflectSendErrors ?? 0) > 0,
				2_000,
				5,
				"reflector send accounting",
			);
			expect(m.datagramReflectHits).toBe(1);
			expect(m.datagramReflectSent).toBe(1);
			expect(m.datagramReflectSendErrors).toBe(0);
			expect(m.datagramReflectQueueFull).toBe(0);
			expect(m.datagramReflectHold?.count).toBe(1);
			expect(m.datagramsIn).toBe(2);
			expect(m.datagramReflectHold?.sumSecs).toBe(Number(holdNs) / 1e9);
			await Bun.sleep(5);
			await client.sendDatagram(actionStamp(1n, 10n));
			const later = await next(toClient, "later reflected ack");
			expect(readU64(later, 12)).toBeGreaterThan(firstTimestamp);
			expect(readU64(later, 20)).toBe(10n);
		});
	});

	it("reports live-session quinn aggregates beside the app's own tallies", async () => {
		await withSession(async ({ server, client, fromClient }) => {
			await client.sendDatagram(new Uint8Array([1, 2, 3]));
			await next(fromClient, "aggregate round trip");

			const m = server.metricsSnapshot();
			expect(m.quicSessions).toBe(1);
			// One UDP datagram can carry several frames and a DATAGRAM frame can
			// share a packet with others, so the only sound assertion is that
			// both stages counted the traffic that just crossed them.
			expect(m.quicDatagramFramesReceived).toBeGreaterThanOrEqual(1);
			expect(m.quicUdpDatagramsReceived).toBeGreaterThanOrEqual(1);
			expect(m.quicUdpDatagramsSent).toBeGreaterThanOrEqual(1);
			expect(m.quicPacketsSent).toBeGreaterThanOrEqual(1);
			expect(m.quicPacketsLost).toBe(0);
		});
	});

	it("delivers the same datagram to JS once the rule is cleared", async () => {
		await withSession(async ({ server, client, fromClient }) => {
			server.setDatagramReflector(G6_RULE);
			server.setDatagramReflector(null);
			await client.sendDatagram(actionStamp(1n, 2n));
			const delivered = await next(fromClient, "cleared passthrough");
			expect(Array.from(delivered)).toEqual(Array.from(actionStamp(1n, 2n)));
			expect(server.metricsSnapshot().datagramReflectHits).toBe(0);
		});
	});

	it("re-validates the rule in native: an out-of-range op is a RangeError before any state changes", async () => {
		await withSession(async ({ server, client, toClient }) => {
			server.setDatagramReflector(G6_RULE);
			const bad = { ...G6_RULE, rewrite: [{ op: "nowNs", at: 41 }] };
			// Bypass the TypeScript validator on purpose to reach the native one.
			const raw = server as unknown as {
				setDatagramReflector: (r: unknown) => void;
			};
			expect(() => raw.setDatagramReflector(bad)).toThrow(RangeError);

			// The refused rule left the installed one in place: a match is still
			// reflected. A set-then-validate regression would fail here, not above.
			await client.sendDatagram(actionStamp(77n, 5n));
			const reply = await next(toClient, "reflected after refusal");
			expect(reply.byteLength).toBe(48);
			expect(reply[44]).toBe(2);
			expect(readU64(reply, 28)).toBe(77n);
			expect(readU64(reply, 20)).toBe(5n);
			expect(server.metricsSnapshot().datagramReflectHits).toBe(1);
		});
	});

	it("strips every internal counter from the public snapshot and keeps it on the internal one", async () => {
		await withSession(async (fixture) => {
			const { server, publicServer, client, toClient, fromClient } = fixture;
			// A reflected datagram, so even the observation-gated histogram
			// (`datagramReflectHold`) is present on the internal snapshot.
			server.setDatagramReflector(G6_RULE);
			await client.sendDatagram(actionStamp(5n, 1n));
			await next(toClient, "reflected ack for the strip check");
			// The sender can deliver the ACK before the receive loop records hold.
			// A later unmatched payload must pass through that same loop.
			await client.sendDatagram(new Uint8Array([9, 9, 9]));
			const marker = await next(fromClient, "post-reflection marker");
			expect(Array.from(marker)).toEqual([9, 9, 9]);
			const snapshot = server.metricsSnapshot();
			expect(snapshot.datagramReflectHold?.count).toBe(1);
			const internal = snapshot as Record<string, unknown>;
			expect(snapshot.sessionHighWater).toBe(1);
			expect(snapshot.sessionReservations).toBe(1);
			expect(snapshot.sessionCapRefusals).toBe(0);
			const internalNames = Object.keys(internal).filter((key) =>
				/^(datagramReflect|udpSendBatch|datagramPumps|quic|sessionHighWater$|sessionReservations$|sessionCapRefusals$)/.test(
					key,
				),
			);
			expect(internalNames.sort()).toEqual([...INTERNAL_METRIC_KEYS].sort());
			expect(new Set(internalNames).size).toBe(14 + 10 + 2 + 7 + 3);
			const missing = INTERNAL_METRIC_KEYS.filter((key) => !(key in internal));
			expect(missing).toEqual([]);
			const publicSnapshot = publicServer.metricsSnapshot();
			const leaked = INTERNAL_METRIC_KEYS.filter(
				(key) => key in publicSnapshot,
			);
			expect(leaked).toEqual([]);
		});
	});

	it("is absent from the public server and from its public snapshot", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			const bag = server as unknown as Record<string, unknown>;
			expect("setDatagramReflector" in bag).toBe(false);
			expect("serverReflectRingBypass" in bag).toBe(false);
			const internals = __TESTING__.serverInternals(server);
			internals.setDatagramReflector(G6_RULE);
			expect(internals.metricsSnapshot().datagramReflectHits).toBe(0);
			const publicKeys = Object.keys(server.metricsSnapshot());
			expect(publicKeys.filter((k) => k.startsWith("datagramReflect"))).toEqual(
				[],
			);
		} finally {
			await server.close();
		}
	});
});

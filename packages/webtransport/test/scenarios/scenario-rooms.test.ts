import { describe, expect, it } from "bun:test";
import { runRoomsClients } from "../../../../examples/scenarios/rooms/client.js";
import { writeMediaHeader } from "../../../../examples/scenarios/rooms/protocol.js";
import { startRoomsServer } from "../../../../examples/scenarios/rooms/server.js";
import { generateDevTls } from "../../../../examples/scenarios/shared/dev-tls.js";
import { connect } from "../../src/index.js";
import { forEachWithTimeout, nextWithTimeout } from "../helpers/harness.js";

// Keeps docs/scenarios/live-media-rooms.md's example runnable. It checks that
// the example works end to end at a small scale, not how fast it is: the
// runbook's numbers come from dedicated hardware, not from this test.
describe("scenario example: live media rooms", () => {
	it("joins rooms and meets the room delivery smoke threshold", async () => {
		const tls = generateDevTls();
		const rooms = startRoomsServer({
			port: 0,
			host: "127.0.0.1",
			tls,
			rateLimits: {
				handshakesPerSec: 1000,
				handshakesBurst: 1000,
				datagramsPerSec: 100_000,
				datagramsBurst: 100_000,
			},
		});
		try {
			const report = await runRoomsClients({
				url: `https://127.0.0.1:${rooms.port}`,
				caPem: tls.caPem,
				rooms: 3,
				publishersPerRoom: 2,
				subscribersPerRoom: 4,
				// A light stream keeps the test about correctness on a busy CI box.
				kbps: 500,
				durationMs: 2000,
			});
			expect(report.connectFailures).toBe(0);
			expect(report.joinFailures).toBe(0);
			expect(report.publishers).toBe(6);
			expect(report.subscribers).toBe(12);
			expect(report.datagramsPerFrame).toBe(2);
			expect(report.datagramsSent).toBeGreaterThan(0);
			expect(report.sendErrors).toBe(0);
			// Aggregate smoke threshold. The separate tagged test checks routing.
			expect(report.delivery).toBeGreaterThan(0.5);
			expect(report.delivery).toBeLessThanOrEqual(1);
			expect(rooms.joinFailures).toBe(0);
			expect(rooms.queueFull).toBe(0);
			// Subscribers plus the other publisher in each room.
			const perPacketTargets = 4 + 1;
			expect(report.delivery).toBeCloseTo(
				report.receivedDatagrams / (report.datagramsSent * perPacketTargets),
				3,
			);
			expect(rooms.forwarded).toBeGreaterThanOrEqual(report.receivedDatagrams);
			expect(rooms.forwarded).toBeLessThanOrEqual(
				report.datagramsSent * perPacketTargets,
			);
			const m = rooms.server.metricsSnapshot();
			expect(m.datagramMirrorCalls ?? 0).toBeGreaterThan(0);
		} finally {
			await rooms.close();
		}
	}, 30_000);

	it("refuses a malformed join", async () => {
		const tls = generateDevTls();
		const rooms = startRoomsServer({ port: 0, host: "127.0.0.1", tls });
		try {
			const session = await connect(`https://127.0.0.1:${rooms.port}`, {
				tls: { caPem: tls.caPem },
			});
			const stream = await session.createBidirectionalStream();
			stream.end(Buffer.from("not json"));
			const chunks: Buffer[] = [];
			await forEachWithTimeout(
				stream,
				5000,
				"rooms refused-session response",
				async (chunk) => {
					chunks.push(chunk as Buffer);
				},
			);
			expect(JSON.parse(Buffer.concat(chunks).toString("utf8"))).toEqual({
				error: "bad join",
			});
			const closed = await Promise.race([session.closed, Bun.sleep(5000)]);
			expect(closed).toMatchObject({ code: 4000 });
			expect(rooms.joinFailures).toBe(1);
		} finally {
			await rooms.close();
		}
	}, 30_000);
});

it("keeps per-room packet identities separate even when publisher IDs overlap", async () => {
	const tls = generateDevTls();
	const server = startRoomsServer({ port: 0, host: "127.0.0.1", tls });
	const sessions: Awaited<ReturnType<typeof connect>>[] = [];
	async function join(room: string, role: "pub" | "sub") {
		const session = await connect(`https://127.0.0.1:${server.port}`, {
			tls: { caPem: tls.caPem },
		});
		sessions.push(session);
		const stream = await session.createBidirectionalStream();
		stream.end(Buffer.from(JSON.stringify({ room, role })));
		const chunks: Buffer[] = [];
		await forEachWithTimeout(stream, 5000, "room join", (chunk) => {
			chunks.push(Buffer.from(chunk));
		});
		const reply = JSON.parse(Buffer.concat(chunks).toString());
		expect(reply).toEqual({ publisherId: role === "pub" ? 1 : 0 });
		return session;
	}
	try {
		const subs = [await join("a", "sub"), await join("b", "sub")];
		const pubs = [await join("a", "pub"), await join("b", "pub")];
		const readers = subs.map((sub) =>
			sub.incomingDatagrams()[Symbol.asyncIterator](),
		);
		for (let seq = 0; seq < 4; seq++) {
			for (const [index, pub] of pubs.entries()) {
				const bytes = new Uint8Array(16);
				writeMediaHeader(bytes, 0, seq, 0);
				bytes[15] = index + 1;
				await pub.sendDatagram(bytes);
			}
			for (const [index, reader] of readers.entries()) {
				const packet = await nextWithTimeout(reader, 5000, "room packet");
				expect(packet.done).toBe(false);
				// Publisher ID 1 is stamped by each room. The sequence and tag
				// distinguish all eight packets even when publisher IDs coincide.
				expect(Array.from(packet.value)).toEqual([
					1,
					1,
					0,
					seq,
					0,
					0,
					0,
					0,
					0,
					0,
					0,
					0,
					0,
					0,
					0,
					index + 1,
				]);
			}
		}
	} finally {
		for (const session of sessions) session.close();
		await server.close();
	}
}, 30000);

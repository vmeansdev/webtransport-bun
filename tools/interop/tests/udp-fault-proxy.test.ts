import { describe, expect, test } from "bun:test";
import { createSocket, type Socket } from "node:dgram";
import {
	assertFaultProfile,
	isQuicLongHeader,
	RELEASE_FAULT_PROFILES,
	SeededUdpFaultEngine,
	UdpFaultProxy,
} from "../udp-fault-proxy.js";

describe("seeded UDP fault engine", () => {
	test("the same seed and packet timeline produce identical decisions", () => {
		const profile = {
			name: "determinism",
			seed: 123456,
			lossRate: 0.2,
			duplicateRate: 0.25,
			reorderRate: 0.3,
			delayMs: 10,
			jitterMs: 7,
		};
		const first = new SeededUdpFaultEngine(profile, 1_000);
		const second = new SeededUdpFaultEngine(profile, 1_000);
		const firstPlans = Array.from({ length: 100 }, (_, index) =>
			first.plan(
				index % 2 === 0 ? "client-to-server" : "server-to-client",
				1_000 + index,
			),
		);
		const secondPlans = Array.from({ length: 100 }, (_, index) =>
			second.plan(
				index % 2 === 0 ? "client-to-server" : "server-to-client",
				1_000 + index,
			),
		);
		expect(secondPlans).toEqual(firstPlans);
		expect(second.evidence()).toEqual(first.evidence());
		const dropped = firstPlans.filter((p) => p.drop);
		const sent = firstPlans.filter((p) => !p.drop);
		const duplicates = sent.filter((p) => p.delaysMs.length === 2);
		// 10 +/- 7 ms jitter, with a further 25 ms for reordering.
		const reordered = sent.filter((p) => (p.delaysMs[0] ?? 0) >= 28);
		expect(dropped.length).toBeGreaterThan(0);
		expect(duplicates.length).toBeGreaterThan(0);
		expect(reordered.length).toBeGreaterThan(0);
		expect(new Set(sent.map((p) => p.delaysMs[0])).size).toBeGreaterThan(2);
		expect(first.evidence().stats).toEqual({
			seen: 100,
			forwarded: sent.length + duplicates.length,
			dropped: dropped.length,
			duplicated: duplicates.length,
			delayed: sent.length,
			reordered: reordered.length,
			blackHoled: 0,
			burstDropped: 0,
		});
		const changed = new SeededUdpFaultEngine(
			{ ...profile, seed: profile.seed + 1 },
			1_000,
		);
		expect(firstPlans).not.toEqual(
			firstPlans.map((_, i) =>
				changed.plan(
					i % 2 === 0 ? "client-to-server" : "server-to-client",
					1_000 + i,
				),
			),
		);
	});

	test("forced impairments preserve delay arithmetic and exact copy counts", () => {
		const engine = new SeededUdpFaultEngine(
			{
				name: "forced",
				seed: 777,
				delayMs: 17,
				reorderRate: 1,
				reorderExtraMs: 22,
				duplicateRate: 1,
			},
			0,
		);
		expect(engine.plan("client-to-server", 0)).toEqual({
			drop: false,
			delaysMs: [39, 40],
		});
		const lost = new SeededUdpFaultEngine(
			{ name: "lost", seed: 888, lossRate: 1, duplicateRate: 1 },
			0,
		);
		expect(lost.plan("server-to-client", 0)).toEqual({
			drop: true,
			reason: "seeded-loss",
			delaysMs: [],
		});
	});

	test("burst loss is directional and recovery is deterministic", () => {
		const engine = new SeededUdpFaultEngine(
			{
				name: "burst",
				seed: 1,
				burstLoss: { startPacket: 2, packetCount: 2 },
			},
			0,
		);
		expect(engine.plan("client-to-server", 0).drop).toBe(false);
		expect(engine.plan("client-to-server", 1)).toMatchObject({
			drop: true,
			reason: "burst-loss",
		});
		expect(engine.plan("client-to-server", 2).drop).toBe(true);
		expect(engine.plan("client-to-server", 3).drop).toBe(false);
		expect(engine.plan("server-to-client", 4).drop).toBe(false);
		expect(engine.plan("server-to-client", 5)).toEqual({
			drop: true,
			reason: "burst-loss",
			delaysMs: [],
		});
		expect(engine.evidence().stats.burstDropped).toBe(3);
	});

	test("black-hole drops only inside its bounded window and then recovers", () => {
		const engine = new SeededUdpFaultEngine(
			{
				name: "black-hole",
				seed: 2,
				blackHole: { startMs: 100, durationMs: 50 },
			},
			1_000,
		);
		expect(engine.plan("client-to-server", 1_099).drop).toBe(false);
		expect(engine.plan("client-to-server", 1_100)).toEqual({
			drop: true,
			reason: "black-hole",
			delaysMs: [],
		});
		expect(engine.plan("server-to-client", 1_149)).toEqual({
			drop: true,
			reason: "black-hole",
			delaysMs: [],
		});
		expect(engine.plan("server-to-client", 1_150).drop).toBe(false);
		expect(engine.evidence().stats.blackHoled).toBe(2);
	});

	test("release matrix names every required impairment with immutable seeds", () => {
		expect(
			RELEASE_FAULT_PROFILES.map(({ name, seed }) => [name, seed]),
		).toEqual([
			["seeded-loss", 0x1a2b3c4d],
			["seeded-duplication", 0x2a3b4c5d],
			["seeded-reordering", 0x3a4b5c6d],
			["fixed-delay", 0x4a5b6c7d],
			["seeded-jitter", 0x5a6b7c8d],
			["burst-loss", 0x6a7b8c9d],
			["black-hole-recovery", 0x7a8b9cad],
		]);
		for (const profile of RELEASE_FAULT_PROFILES) {
			expect(() => assertFaultProfile(profile)).not.toThrow();
		}
	});

	test("invalid probabilities and unbounded impairment values fail closed", () => {
		expect(() =>
			assertFaultProfile({ name: "bad", seed: 1, lossRate: 1.1 }),
		).toThrow("lossRate");
		expect(() =>
			assertFaultProfile({ name: "bad", seed: 1, jitterMs: -1 }),
		).toThrow("jitterMs");
		expect(() =>
			assertFaultProfile({
				name: "bad",
				seed: 1,
				blackHole: { startMs: 0, durationMs: 0 },
			}),
		).toThrow("durationMs");
	});
});

describe("UDP fault proxy client binding", () => {
	const bound = (socket: Socket, port = 0) =>
		new Promise<number>((resolve) =>
			socket.bind(port, "127.0.0.1", () => resolve(socket.address().port)),
		);
	const nextMessage = (socket: Socket, timeoutMs: number) =>
		new Promise<Buffer | null>((resolve) => {
			const timer = setTimeout(() => resolve(null), timeoutMs);
			socket.once("message", (data) => {
				clearTimeout(timer);
				resolve(data);
			});
		});

	test("classifies QUIC long-header packets", () => {
		expect(isQuicLongHeader(Uint8Array.of(0xc3, 0))).toBe(true);
		expect(isQuicLongHeader(Uint8Array.of(0x5b, 0))).toBe(false);
		expect(isQuicLongHeader(new Uint8Array())).toBe(false);
	});

	test("a stale short-header sender cannot capture the proxy before the new connection's Initial", async () => {
		const upstream = createSocket("udp4");
		const upstreamPort = await bound(upstream);
		upstream.on("message", (data, remote) =>
			upstream.send(data, remote.port, remote.address),
		);
		const probe = createSocket("udp4");
		const listenPort = await bound(probe);
		probe.close();
		const proxy = new UdpFaultProxy({
			listenPort,
			upstreamPort,
			profile: { name: "binding", seed: 1 },
		});
		await proxy.start();
		const stale = createSocket("udp4");
		const fresh = createSocket("udp4");
		await bound(stale);
		await bound(fresh);
		try {
			// The previous scenario's connection: a short-header ACK first.
			stale.send(Uint8Array.of(0x5b, 1, 2, 3), listenPort, "127.0.0.1");
			await Bun.sleep(50);
			const reply = nextMessage(fresh, 2000);
			fresh.send(Uint8Array.of(0xc0, 9, 9, 9), listenPort, "127.0.0.1");
			expect([...((await reply) ?? [])]).toEqual([0xc0, 9, 9, 9]);
			// Once bound, the stale socket stays ignored.
			const staleReply = nextMessage(stale, 300);
			stale.send(Uint8Array.of(0xc0, 7), listenPort, "127.0.0.1");
			expect(await staleReply).toBeNull();
			// The stale packet never reached the fault engine's accounting.
			expect(proxy.engine.evidence().stats.seen).toBe(2);
		} finally {
			proxy.close();
			stale.close();
			fresh.close();
			upstream.close();
		}
	});
});

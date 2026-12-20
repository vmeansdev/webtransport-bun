#!/usr/bin/env bun
// Measure whether unrelated parked datagrams slow a stream. The driver
// bounds this process to 240 seconds and rotates all four arms each round.
// One sample per process. PARK_SESSIONS sessions get their datagram receive
// queue filled (the server never reads datagrams), then PARK_SENDS_PER_SESSION
// server sendDatagram calls each park behind it. The measured session runs
// RR_ROUNDS 1 KiB bidi echo round trips, then a BULK_BYTES uni upload.
// Prints one JSON line.
import {
	connect,
	createServer,
} from "../../packages/webtransport/src/index.ts";
import { generateLocalhostCert } from "../../packages/webtransport/test/helpers/certs.ts";

const KiB = 1024;
const DGRAM = 1024;
const SESSION_CAP = 64 * KiB;
const PARK_SESSIONS = Number(process.env.PARK_SESSIONS ?? 16);
const PARK_SENDS = Number(process.env.PARK_SENDS_PER_SESSION ?? 0);
const RR_ROUNDS = Number(process.env.RR_ROUNDS ?? 5000);
const BULK_BYTES = Number(process.env.BULK_BYTES ?? 16 * 1024 * KiB);
const BULK_WRITE = 16 * KiB;

function deadline<T>(p: Promise<T>, ms: number, what: string): Promise<T> {
	let t: ReturnType<typeof setTimeout> | undefined;
	return Promise.race([
		p,
		new Promise<T>((_, reject) => {
			t = setTimeout(() => reject(new Error(`timed out: ${what}`)), ms);
		}),
	]).finally(() => clearTimeout(t));
}

async function waitUntil(cond: () => boolean, ms: number, what: string) {
	const end = performance.now() + ms;
	while (!cond()) {
		if (performance.now() > end) throw new Error(`timed out: ${what}`);
		await Bun.sleep(5);
	}
}

// biome-ignore lint/suspicious/noExplicitAny: the benchmark observes internal counters on both session kinds
type AnySession = any;

async function main() {
	const cert = generateLocalhostCert();
	if (!cert) throw new Error("no cert");
	const sessions: AnySession[] = [];
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		limits: {
			maxDatagramSize: DGRAM,
			maxQueuedBytesPerSession: SESSION_CAP,
			backpressureTimeoutMs: 600_000,
		},
		// Only the many-session supplement: one loopback IP holds them all.
		...(PARK_SESSIONS > 32
			? {
					rateLimits: {
						handshakesPerSec: 10_000,
						handshakesBurst: 10_000,
						handshakesBurstPerPrefix: 10_000,
						datagramsPerSec: 1_000_000,
						datagramsBurst: 1_000_000,
					},
				}
			: {}),
		onSession: async (session: AnySession) => {
			sessions.push(session);
			for await (const duplex of session.incomingBidirectionalStreams) {
				void duplex.readable.pipeTo(duplex.writable).catch(() => {});
			}
		},
	});
	const url = `https://127.0.0.1:${server.address.port}`;
	const opts = { tls: { caPem: cert.certPem, serverName: "localhost" } };

	// Parking sessions: fill each receive queue, then park sends behind it.
	const parkClients: AnySession[] = [];
	const parked: Promise<unknown>[] = [];
	let settledEarly = 0;
	const fill = new Uint8Array(DGRAM).fill(0x61);
	for (let k = 0; k < PARK_SESSIONS; k++) {
		const before = sessions.length;
		const c = await connect(url, opts);
		parkClients.push(c);
		await waitUntil(() => sessions.length > before, 5000, "park session");
		const s = sessions[sessions.length - 1];
		const full = () => s.metricsSnapshot().queuedBytes + DGRAM > SESSION_CAP;
		for (let tries = 0; !full() && tries < 20; tries++) {
			for (let i = 0; i < SESSION_CAP / DGRAM + 8; i++) {
				await c.sendDatagram(fill).catch(() => {});
			}
			await Bun.sleep(20);
		}
		if (!full()) throw new Error(`session ${k} receive queue never filled`);
		for (let i = 0; i < PARK_SENDS; i++) {
			parked.push(
				s.sendDatagram(fill).then(
					() => {
						settledEarly++;
					},
					() => {
						settledEarly++;
					},
				),
			);
		}
	}
	const waitsExpected = PARK_SESSIONS * PARK_SENDS;
	await waitUntil(
		() => server.metricsSnapshot().backpressureWaitCount >= waitsExpected,
		10_000,
		"sends parked",
	);
	await Bun.sleep(200);
	const m0 = server.metricsSnapshot();
	const idle0 = process.cpuUsage();
	await Bun.sleep(1000);
	const idle = process.cpuUsage(idle0);

	const before = sessions.length;
	const client = await connect(url, opts);
	const stream = await client.createBidirectionalStream();
	const payload = Buffer.alloc(KiB, 0x78);
	let pending = 0;
	let wake: (() => void) | null = null;
	stream.on("data", (c: Buffer) => {
		pending += c.length;
		if (pending >= KiB && wake) {
			const w = wake;
			wake = null;
			w();
		}
	});
	const roundTrip = async () => {
		await new Promise<void>((res, rej) =>
			stream.write(payload, (e: Error | null | undefined) =>
				e ? rej(e) : res(),
			),
		);
		if (pending < KiB) await new Promise<void>((res) => (wake = res));
		pending -= KiB;
	};
	for (let i = 0; i < 200; i++) await roundTrip();
	await waitUntil(() => sessions.length > before, 5000, "bench session");
	const benchSession = sessions[sessions.length - 1];

	const cpu0 = process.cpuUsage();
	const t0 = performance.now();
	for (let i = 0; i < RR_ROUNDS; i++) await roundTrip();
	const rrMs = performance.now() - t0;
	const cpu1 = process.cpuUsage(cpu0);

	const uniReader = benchSession.incomingUnidirectionalStreams.getReader();
	const drained = (async () => {
		const next = await uniReader.read();
		const r = next.value.getReader();
		let got = 0;
		for (;;) {
			const c = await r.read();
			if (c.done) return got;
			got += c.value.length;
		}
	})();
	const cpu2 = process.cpuUsage();
	const t1 = performance.now();
	const uni = await client.createUnidirectionalStream();
	const chunk = Buffer.alloc(BULK_WRITE);
	for (let sent = 0; sent < BULK_BYTES; sent += BULK_WRITE) {
		await new Promise<void>((res, rej) =>
			uni.write(chunk, (e: Error | null | undefined) => (e ? rej(e) : res())),
		);
	}
	uni.end();
	const got = await deadline(drained, 60_000, "bulk drain");
	const bulkMs = performance.now() - t1;
	const cpu3 = process.cpuUsage(cpu2);
	if (got !== BULK_BYTES) throw new Error(`bulk read ${got} of ${BULK_BYTES}`);

	const m1 = server.metricsSnapshot();
	const result = {
		name: "p8q-parked-bench",
		parkSessions: PARK_SESSIONS,
		parkSendsPerSession: PARK_SENDS,
		parkedExpected: waitsExpected,
		backpressureWaitBefore: m0.backpressureWaitCount,
		backpressureWaitAfter: m1.backpressureWaitCount,
		backpressureTimeouts: m1.backpressureTimeoutCount,
		datagramsSkippedQueueFull: m1.datagramsSkippedQueueFull,
		settledEarly,
		idle_cpu_ms_per_s: Number(((idle.user + idle.system) / 1000).toFixed(1)),
		rr_us: Number(((rrMs * 1000) / RR_ROUNDS).toFixed(3)),
		rr_cpu_us_per_round: Number(
			((cpu1.user + cpu1.system) / RR_ROUNDS).toFixed(3),
		),
		bulk_mibps: Number(
			(BULK_BYTES / (1024 * KiB) / (bulkMs / 1000)).toFixed(2),
		),
		bulk_cpu_ms: Number(((cpu3.user + cpu3.system) / 1000).toFixed(1)),
	};
	if (settledEarly !== 0 || m1.backpressureTimeoutCount !== 0) {
		throw new Error(
			`parked sends did not stay parked: ${JSON.stringify(result)}`,
		);
	}
	if (m0.backpressureWaitCount !== waitsExpected) {
		throw new Error(`unexpected wait count: ${JSON.stringify(result)}`);
	}
	console.log(JSON.stringify(result));
	client.close();
	for (const c of parkClients) c.close();
	await deadline(server.close(), 10_000, "server close");
	await Promise.allSettled(parked);
	cert.cleanup();
	process.exit(0);
}

main().catch((e) => {
	console.error(e);
	process.exit(1);
});

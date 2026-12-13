/**
 * Inbound datagrams past a server session's byte budget, on every client ×
 * server engine pair (docs/SPEC.md, "Receive overflow policy"). A server whose
 * session cannot take one more `maxDatagramSize` datagram stops pulling: the
 * rest wait in the transport's receive buffer and arrive once the application
 * reads. Until 1.0.0 a wasm server pulled and dropped them (4 of 30 delivered
 * where native delivered 30). Past the budget and that buffer the transport
 * evicts the oldest, and `datagramsDroppedTransportBuffer` counts them while
 * the session is still open and the application is not reading (until 1.0.0
 * native counted none). Once the session has ended every datagram the server
 * received is accounted for: delivered or counted in `datagramsDropped`, all
 * of them here evictions. On paced loopback the server receives every
 * datagram sent, so the test asserts sent = delivered + datagramsDropped.
 */
import { describe, expect, test } from "bun:test";
import { createServer, WebTransport } from "../../src/index.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { createServer as createWasmServer } from "../../src/wasm/server/wasm-create-server.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import {
	nextWithTimeout,
	sleep,
	waitFor,
	withTimeout,
} from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

type Engine = "native" | "wasm";
// biome-ignore lint/suspicious/noExplicitAny: one shape spans both engines' servers and sessions
type Loose = any;

const ENGINES: Engine[] = ["native", "wasm"];
const WAIT_MS = 5000;
const rateLimits = { datagramsPerSec: 1_000_000, datagramsBurst: 1_000_000 };

const wasm = wasmAvailable ? await loadWasmModule() : null;
const cert = wasm
	? (JSON.parse(
			wasm.wt_generate_cert(
				"localhost",
				14,
				Math.floor(Date.now() / 1000) - 60,
			),
		) as { certPem: string; keyPem: string; hashBase64: string })
	: null;

async function startServer(
	engine: Engine,
	budget: number,
	cleanups: (() => unknown)[],
) {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const sessions: Loose[] = [];
	const options = {
		host: "127.0.0.1",
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: (s: Loose) => void sessions.push(s),
		limits: {
			maxQueuedBytesPerSession: budget,
			maxQueuedBytesPerStream: budget,
		},
		rateLimits,
	};
	let srv: Loose;
	let port: number;
	if (engine === "native") {
		srv = createServer({ ...options, port: 0 });
		port = srv.address.port;
	} else {
		const udp = await BunUdpTransport.bind("127.0.0.1", 0);
		port = udp.localPort as number;
		srv = await createWasmServer({
			...options,
			port,
			wasm,
			bind: async () => udp,
		});
	}
	cleanups.push(() => srv.close());
	return { srv, port, sessions };
}

async function openClient(
	engine: Engine,
	port: number,
	cleanups: (() => unknown)[],
): Promise<Loose> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	if (engine === "native") {
		const wt = new WebTransport(`https://127.0.0.1:${port}`, {
			serverCertificateHashes: [
				{ algorithm: "sha-256", value: Buffer.from(cert.hashBase64, "base64") },
			],
		});
		cleanups.push(() => wt.close());
		await withTimeout(wt.ready, WAIT_MS, "native ready");
		return wt;
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	cleanups.push(() => udp.close?.());
	const { session, manager } = await withTimeout(
		connectWasm(wasm, udp, "localhost", "127.0.0.1:0", `127.0.0.1:${port}`, {
			certHashBase64: cert.hashBase64,
		}),
		WAIT_MS,
		"wasm connect",
	);
	cleanups.push(() => manager.close());
	const wt = new WasmWebTransport(session);
	cleanups.push(() => wt.close());
	await withTimeout(wt.ready, WAIT_MS, "wasm ready");
	return wt;
}

async function withPair(
	server: Engine,
	client: Engine,
	budget: number,
	body: (srv: Loose, session: Loose, wt: Loose) => Promise<void>,
) {
	const cleanups: (() => unknown)[] = [];
	try {
		const rig = await startServer(server, budget, cleanups);
		const wt = await openClient(client, rig.port, cleanups);
		const [session] = await waitFor(
			() => rig.sessions,
			(s) => s.length === 1,
			WAIT_MS,
			5,
			"server session",
		);
		await body(rig.srv, session, wt);
	} finally {
		for (const fn of cleanups.reverse()) {
			try {
				await withTimeout(Promise.resolve(fn()), WAIT_MS, "cleanup");
			} catch {}
		}
	}
}

async function send(wt: Loose, count: number, size: number, gapMs: number) {
	const writer = wt.datagrams.writable.getWriter();
	for (let i = 0; i < count; i++) {
		await withTimeout(
			writer.write(new Uint8Array(size).fill(i % 256)),
			WAIT_MS,
			`datagram ${i}`,
		);
		await sleep(gapMs);
	}
	writer.releaseLock();
}

/** The server snapshot once `done` holds, or the last one after `WAIT_MS`. */
async function settled(srv: Loose, done: (m: Loose) => boolean) {
	for (let waited = 0; waited < WAIT_MS; waited += 20) {
		if (done(srv.metricsSnapshot())) break;
		await sleep(20);
	}
	return srv.metricsSnapshot();
}

/** Read until nothing more arrives for `idleMs`; the count read. */
async function readUntilIdle(session: Loose, idleMs: number) {
	const it = session.incomingDatagrams()[Symbol.asyncIterator]();
	let read = 0;
	for (;;) {
		try {
			const r = await nextWithTimeout(it, idleMs, "datagram");
			if (r.done) return read;
			read++;
		} catch {
			return read;
		}
	}
}

describe.skipIf(!wasmAvailable)(
	"inbound datagrams past the session budget",
	() => {
		for (const server of ENGINES)
			for (const client of ENGINES) {
				test(`${client} client → ${server} server: a full session holds them until the app reads`, async () => {
					await withPair(server, client, 4096, async (srv, session, wt) => {
						await send(wt, 30, 1000, 5);
						await sleep(300);
						expect(srv.metricsSnapshot().datagramsDropped).toBe(0);
						const it = session.incomingDatagrams()[Symbol.asyncIterator]();
						const got: number[] = [];
						for (let i = 0; i < 30; i++) {
							const r = await nextWithTimeout(it, WAIT_MS, `datagram ${i}`);
							got.push(r.value[0]);
						}
						expect(got).toEqual([...Array(30).keys()]);
						expect(srv.metricsSnapshot().datagramsDropped).toBe(0);
					});
				});

				// The session holds about four of the 30 and the transport the rest
				// when the client ends the session. Native drops the transport's
				// with the connection and counts nothing; wasm does the same.
				test(`${client} client → ${server} server: datagrams still in the transport when the session ends are counted nowhere`, async () => {
					await withPair(server, client, 4096, async (srv, session, wt) => {
						await send(wt, 30, 1000, 5);
						await sleep(300);
						wt.close();
						await withTimeout(session.closed, WAIT_MS, "server session closed");
						await sleep(300);
						const m = srv.metricsSnapshot();
						expect({
							dropped: m.datagramsDropped,
							transportBuffer: m.datagramsDroppedTransportBuffer,
						}).toEqual({ dropped: 0, transportBuffer: 0 });
					});
				});

				// The same, ended by server.close() with the session live: the
				// datagrams the transport holds are neither received nor dropped.
				// A wasm server pulled them into the closing session as its
				// budget freed, counting 25 in datagramsIn and in datagramsDropped.
				test(`${client} client → ${server} server: server.close() counts nothing for datagrams still in the transport`, async () => {
					await withPair(server, client, 4096, async (srv, _session, wt) => {
						await send(wt, 30, 1000, 5);
						await sleep(300);
						const before = srv.metricsSnapshot();
						await withTimeout(srv.close(), WAIT_MS, "server close");
						const m = srv.metricsSnapshot();
						// One datagram may still land on native between the two reads.
						expect(m.datagramsIn - before.datagramsIn).toBeGreaterThanOrEqual(
							0,
						);
						expect(m.datagramsIn - before.datagramsIn).toBeLessThanOrEqual(1);
						expect(m.datagramsDroppedTransportBuffer).toBe(0);
						expect(m.datagramsDropped).toBe(0);
					});
				});

				// 1000 × 500 B is past the 64 KiB budget plus the 256 KiB transport
				// buffer, so the transport drops the oldest while the app does not
				// read. The paced sends keep the network itself lossless.
				test(`${client} client → ${server} server: evictions are counted while the session is open, and every datagram is delivered or counted once it ends`, async () => {
					const SENT = 1000;
					await withPair(
						server,
						client,
						64 * 1024,
						async (srv, session, wt) => {
							await send(wt, SENT, 500, 2);
							// Nothing has read yet and the session is open.
							const open = await settled(
								srv,
								(m) => m.datagramsDroppedTransportBuffer > 0,
							);
							expect(open.datagramsDroppedTransportBuffer).toBeGreaterThan(0);
							expect(open.datagramsDropped).toBe(
								open.datagramsDroppedTransportBuffer,
							);
							await sleep(300);
							const delivered = await readUntilIdle(session, 300);
							wt.close();
							await withTimeout(
								session.closed,
								WAIT_MS,
								"server session closed",
							);
							await settled(srv, (m) => delivered + m.datagramsDropped >= SENT);
							// Nothing is counted twice: the total stays put.
							await sleep(200);
							const m = srv.metricsSnapshot();
							expect({
								accounted: delivered + m.datagramsDropped,
								transportBufferShare: m.datagramsDroppedTransportBuffer,
							}).toEqual({
								accounted: SENT,
								transportBufferShare: m.datagramsDropped,
							});
							expect(m.datagramsDroppedTransportBuffer).toBeGreaterThan(0);
						},
					);
				}, 20_000);
			}
	},
);

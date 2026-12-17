/**
 * Concurrent stream writes on one session complete while the peer keeps
 * reading: the scaled copy of the gated fairness run
 * (tools/bench/stream-fairness.ts) for the default suite. Small byte caps and
 * a short backpressureTimeoutMs stand in for a slow path; the server reads
 * every stream through one shared pacer (an aggregate read rate), so the
 * reader is slow but never stalls, and no wall-clock throttle sits on the
 * path. Each stream must deliver all bytes and end with FIN. A tagged
 * payload pairs each stream with its writer even if the order changes.
 */
import { describe, expect, test } from "bun:test";
import {
	connect,
	createServer as createNativeServer,
	WebTransport,
} from "../../src/index.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { createServer as createWasmServer } from "../../src/wasm/server/wasm-create-server.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { readWithTimeout, sleep, withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

type Engine = "native" | "wasm";
type Limits = Record<string, number>;
type BidiPair = {
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
};
type Client = {
	ready: Promise<unknown>;
	createBidirectionalStream(): Promise<BidiPair>;
	close(): void;
};
type ServerSession = {
	incomingBidirectionalStreams: ReadableStream<BidiPair>;
};

const KiB = 1024;
const WAIT_MS = 5000;
const MiB = 1024 * KiB;
const TIMEOUT_MS = 1000;
/** Writes settle by their own timeout; this only bounds a hung one. */
const SETTLE_MS = 15_000;
/** Read rate shared by every stream of a case. At it a 16 KiB step reaches
 * each of 16 writers within 256 ms, well inside TIMEOUT_MS, so a writer that
 * gets its turn in steps never times out; the bursts carry 2 MiB, twice what
 * the reader takes in one TIMEOUT_MS. */
const RATE = MiB;
/** The writer: a 128 KiB write is one piece, and the send half of the
 * session holds one of them. */
const CLIENT: Limits = {
	maxQueuedBytesPerStream: 128 * KiB,
	maxQueuedBytesPerSession: 256 * KiB,
	maxQueuedBytesGlobal: 8 * MiB,
	backpressureTimeoutMs: TIMEOUT_MS,
};
/** The reader: a 16 KiB stream window keeps each read small, so the pacer
 * opens the window in steps of at most 16 ms. */
const SERVER: Limits = {
	maxQueuedBytesPerStream: 16 * KiB,
	maxQueuedBytesPerSession: 256 * KiB,
	maxQueuedBytesGlobal: 8 * MiB,
	backpressureTimeoutMs: TIMEOUT_MS,
};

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

async function startPair(
	engine: Engine,
	clientLimits: Limits,
	serverLimits: Limits,
) {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const cleanups: (() => unknown)[] = [];
	const sessions: ServerSession[] = [];
	const onSession = (s: unknown) => void sessions.push(s as ServerSession);
	const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
	let port: number;
	if (engine === "native") {
		const server = createNativeServer({
			host: "127.0.0.1",
			port: 0,
			tls,
			limits: serverLimits,
			onSession,
		});
		cleanups.push(() => server.close());
		port = server.address.port;
	} else {
		const udp = await BunUdpTransport.bind("127.0.0.1", 0);
		const server = await createWasmServer({
			host: "127.0.0.1",
			port: udp.localPort as number,
			tls,
			limits: serverLimits,
			wasm,
			bind: async () => udp,
			onSession,
		});
		cleanups.push(() => server.close());
		port = udp.localPort as number;
	}
	let client: Client;
	if (engine === "native") {
		const root = await withTimeout(
			connect(`https://127.0.0.1:${port}`, {
				serverCertificateHashes: [
					{
						algorithm: "sha-256",
						value: Buffer.from(cert.hashBase64, "base64"),
					},
				],
				limits: clientLimits,
			}),
			WAIT_MS,
			"native connect",
		);
		client = new WebTransport(root) as unknown as Client;
	} else {
		const clientUdp = await BunUdpTransport.bind("127.0.0.1", 0);
		cleanups.push(() => clientUdp.close());
		const { session, manager } = await withTimeout(
			connectWasm(
				wasm,
				clientUdp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${port}`,
				{ certHashBase64: cert.hashBase64, limits: clientLimits },
			),
			WAIT_MS,
			"wasm connect",
		);
		cleanups.push(() => manager.close());
		client = new WasmWebTransport(session) as unknown as Client;
	}
	cleanups.push(() => client.close());
	await withTimeout(client.ready, WAIT_MS, "client ready");
	for (let i = 0; i < 500 && sessions.length === 0; i++) await sleep(10);
	const session = sessions[0];
	if (!session) throw new Error("no server session");
	return {
		client,
		session,
		async close() {
			const errors: unknown[] = [];
			for (const c of cleanups.reverse()) {
				try {
					await withTimeout(Promise.resolve(c()), WAIT_MS, "cleanup");
				} catch (e) {
					errors.push(e);
				}
			}
			if (errors.length)
				throw new Error("all fairness resources must close", {
					cause: new AggregateError(errors),
				});
		},
	};
}

type Transfer = { tag: number; bytes: number; writes?: number };
type Outcome = { sent: Transfer[]; received: Transfer[] };
type Send = (shapes: number[][], until?: number) => Promise<Transfer[]>;

/** One shared pacer across all active streams. A read only completes on FIN. */
async function pacedReader(
	session: ServerSession,
	rate: number,
	count: number,
) {
	let free = 0;
	let delayed = 0;
	const start = performance.now();
	const readOne = async (readable: ReadableStream<Uint8Array>) => {
		const reader = readable.getReader();
		let bytes = 0;
		let tag: number | undefined;
		try {
			for (;;) {
				const chunk = await readWithTimeout(reader, SETTLE_MS, "paced read");
				if (chunk.done) {
					if (tag === undefined) throw new Error("empty stream");
					return { tag, bytes };
				}
				tag ??= chunk.value[0];
				if (!chunk.value.every((byte) => byte === tag))
					throw new Error("mixed stream payloads");
				bytes += chunk.value.length;
				const now = performance.now();
				free = Math.max(free, now) + (chunk.value.length / rate) * 1000;
				if (free - now >= 1) {
					await sleep(free - now);
					delayed++;
				}
			}
		} finally {
			reader.releaseLock();
		}
	};
	const incoming = session.incomingBidirectionalStreams.getReader();
	try {
		// Register all accepts before sending. A snapshot of currently active
		// readers could otherwise succeed before the final stream arrived.
		const result = await Promise.all(
			Array.from({ length: count }, async () => {
				const next = await readWithTimeout(incoming, SETTLE_MS, "accept");
				if (next.done) throw new Error("incoming streams ended early");
				return readOne(next.value.readable);
			}),
		);
		expect(delayed, "shared pacer must actually delay").toBeGreaterThan(0);
		const volume = result.reduce((sum, t) => sum + t.bytes, 0);
		expect(
			performance.now() - start,
			"shared pacer must actually delay",
		).toBeGreaterThanOrEqual((volume / rate) * 1000 - 5);
		return result;
	} finally {
		incoming.releaseLock();
	}
}

function streamSender(client: Client): Send {
	let nextTag = 1;
	return (shapes, until) =>
		Promise.all(
			shapes.map(async (sizes) => {
				const tag = nextTag++;
				const stream = await withTimeout(
					client.createBidirectionalStream(),
					WAIT_MS,
					"open",
				);
				const writer = stream.writable.getWriter();
				writer.closed.catch(() => {});
				let bytes = 0;
				let writes = 0;
				for (const size of sizes) {
					if (until !== undefined && performance.now() > until) break;
					await withTimeout(
						writer.write(new Uint8Array(size).fill(tag)),
						SETTLE_MS,
						"write",
					);
					bytes += size;
					writes++;
				}
				await withTimeout(writer.close(), SETTLE_MS, "close");
				return { tag, bytes, writes };
			}),
		);
}

async function paced(
	engine: Engine,
	rate: number,
	count: number,
	body: (send: Send) => Promise<Transfer[]>,
	limits: { client?: Limits; server?: Limits } = {},
): Promise<Outcome> {
	const pair = await startPair(
		engine,
		limits.client ?? CLIENT,
		limits.server ?? SERVER,
	);
	try {
		const [received, sent] = await Promise.all([
			pacedReader(pair.session, rate, count),
			body(streamSender(pair.client)),
		]);
		const byTag = (a: Transfer, b: Transfer) => a.tag - b.tag;
		return { sent: sent.sort(byTag), received: received.sort(byTag) };
	} finally {
		await pair.close();
	}
}

const times = (n: number, size: number) => new Array<number>(n).fill(size);

type Case = {
	name: string;
	count: number;
	writes: number;
	suppliers?: number;
	run(engine: Engine): Promise<Outcome>;
};

const each = (streams: number, sizes: number[]) =>
	new Array<number[]>(streams).fill(sizes);

const CASES: Case[] = [
	{
		count: 16,
		writes: 1,
		name: "16 streams write one 128 KiB write each",
		run: (engine) =>
			paced(engine, RATE, 16, (send) => send(each(16, [128 * KiB]))),
	},
	{
		count: 16,
		writes: 8,
		name: "16 streams write the same bytes as eight 16 KiB writes each",
		run: (engine) =>
			paced(engine, RATE, 16, (send) => send(each(16, times(8, 16 * KiB)))),
	},
	{
		count: 12,
		writes: 1,
		suppliers: 8,
		name: "4 parked 128 KiB writes complete while 8 streams keep writing 16 KiB",
		run: (engine) =>
			paced(engine, RATE, 12, async (send) => {
				const until = performance.now() + 2500;
				const [supply, parked] = await Promise.all([
					send(each(8, times(1000, 16 * KiB)), until),
					sleep(300).then(() => send(each(4, [128 * KiB]))),
				]);
				return [...supply, ...parked];
			}),
	},
	{
		count: 1,
		writes: 2,
		name: "a lone writer's two back-to-back 128 KiB writes at 64 KiB/s",
		run: (engine) =>
			paced(engine, 64 * KiB, 1, (send) => send([times(2, 128 * KiB)])),
	},
	{
		count: 16,
		writes: 2,
		name: "16 streams write two back-to-back 128 KiB writes each",
		run: (engine) =>
			paced(engine, RATE, 16, (send) => send(each(16, times(2, 128 * KiB)))),
	},
	{
		count: 16,
		writes: 1,
		name: "a paced receiver stops none of 16 inbound streams",
		run: (engine) =>
			paced(engine, RATE, 16, (send) => send(each(16, [128 * KiB])), {
				client: { ...CLIENT, backpressureTimeoutMs: SETTLE_MS },
			}),
	},
];

const ENGINES: Engine[] = ["native", "wasm"];

describe.skipIf(!wasmAvailable)(
	"concurrent stream writes complete under a paced reader",
	() => {
		for (const c of CASES) {
			for (const engine of ENGINES) {
				const name = `${engine}: ${c.name}`;
				const fn = async () => {
					const { sent, received } = await c.run(engine);
					expect(
						sent.map((t) => t.tag),
						"stream tags unique and complete",
					).toEqual(Array.from({ length: c.count }, (_, i) => i + 1));
					for (const item of sent) {
						if (item.tag <= (c.suppliers ?? 0)) {
							expect(item.writes).toBeGreaterThan(0);
							expect(item.bytes).toBe((item.writes ?? 0) * 16384);
						} else {
							expect(item.writes).toBe(c.writes);
							expect(
								item.bytes,
								"every stream must receive one 128 KiB write or its scheduled equivalent",
							).toBe(c.writes === 2 ? 262144 : 131072);
						}
					}
					expect(received).toEqual(
						sent.map(({ tag, bytes }) => ({ tag, bytes })),
					);
				};
				test(name, fn, 30_000);
			}
		}
	},
);

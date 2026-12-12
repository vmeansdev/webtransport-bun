/**
 * Concurrent stream writes on one session complete while the peer keeps
 * reading: the scaled copy of the gated fairness run
 * (tools/bench/stream-fairness.ts) for the default suite. Small byte caps and
 * a short backpressureTimeoutMs stand in for a slow path; the server reads
 * every stream through one shared pacer (an aggregate read rate), so the
 * reader is slow but never stalls, and no wall-clock throttle sits on the
 * path. Each case asserts completion only: no write fails and no stream is
 * stopped.
 *
 * Cases the current code is known to fail are test.todo, named with the
 * phase of the native send-admission series expected to turn them green.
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
			for (const c of cleanups.reverse()) {
				await withTimeout(Promise.resolve(c()), WAIT_MS, "cleanup").catch(
					() => {},
				);
			}
		},
	};
}

/** The server reads every incoming stream, all of them through one pacer of
 * `rate` bytes/s, and records any read that fails. */
function pacedReader(session: ServerSession, rate: number) {
	const errors: (string | null)[] = [];
	const readers: Promise<void>[] = [];
	let free = 0;
	let open = true;
	const readOne = async (readable: ReadableStream<Uint8Array>) => {
		const reader = readable.getReader();
		try {
			while (open) {
				const chunk = await readWithTimeout(reader, SETTLE_MS, "paced read");
				if (chunk.done) return;
				const now = performance.now();
				free = Math.max(free, now) + (chunk.value.length / rate) * 1000;
				if (free - now >= 1) await sleep(free - now);
			}
		} catch (error) {
			if (open) errors.push((error as { code?: string }).code ?? null);
		}
	};
	const incoming = session.incomingBidirectionalStreams.getReader();
	const accepting = (async () => {
		while (open) {
			const next = await readWithTimeout(incoming, SETTLE_MS, "accept").catch(
				() => ({ done: true as const, value: undefined }),
			);
			if (next.done) return;
			readers.push(readOne(next.value.readable));
		}
	})();
	return {
		errors,
		/** Every stream accepted so far read to its end or its error. */
		drained: () =>
			withTimeout(Promise.all(readers), SETTLE_MS, "readers drained"),
		async stop() {
			open = false;
			await incoming.cancel().catch(() => {});
			await withTimeout(accepting, WAIT_MS, "accept loop");
		},
	};
}

/** Each stream writes its sizes back to back; the codes of failed writes. */
async function writeStreams(
	client: Client,
	shapes: number[][],
	until?: number,
): Promise<(string | null)[]> {
	const failed: (string | null)[] = [];
	await Promise.all(
		shapes.map(async (sizes) => {
			const stream = await client.createBidirectionalStream();
			const writer = stream.writable.getWriter();
			writer.closed.catch(() => {});
			for (let i = 0; i < sizes.length; i++) {
				if (until !== undefined && performance.now() > until) break;
				try {
					await withTimeout(
						writer.write(new Uint8Array(sizes[i] ?? 0)),
						SETTLE_MS,
						"write",
					);
				} catch (error) {
					failed.push((error as { code?: string }).code ?? null);
					return;
				}
			}
			await withTimeout(writer.close(), SETTLE_MS, "close").catch(() => {});
		}),
	);
	return failed;
}

type Outcome = {
	failedWrites: (string | null)[];
	readErrors: (string | null)[];
};

async function paced(
	engine: Engine,
	rate: number,
	body: (client: Client) => Promise<(string | null)[]>,
	limits: { client?: Limits; server?: Limits } = {},
): Promise<Outcome> {
	const pair = await startPair(
		engine,
		limits.client ?? CLIENT,
		limits.server ?? SERVER,
	);
	const reader = pacedReader(pair.session, rate);
	try {
		const failedWrites = await body(pair.client);
		await reader.drained();
		return { failedWrites, readErrors: [...reader.errors] };
	} finally {
		await reader.stop();
		await pair.close();
	}
}

const times = (n: number, size: number) => new Array<number>(n).fill(size);

type Case = {
	name: string;
	run(engine: Engine): Promise<Outcome>;
	/** Known red on this engine today: the phase expected to fix it. */
	todo?: Partial<Record<Engine, string>>;
};

const each = (streams: number, sizes: number[]) =>
	new Array<number[]>(streams).fill(sizes);

const CASES: Case[] = [
	{
		name: "16 streams write one 128 KiB write each",
		run: (engine) =>
			paced(engine, RATE, (client) =>
				writeStreams(client, each(16, [128 * KiB])),
			),
		todo: {
			native: "PR 1b, phases 1.6 and 1.7: ordered admission in 16 KiB pieces",
		},
	},
	{
		name: "16 streams write the same bytes as eight 16 KiB writes each",
		run: (engine) =>
			paced(engine, RATE, (client) =>
				writeStreams(client, each(16, times(8, 16 * KiB))),
			),
		todo: { native: "PR 1b, phase 1.6: parked writes admitted in order" },
	},
	{
		name: "4 parked 128 KiB writes complete while 8 streams keep writing 16 KiB",
		run: (engine) =>
			paced(engine, RATE, async (client) => {
				const until = performance.now() + 2500;
				const supply = writeStreams(
					client,
					each(8, times(1000, 16 * KiB)),
					until,
				);
				await sleep(300);
				const parked = await writeStreams(client, each(4, [128 * KiB]));
				return [...parked, ...(await supply)];
			}),
		todo: { native: "PR 1b, phase 1.6: a parked write keeps its place" },
	},
	{
		name: "a lone writer's two back-to-back 128 KiB writes at 64 KiB/s",
		run: (engine) =>
			paced(engine, 64 * KiB, (client) =>
				writeStreams(client, [times(2, 128 * KiB)]),
			),
		todo: {
			native: "PR 1a, phase 1.4 and PR 1b, phase 1.7: progressive release",
		},
	},
	{
		name: "16 streams write two back-to-back 128 KiB writes each",
		run: (engine) =>
			paced(engine, RATE, (client) =>
				writeStreams(client, each(16, times(2, 128 * KiB))),
			),
		todo: {
			native: "PR 1a, phase 1.4 and PR 1b, phase 1.7: progressive release",
		},
	},
	{
		name: "a paced receiver stops none of 16 inbound streams",
		run: (engine) =>
			paced(
				engine,
				RATE,
				(client) => writeStreams(client, each(16, [128 * KiB])),
				{ client: { ...CLIENT, backpressureTimeoutMs: SETTLE_MS } },
			),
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
					expect(await c.run(engine)).toEqual({
						failedWrites: [],
						readErrors: [],
					});
				};
				const why = c.todo?.[engine];
				if (why) test.todo(`${name} [${why}]`, fn, 30_000);
				else test(name, fn, 30_000);
			}
		}
	},
);

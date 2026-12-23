/**
 * Rig for test/cross-engine/stream-write-failure*.test.ts: a `/portable`
 * server and a client of either engine on loopback UDP, each side with its own
 * `backpressureTimeoutMs`, so one side's writes time out while the other side
 * never gives up on the stream it does not read. The client is exposed both as
 * its W3C facade and as the session under it (native `connect()` session or
 * `WasmSession`), whose `metricsSnapshot()` counts the client's streams.
 */

import { connect, WebTransport } from "../../src/index.js";
import { createServer } from "../../src/portable.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { readWithTimeout, waitFor, withTimeout } from "./harness.js";
import type { Engine, Loose } from "./session-end-writers.js";
import { loadWasmModule, wasmAvailable } from "./wasm-availability.js";

export const WAIT_MS = 5000;
/** The side that must not time out on its own. */
const PATIENT_MS = 30_000;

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

export type Pair = {
	/** The client's W3C facade. */
	client: Loose;
	/** The session under the facade: native `connect()`'s or a `WasmSession`. */
	clientRoot: Loose;
	/** The server's W3C session. */
	session: Loose;
};

/**
 * Connect a client of engine `clientEngine` to a server of `serverEngine`,
 * giving `writer`'s side a `backpressureTimeoutMs` of `writeTimeoutMs`.
 */
export async function startPair(
	serverEngine: Engine,
	clientEngine: Engine,
	writer: "client" | "server",
	writeTimeoutMs: number,
	cleanups: (() => unknown)[],
): Promise<Pair> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const limitsOf = (side: "client" | "server") => ({
		backpressureTimeoutMs: side === writer ? writeTimeoutMs : PATIENT_MS,
	});
	const sessions: Loose[] = [];
	const udp =
		serverEngine === "wasm" ? await BunUdpTransport.bind("127.0.0.1", 0) : null;
	const srv: Loose = await createServer({
		host: "127.0.0.1",
		port: udp ? (udp.localPort as number) : 0,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: (s: Loose) => void sessions.push(s),
		limits: limitsOf("server"),
		...(udp
			? { backend: "wasm", wasmModule: wasm, wasmBind: async () => udp }
			: { backend: "native" }),
	});
	cleanups.push(() => srv.close());
	const port = srv.address.port as number;

	let clientRoot: Loose;
	let client: Loose;
	if (clientEngine === "native") {
		clientRoot = await withTimeout(
			connect(`https://127.0.0.1:${port}`, {
				serverCertificateHashes: [
					{
						algorithm: "sha-256",
						value: Buffer.from(cert.hashBase64, "base64"),
					},
				],
				limits: limitsOf("client"),
			}),
			WAIT_MS,
			"native connect",
		);
		client = new WebTransport(clientRoot);
	} else {
		const clientUdp = await BunUdpTransport.bind("127.0.0.1", 0);
		cleanups.push(() => clientUdp.close?.());
		const { session, manager } = await withTimeout(
			connectWasm(
				wasm,
				clientUdp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${port}`,
				{ certHashBase64: cert.hashBase64, limits: limitsOf("client") },
			),
			WAIT_MS,
			"wasm connect",
		);
		cleanups.push(() => manager.close());
		clientRoot = session;
		client = new WasmWebTransport(session);
	}
	cleanups.push(() => client.close());
	await withTimeout(client.ready, WAIT_MS, "client ready");
	await waitFor(
		() => sessions.length,
		(n) => n > 0,
		WAIT_MS,
		5,
		"session",
	);
	return { client, clientRoot, session: sessions[0] };
}

export async function runCleanups(cleanups: (() => unknown)[]): Promise<void> {
	for (const fn of cleanups.reverse()) {
		try {
			await withTimeout(Promise.resolve(fn()), WAIT_MS, "cleanup");
		} catch {}
	}
}

/** The first incoming stream of `kind`, as the W3C surface hands it over. */
export async function acceptFirst(
	owner: Loose,
	kind: "bidi" | "uni",
): Promise<Loose> {
	const incoming =
		kind === "bidi"
			? owner.incomingBidirectionalStreams
			: owner.incomingUnidirectionalStreams;
	const reader = incoming.getReader();
	const { value } = await readWithTimeout(reader, WAIT_MS, `accept ${kind}`);
	reader.releaseLock();
	return value;
}

/** What a write, read or open settled with, bounded by `ms`. */
export function outcome(p: Promise<unknown>, ms = WAIT_MS): Promise<Loose> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	return Promise.race([
		p.then(
			(value) => ({ value }),
			(error: Loose) => ({ error }),
		),
		new Promise((resolve) => {
			timer = setTimeout(() => resolve({ pending: true }), ms);
		}),
	]).finally(() => clearTimeout(timer));
}

/** A failure as the expectations spell it. */
export const failure = (o: Loose) =>
	o?.error
		? { code: o.error.code ?? o.error.name, sec: o.error.streamErrorCode }
		: o?.pending
			? "pending"
			: "resolved";

/**
 * Read `readable` until it fails or ends, each read bounded: the bytes that
 * arrived first and how it ended.
 */
export async function drain(
	readable: ReadableStream<Uint8Array>,
): Promise<{ bytes: number; end: Loose }> {
	const reader = readable.getReader();
	let bytes = 0;
	for (;;) {
		let read: Loose;
		try {
			read = await readWithTimeout(reader, WAIT_MS, "peer read");
		} catch (error) {
			return { bytes, end: failure({ error }) };
		}
		if (read.done) return { bytes, end: "done" };
		bytes += read.value.byteLength;
	}
}

/** `streamsActive` of one side once it reaches `n`, or its last value. */
export async function activeStreams(
	metrics: () => { streamsActive: number },
	n: number,
): Promise<number> {
	try {
		return await waitFor(
			() => metrics().streamsActive,
			(v) => v === n,
			WAIT_MS,
			10,
		);
	} catch {
		return metrics().streamsActive;
	}
}

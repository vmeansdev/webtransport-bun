/**
 * Rig for test/cross-engine/blocked-write-session-end-*-server.test.ts (cases
 * in blocked-write-cases.ts): servers and clients of either engine, and
 * writers on every stream kind that a test fills until a write stays blocked
 * on flow control.
 */
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { connect, createServer, WebTransport } from "../../src/index.js";
import { createServer as createPortableServer } from "../../src/portable.js";
import { createServer as createWasmServer } from "../../src/wasm/server/wasm-create-server.js";
import { nextWithTimeout, readWithTimeout, withTimeout } from "./harness.js";
import { loadWasmModule, wasmAvailable } from "./wasm-availability.js";

export type Engine = "native" | "wasm";
export type ClientApi = "w3c" | "node";
export type Ending =
	| "client close"
	| "session close"
	| "server close"
	| "peer vanishes";
export type Writer = {
	name: string;
	write(bytes: Uint8Array): Promise<unknown>;
	closed?: Promise<unknown>;
};
// Streams, sessions and errors from both engines' surfaces, checked by shape.
// biome-ignore lint/suspicious/noExplicitAny: one shape check spans eight surface types
export type Loose = any;

export const WAIT_MS = 5000;
const CHUNK = 256 * 1024;
const PENDING_MS = 1000;
// The receive side must not give up on the unread stream before the session ends.
const limits = { backpressureTimeoutMs: 30_000 };
const vanishLimits = {
	...limits,
	idleTimeoutMs: 2000,
	handshakeTimeoutMs: 2000,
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

const sleep = (ms: number) =>
	new Promise<"pending">((r) => setTimeout(() => r("pending"), ms));

export function writerOf(name: string, stream: Loose): Writer {
	const web =
		typeof stream.getWriter === "function"
			? stream
			: typeof stream.writable?.getWriter === "function"
				? stream.writable
				: null;
	if (web) {
		const w = web.getWriter();
		w.closed.catch(() => {});
		return { name, write: (b) => w.write(b), closed: w.closed };
	}
	stream.on("error", () => {});
	// A write on a destroyed Node stream calls back with ERR_STREAM_DESTROYED;
	// the cause is the stream's `errored` (docs/SPEC.md).
	const failure = (err: Loose) =>
		err?.code === "ERR_STREAM_DESTROYED" ? stream.errored : err;
	return {
		name,
		write: (b) =>
			new Promise((resolve, reject) =>
				stream.write(b, (err?: Error | null) =>
					err ? reject(failure(err)) : resolve(undefined),
				),
			),
	};
}

/**
 * Write until one write stays pending, and return that write boxed so the
 * caller's await does not wait for it.
 */
export async function block(w: Writer): Promise<{ pending: Promise<unknown> }> {
	for (let i = 0; i < 400; i++) {
		const p = w.write(new Uint8Array(CHUNK));
		p.catch(() => {});
		if (
			(await Promise.race([p.then(() => "written"), sleep(PENDING_MS)])) ===
			"pending"
		)
			return { pending: p };
	}
	throw new Error(`${w.name}: never blocked`);
}

export function settle(p: Promise<unknown>, ms: number): Promise<unknown> {
	return Promise.race([
		p.then(
			() => ({ resolved: true }),
			(e: unknown) => e,
		),
		sleep(ms).then(() => ({ pending: true })),
	]);
}

/** With `portable`, the server is `/portable`'s, whose sessions are W3C on both engines. */
export async function startServer(
	engine: Engine,
	cleanups: (() => unknown)[],
	idle: boolean,
	portable = false,
) {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const sessions: Loose[] = [];
	const onSession = (s: Loose) => void sessions.push(s);
	const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
	const lim = idle ? vanishLimits : limits;
	if (portable) {
		const udp =
			engine === "wasm" ? await BunUdpTransport.bind("127.0.0.1", 0) : null;
		const srv: Loose = await createPortableServer({
			host: "127.0.0.1",
			port: udp ? (udp.localPort as number) : 0,
			tls,
			onSession,
			limits: { backpressureTimeoutMs: lim.backpressureTimeoutMs },
			...(udp
				? { backend: "wasm", wasmModule: wasm, wasmBind: async () => udp }
				: { backend: "native" }),
		});
		cleanups.push(() => srv.close());
		return {
			srv,
			sessions,
			port: srv.address.port as number,
			vanish: () => udp?.close?.(),
		};
	}
	if (engine === "native") {
		const srv = createServer({
			host: "127.0.0.1",
			port: 0,
			tls,
			onSession,
			limits: lim,
		});
		cleanups.push(() => srv.close());
		return { srv, sessions, port: srv.address.port, vanish: () => {} };
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	const port = udp.localPort as number;
	const srv = await createWasmServer({
		host: "127.0.0.1",
		port,
		tls,
		wasm,
		bind: async () => udp,
		onSession,
		limits: lim,
	});
	cleanups.push(() => srv.close());
	return { srv, sessions, port, vanish: () => udp.close?.() };
}

export async function openClient(
	engine: Engine,
	api: ClientApi,
	port: number,
	cleanups: (() => unknown)[],
	idle: boolean,
) {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const lim = idle ? vanishLimits : limits;
	const url = `https://127.0.0.1:${port}`;
	const hashes = [
		{
			algorithm: "sha-256" as const,
			value: Buffer.from(cert.hashBase64, "base64"),
		},
	];
	if (engine === "native" && api === "node") {
		const s = await withTimeout(
			connect(url, { serverCertificateHashes: hashes, limits: lim }),
			WAIT_MS,
			"connect",
		);
		cleanups.push(() => s.close());
		return {
			wt: s as Loose,
			close: () => s.close({ code: 7, reason: "bye" }),
			vanish: () => {},
		};
	}
	if (engine === "native") {
		const wt = new WebTransport(url, {
			serverCertificateHashes: hashes,
			limits: lim,
		} as Loose);
		cleanups.push(() => wt.close());
		await withTimeout(wt.ready, WAIT_MS, "native ready");
		return {
			wt: wt as Loose,
			close: () => wt.close({ closeCode: 7, reason: "bye" }),
			vanish: () => {},
		};
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	cleanups.push(() => udp.close?.());
	const { session, manager } = await withTimeout(
		connectWasm(wasm, udp, "localhost", "127.0.0.1:0", `127.0.0.1:${port}`, {
			certHashBase64: cert.hashBase64,
			limits: lim,
		}),
		WAIT_MS,
		"wasm connect",
	);
	cleanups.push(() => manager.close());
	const wt = new WasmWebTransport(session);
	await withTimeout(wt.ready, WAIT_MS, "wasm ready");
	return {
		wt: wt as Loose,
		close: () => wt.close({ closeCode: 7, reason: "bye" }),
		vanish: () => udp.close?.(),
	};
}

/** The first stream from a W3C incoming readable or a Node incoming iterable. */
async function firstIncoming(owner: Loose, kind: "Bi" | "Uni") {
	const src = owner[`incoming${kind}directionalStreams`];
	const incoming = typeof src === "function" ? src.call(owner) : src;
	const what = `accept ${kind}`;
	if (typeof incoming.getReader !== "function")
		return (
			await nextWithTimeout(incoming[Symbol.asyncIterator](), WAIT_MS, what)
		).value;
	const reader = incoming.getReader();
	const { value } = await readWithTimeout(reader, WAIT_MS, what);
	reader.releaseLock();
	return value;
}

/**
 * One writer per stream kind and side. Each stream is opened with one byte
 * and accepted by its peer, which then never reads it. The accepted streams
 * are returned too: the test must hold them, or the collector releases them
 * and native stops their senders.
 */
export async function openWriters(
	wt: Loose,
	api: ClientApi,
	session: Loose,
): Promise<{ writers: Writer[]; accepted: Loose[] }> {
	const open = (what: string, p: Promise<Loose>) =>
		withTimeout(p, WAIT_MS, what);
	const clientBidi = await open("client bidi", wt.createBidirectionalStream());
	const clientUni = await open("client uni", wt.createUnidirectionalStream());
	const serverBidi = await open(
		"server bidi",
		session.createBidirectionalStream(),
	);
	const serverUni = await open(
		"server uni",
		session.createUnidirectionalStream(),
	);
	const opened = [
		writerOf(`client ${api} bidi`, clientBidi),
		writerOf(`client ${api} uni`, clientUni),
		writerOf("server-opened bidi", serverBidi),
		writerOf("server-opened uni", serverUni),
	];
	for (const w of opened)
		await withTimeout(w.write(Uint8Array.of(1)), WAIT_MS, `${w.name} opens`);
	const accepted = await open(
		"accept",
		Promise.all([
			firstIncoming(session, "Bi"),
			firstIncoming(session, "Uni"),
			firstIncoming(wt, "Bi"),
			firstIncoming(wt, "Uni"),
		]),
	);
	const writers = [
		...opened,
		writerOf("server-accepted bidi", accepted[0]),
		writerOf(`client-accepted ${api} bidi`, accepted[2]),
	];
	return { writers, accepted };
}

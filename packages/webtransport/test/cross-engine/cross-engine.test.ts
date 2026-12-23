/**
 * Cross-engine conformance: each case runs with all four client × server
 * engine pairs over real loopback UDP and compares what the CLIENT observes.
 * The four results must be equal, except where docs/PARITY_MATRIX.md records
 * a divergence; such a case names the row and pins each pair's value.
 *
 * The `engine-parity-*.test.ts` files compare same-engine pairs; this file is
 * the systematic counterpart for mixed pairs.
 */
import { afterAll, describe, expect, test } from "bun:test";
import {
	createServer as createNativeRootServer,
	WebTransport,
	WebTransportError,
} from "../../src/index.js";
import {
	createServer,
	type PortableCreateServerOptions,
	type PortableServerSession,
} from "../../src/portable.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { createServer as createWasmRootServer } from "../../src/wasm/server/wasm-create-server.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import {
	nextWithTimeout,
	readWithTimeout,
	sleep,
	withTimeout,
} from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

type Engine = "native" | "wasm";
type Pair = { client: Engine; server: Engine };
type ClientTransport = WebTransport | WasmWebTransport;

const PAIRS: Pair[] = [
	{ client: "native", server: "native" },
	{ client: "native", server: "wasm" },
	{ client: "wasm", server: "native" },
	{ client: "wasm", server: "wasm" },
];
const label = (p: Pair) => `${p.client} client → ${p.server} server`;

const WAIT_MS = 5000;
const wasm = wasmAvailable ? await loadWasmModule() : null;
// One P-256 certificate, valid for 14 days, that both engines serve and both
// clients pin by hash.
const cert = wasm
	? (JSON.parse(
			wasm.wt_generate_cert(
				"localhost",
				14,
				Math.floor(Date.now() / 1000) - 60,
			),
		) as { certPem: string; keyPem: string; hashBase64: string })
	: null;

type ServerOptions = Partial<
	Omit<PortableCreateServerOptions, "backend" | "onSession" | "tls">
> & {
	/** Build each engine's root server with these limits instead (`/portable` takes no `maxSessions`). */
	rootLimits?: {
		maxSessions?: number;
		idleTimeoutMs?: number;
		handshakeTimeoutMs?: number;
	};
	/** Build each engine's root server with these rate limits (`/portable` takes none). */
	rootRateLimits?: { handshakesPerSec: number; handshakesBurst: number };
};
type ClientLimits = { idleTimeoutMs?: number; handshakeTimeoutMs?: number };

type Rig = {
	/** The next session the server accepted, bounded. */
	session(): Promise<PortableServerSession>;
	/** A client of `engine` whose `ready` settled (it throws if it rejected). */
	open(limits?: ClientLimits): Promise<ClientTransport>;
	/** Same, through a UDP path `cut()` silences in both directions. */
	openCuttable(
		limits: ClientLimits,
	): Promise<{ client: ClientTransport; cut(): void }>;
	/** Close the server (`server.close()`), bounded. */
	closeServer(): Promise<void>;
};

const cleanups: (() => unknown)[] = [];
afterAll(async () => {
	for (const fn of cleanups.reverse()) await fn();
});

/** A loopback UDP forwarder for one client that drops everything once cut. */
async function cutProxy(targetPort: number) {
	let cut = false;
	let peer: { port: number; address: string } | null = null;
	const back = await Bun.udpSocket({
		socket: {
			data(_socket, data) {
				if (!cut && peer) front.send(data, peer.port, peer.address);
			},
		},
	});
	const front = await Bun.udpSocket({
		hostname: "127.0.0.1",
		port: 0,
		socket: {
			data(_socket, data, port, address) {
				peer = { port, address };
				if (!cut) back.send(data, targetPort, "127.0.0.1");
			},
		},
	});
	return {
		port: front.port,
		cut() {
			cut = true;
		},
		close() {
			front.close();
			back.close();
		},
	};
}

async function withPair<T>(
	pair: Pair,
	opts: ServerOptions,
	fn: (rig: Rig) => Promise<T>,
): Promise<T> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const local: (() => unknown)[] = [];
	const accepted: PortableServerSession[] = [];
	const waiters: ((s: PortableServerSession) => void)[] = [];
	const onSession = (s: PortableServerSession) => {
		const waiter = waiters.shift();
		if (waiter) waiter(s);
		else accepted.push(s);
	};
	const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
	const { rootLimits, rootRateLimits, ...portableOpts } = opts;
	const server =
		rootLimits || rootRateLimits
			? pair.server === "native"
				? await (async () => {
						const root = createNativeRootServer({
							host: "127.0.0.1",
							port: 0,
							tls,
							limits: rootLimits,
							rateLimits: rootRateLimits,
							onSession: () => {},
						});
						return { address: root.address, close: () => root.close() };
					})()
				: await (async () => {
						const udp = await BunUdpTransport.bind("127.0.0.1", 0);
						const root = await createWasmRootServer({
							host: "127.0.0.1",
							port: udp.localPort as number,
							tls,
							limits: rootLimits,
							rateLimits: rootRateLimits,
							wasm,
							bind: async () => udp,
							onSession: () => {},
						});
						return {
							address: { port: udp.localPort as number },
							close: () => root.close(),
						};
					})()
			: pair.server === "native"
				? await createServer({
						host: "127.0.0.1",
						port: 0,
						...portableOpts,
						backend: "native",
						tls,
						onSession,
					})
				: await (async () => {
						const udp = await BunUdpTransport.bind("127.0.0.1", 0);
						return createServer({
							host: "127.0.0.1",
							port: udp.localPort as number,
							...portableOpts,
							backend: "wasm",
							tls,
							wasmModule: wasm,
							wasmBind: async () => udp,
							onSession,
						});
					})();
	let serverClosed = false;
	const closeServer = async () => {
		if (serverClosed) return;
		serverClosed = true;
		await withTimeout(server.close(), WAIT_MS, "server close");
	};
	const connectTo = async (port: number, limits?: ClientLimits) => {
		if (pair.client === "native") {
			const wt = new WebTransport(`https://127.0.0.1:${port}`, {
				serverCertificateHashes: [
					{
						algorithm: "sha-256",
						value: Buffer.from(cert.hashBase64, "base64"),
					},
				],
				...(limits ? { limits } : {}),
			});
			local.push(() => wt.close());
			await withTimeout(wt.ready, WAIT_MS, "native client ready");
			return wt;
		}
		const udp = await BunUdpTransport.bind("127.0.0.1", 0);
		local.push(() => udp.close?.());
		const { session, manager } = await withTimeout(
			connectWasm(wasm, udp, "localhost", "127.0.0.1:0", `127.0.0.1:${port}`, {
				certHashBase64: cert.hashBase64,
				limits,
			}),
			WAIT_MS,
			"wasm client connect",
		);
		local.push(() => manager.close());
		const wt = new WasmWebTransport(session);
		await withTimeout(wt.ready, WAIT_MS, "wasm client ready");
		return wt;
	};
	const rig: Rig = {
		session() {
			const ready = accepted.shift();
			const next = ready
				? Promise.resolve(ready)
				: new Promise<PortableServerSession>((r) => waiters.push(r));
			return withTimeout(next, WAIT_MS, "server session");
		},
		open: (limits) => connectTo(server.address.port, limits),
		async openCuttable(limits) {
			const proxy = await cutProxy(server.address.port);
			local.push(() => proxy.close());
			return { client: await connectTo(proxy.port, limits), cut: proxy.cut };
		},
		closeServer,
	};
	try {
		return await fn(rig);
	} finally {
		const failures: unknown[] = [];
		for (const c of [...local.reverse(), closeServer]) {
			try {
				await withTimeout(Promise.resolve(c()), WAIT_MS, "pair cleanup");
			} catch (error) {
				failures.push(error);
			}
		}
		if (failures.length)
			throw new AggregateError(failures, "pair cleanup failed");
	}
}

type ErrorShape = {
	code: string | null;
	source: unknown;
	streamErrorCode: unknown;
};

async function outcome(
	fn: () => Promise<unknown>,
): Promise<{ ok: unknown } | { error: ErrorShape }> {
	try {
		const value = await fn();
		return { ok: value === undefined ? "undefined" : value };
	} catch (error) {
		expect(
			error,
			"cross-engine operation must reject with WebTransportError",
		).toBeInstanceOf(WebTransportError);
		const e = error as {
			code?: unknown;
			source?: unknown;
			streamErrorCode?: unknown;
		};
		return {
			error: {
				code: typeof e.code === "string" ? e.code : null,
				source: e.source ?? null,
				streamErrorCode: e.streamErrorCode,
			},
		};
	}
}

/** The client's `closed`, bounded, as `{ closeCode, reason }` or the error. */
function closedOutcome(client: ClientTransport) {
	return outcome(async () => {
		const info = await withTimeout(client.closed, WAIT_MS, "client closed");
		return { closeCode: info.closeCode, reason: info.reason };
	});
}

/** A bidi stream the client opened, accepted by the server, a byte each way. */
async function streamPair(rig: Rig) {
	const client = await rig.open();
	const session = await rig.session();
	const stream = await client.createBidirectionalStream();
	const writer = stream.writable.getWriter();
	await withTimeout(writer.write(Uint8Array.of(1)), WAIT_MS, "client write");
	const accepted = await readWithTimeout(
		session.incomingBidirectionalStreams.getReader(),
		WAIT_MS,
		"accept",
	);
	if (accepted.done) throw new Error("no incoming stream");
	const serverReader = accepted.value.readable.getReader();
	expect(
		await readWithTimeout(serverReader, WAIT_MS, "server read"),
		"server received setup byte",
	).toMatchObject({ done: false, value: Uint8Array.of(1) });
	const serverWriter = accepted.value.writable.getWriter();
	await withTimeout(serverWriter.write(Uint8Array.of(2)), WAIT_MS, "write");
	const reader = stream.readable.getReader();
	expect(
		await readWithTimeout(reader, WAIT_MS, "client read"),
		"client received setup byte",
	).toMatchObject({ done: false, value: Uint8Array.of(2) });
	return {
		client,
		session,
		reader,
		writer,
		server: { reader: serverReader, writer: serverWriter },
	};
}

/** Write until a write fails (bounded). */
async function writeUntilRefused(
	writer: WritableStreamDefaultWriter<Uint8Array>,
) {
	return outcome(async () => {
		for (let i = 0; i < 100; i++) {
			await withTimeout(writer.write(Uint8Array.of(i)), WAIT_MS, "write");
			await sleep(20);
		}
		return "never refused";
	});
}

type CrossCase = {
	name: string;
	run(pair: Pair): Promise<unknown>;
	/** What every pair's client observes. */
	expected?: unknown;
	/**
	 * A documented divergence: the PARITY_MATRIX row that records it and the
	 * value each server engine produces.
	 */
	documented?: {
		row: string;
		byServer?: Record<Engine, unknown>;
		byPair?: Record<string, unknown>;
	};
};

const SESSION_CLOSED = {
	error: { code: "E_SESSION_CLOSED", source: "session", streamErrorCode: null },
};
const STOP_SENDING_0 = {
	error: { code: "E_STOP_SENDING", source: "stream", streamErrorCode: 0 },
};

const cases: CrossCase[] = [
	{
		name: "a connect beyond maxSessions fails with E_LIMIT_EXCEEDED",
		expected: { error: "E_LIMIT_EXCEEDED", first: "open" },
		run: (pair) =>
			withPair(pair, { rootLimits: { maxSessions: 1 } }, async (rig) => {
				const first = await rig.open();
				const second = await outcome(() => rig.open());
				const firstClosed = await Promise.race([
					first.closed.then(() => "closed"),
					sleep(200).then(() => "open"),
				]);
				return {
					error: "error" in second ? second.error.code : "connected",
					first: firstClosed,
				};
			}),
	},
	{
		name: "a connect over the server's handshake rate fails with E_RATE_LIMITED",
		expected: { error: "E_RATE_LIMITED", first: "open" },
		run: (pair) =>
			withPair(
				pair,
				{ rootRateLimits: { handshakesPerSec: 1, handshakesBurst: 1 } },
				async (rig) => {
					const first = await rig.open();
					const second = await outcome(() => rig.open());
					const firstClosed = await Promise.race([
						first.closed.then(() => "closed"),
						sleep(200).then(() => "open"),
					]);
					return {
						error: "error" in second ? second.error.code : "connected",
						first: firstClosed,
					};
				},
			),
	},
	{
		name: "a stream over the server's stream cap is refused with E_STOP_SENDING code 0",
		expected: {
			error: { code: "E_STOP_SENDING", source: "stream", streamErrorCode: 0 },
		},
		run: (pair) =>
			withPair(
				pair,
				{ limits: { maxStreamsPerSessionBidi: 2 } },
				async (rig) => {
					const client = await rig.open();
					const session = await rig.session();
					// Keep both owners reachable until the refusal has been observed.
					const held = [
						await session.createBidirectionalStream(),
						await session.createBidirectionalStream(),
					];
					expect(session.metricsSnapshot().streamsActive).toBe(held.length);
					const stream = await client.createBidirectionalStream();
					const refused = await writeUntilRefused(stream.writable.getWriter());
					expect(held.every((s) => !s.writable.locked)).toBe(true);
					expect(session.metricsSnapshot().streamsActive).toBe(held.length);
					return refused;
				},
			),
	},
	{
		name: "a server reset with code 42 fails the client's read with E_STREAM_RESET 42",
		expected: {
			error: { code: "E_STREAM_RESET", source: "stream", streamErrorCode: 42 },
		},
		run: (pair) =>
			withPair(pair, {}, async (rig) => {
				const { reader, server } = await streamPair(rig);
				await withTimeout(server.writer.abort(42), WAIT_MS, "abort");
				return outcome(() => readWithTimeout(reader, WAIT_MS, "read"));
			}),
	},
	{
		name: "a server stop-sending with code 41 fails the client's write with E_STOP_SENDING 41",
		expected: {
			error: { code: "E_STOP_SENDING", source: "stream", streamErrorCode: 41 },
		},
		run: (pair) =>
			withPair(pair, {}, async (rig) => {
				const { writer, server } = await streamPair(rig);
				await withTimeout(server.reader.cancel(41), WAIT_MS, "cancel");
				return writeUntilRefused(writer);
			}),
	},
	{
		name: "a server close with code 2^32-1 and a 1024-byte reason reaches the client intact",
		expected: {
			ok: { closeCode: 0xffff_ffff, reason: "r".repeat(1024) },
		},
		run: (pair) =>
			withPair(pair, {}, async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				session.close({ code: 0xffff_ffff, reason: "r".repeat(1024) });
				return closedOutcome(client);
			}),
	},
	{
		name: "a client close with code 2^32-1 and a 1024-byte reason reaches the server intact",
		expected: { code: 0xffff_ffff, reason: "c".repeat(1024) },
		run: (pair) =>
			withPair(pair, {}, async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				client.close({ closeCode: 0xffff_ffff, reason: "c".repeat(1024) });
				const info = await withTimeout(session.closed, WAIT_MS, "closed");
				return { code: info.code, reason: info.reason };
			}),
	},
	{
		name: "an idle timeout closes the client with 3990 E_SESSION_IDLE_TIMEOUT",
		expected: {
			ok: { closeCode: 3990, reason: "E_SESSION_IDLE_TIMEOUT" },
		},
		run: (pair) =>
			// The client's 1 s idle timeout is the connection's: QUIC takes the
			// smaller of the two ends'.
			withPair(pair, {}, async (rig) => {
				const { client, cut } = await rig.openCuttable({
					idleTimeoutMs: 1000,
					handshakeTimeoutMs: 500,
				});
				await rig.session();
				cut();
				return closedOutcome(client);
			}),
	},
	{
		name: "a server's idle timeout closes a healthy but quiet session with 3990 E_SESSION_IDLE_TIMEOUT",
		expected: {
			ok: { closeCode: 3990, reason: "E_SESSION_IDLE_TIMEOUT" },
		},
		run: (pair) =>
			// The path stays up and the client keeps its default 60 s idle
			// timeout; its keep-alives (every 20 s native, 3 s wasm) are too slow
			// for the server's 1.5 s, and a server sends none of its own.
			withPair(
				pair,
				{ rootLimits: { idleTimeoutMs: 1500, handshakeTimeoutMs: 1000 } },
				async (rig) => closedOutcome(await rig.open()),
			),
	},
	{
		name: "a client open beyond the server's stream cap: refused at open only where the server grants WebTransport stream credit and the client honours it",
		documented: {
			row: 'docs/PARITY_MATRIX.md, "WebTransport stream credit (`WT_MAX_STREAMS`)"',
			byPair: {
				"native client → native server": {
					open: "opened",
					write: STOP_SENDING_0,
				},
				"native client → wasm server": {
					open: "opened",
					write: STOP_SENDING_0,
				},
				"wasm client → native server": {
					open: "opened",
					write: STOP_SENDING_0,
				},
				"wasm client → wasm server": { open: "E_LIMIT_EXCEEDED" },
			},
		},
		run: (pair) =>
			withPair(
				pair,
				{ limits: { maxStreamsPerSessionBidi: 1 } },
				async (rig) => {
					const first = await streamPair(rig);
					const second = await outcome(() =>
						withTimeout(
							first.client.createBidirectionalStream(),
							WAIT_MS,
							"second open",
						),
					);
					try {
						if ("error" in second) return { open: second.error.code };
						const stream = second.ok as {
							writable: WritableStream<Uint8Array>;
						};
						return {
							open: "opened",
							write: await writeUntilRefused(stream.writable.getWriter()),
						};
					} finally {
						first.writer.releaseLock();
						first.server.writer.releaseLock();
					}
				},
			),
	},
	{
		name: "server.close() closes the client's session",
		documented: {
			row: 'docs/PARITY_MATRIX.md, "Close code/reason on `server.close()`"',
			byServer: {
				native: { ok: { closeCode: 3993, reason: "E_SERVER_CLOSING" } },
				wasm: { ok: { closeCode: 0, reason: "endpoint closed" } },
			},
		},
		run: (pair) =>
			withPair(pair, {}, async (rig) => {
				const client = await rig.open();
				await rig.session();
				const closed = closedOutcome(client);
				await rig.closeServer();
				return closed;
			}),
	},
	{
		name: "after the server closes the session, the client's read and write fail with E_SESSION_CLOSED",
		expected: { read: SESSION_CLOSED, write: SESSION_CLOSED },
		run: (pair) =>
			withPair(pair, {}, async (rig) => {
				const { client, session, reader, writer } = await streamPair(rig);
				const read = outcome(() => readWithTimeout(reader, WAIT_MS, "read"));
				session.close({ code: 7 });
				await withTimeout(client.closed, WAIT_MS, "client closed");
				return {
					read: await read,
					write: await outcome(() =>
						withTimeout(writer.write(Uint8Array.of(3)), WAIT_MS, "write"),
					),
				};
			}),
	},
	{
		name: "with no read pending when the server closes the session, every later client write and read fails with E_SESSION_CLOSED",
		expected: {
			write: SESSION_CLOSED,
			writeAgain: SESSION_CLOSED,
			read: SESSION_CLOSED,
			uniWrite: SESSION_CLOSED,
			uniWriteAgain: SESSION_CLOSED,
		},
		run: (pair) =>
			withPair(pair, {}, async (rig) => {
				const { client, session, reader, writer } = await streamPair(rig);
				const uni = (await client.createUnidirectionalStream()).getWriter();
				await withTimeout(uni.write(Uint8Array.of(1)), WAIT_MS, "uni write");
				session.close({ code: 7 });
				await withTimeout(client.closed, WAIT_MS, "client closed");
				await sleep(150);
				const write = (w: WritableStreamDefaultWriter<Uint8Array>) =>
					outcome(() =>
						withTimeout(w.write(Uint8Array.of(3)), WAIT_MS, "write"),
					);
				return {
					write: await write(writer),
					writeAgain: await write(writer),
					read: await outcome(() => readWithTimeout(reader, WAIT_MS, "read")),
					uniWrite: await write(uni),
					uniWriteAgain: await write(uni),
				};
			}),
	},
	...[true, false].map(
		(fin): CrossCase => ({
			name: `bytes the server sent${fin ? " with a FIN" : ""} before closing the session and the client had not read are discarded`,
			expected: { bytes: 0, end: SESSION_CLOSED },
			run: (pair) =>
				withPair(pair, {}, async (rig) => {
					const client = await rig.open();
					const session = await rig.session();
					const stream = await session.createBidirectionalStream();
					const writer = stream.writable.getWriter();
					await writer.write(new Uint8Array(5000).fill(9));
					if (fin) await withTimeout(writer.close(), WAIT_MS, "close");
					const accepted = await readWithTimeout(
						client.incomingBidirectionalStreams.getReader(),
						WAIT_MS,
						"accept",
					);
					if (accepted.done) throw new Error("no incoming stream");
					await sleep(200);
					session.close({ code: 3 });
					await withTimeout(client.closed, WAIT_MS, "client closed");
					const reader = accepted.value.readable.getReader();
					let bytes = 0;
					const end = await outcome(async () => {
						for (;;) {
							const r = await readWithTimeout(reader, WAIT_MS, "read");
							if (r.done) return "FIN";
							bytes += r.value.byteLength;
						}
					});
					return { bytes, end };
				}),
		}),
	),
	...[false, true].map(
		(dropFirst): CrossCase => ({
			name:
				"datagrams echo, the empty one and one of the largest size both sides allow" +
				(dropFirst ? " after the first echo is lost" : ""),
			expected: { echoed: ["0", "max"] },
			run: (pair) =>
				withPair(pair, {}, async (rig) => {
					const client = await rig.open();
					const session = await rig.session();
					const incoming = session.incomingDatagrams()[Symbol.asyncIterator]();
					const max = client.datagrams.maxDatagramSize;
					const reader = client.datagrams.readable.getReader();
					const writer = client.datagrams.writable.getWriter();
					const echoed: string[] = [];
					let emptyResent = false;
					const echo = async () => {
						for (let i = 0; i < 40; i++) {
							const next = await nextWithTimeout(
								incoming,
								WAIT_MS,
								"server echo",
							);
							if (next.done) return;
							if (dropFirst && i === 0) continue;
							await withTimeout(
								session.sendDatagram(next.value),
								WAIT_MS,
								"server echo send",
							);
						}
					};
					const exchange = async () => {
						try {
							for (const size of [0, max]) {
								// A per-attempt readWithTimeout would cancel the reader on the
								// first loss. Keep one bounded read alive across resends.
								const read = () =>
									readWithTimeout(reader, WAIT_MS, "client echo");
								let pending: ReturnType<typeof read> | undefined;
								for (let attempt = 0; attempt < 10; attempt++) {
									if (attempt > 0 && size === 0) emptyResent = true;
									await withTimeout(
										writer.write(new Uint8Array(size).fill(7)),
										WAIT_MS,
										"send datagram",
									);
									pending ??= read();
									const got = await Promise.race([
										pending,
										sleep(300).then(() => null),
									]);
									if (got === null) continue;
									pending = undefined;
									if (got.done) throw new Error("echo reader ended early");
									// A retransmitted empty echo can arrive after moving to max.
									if (emptyResent && size > 0 && got.value.length === 0)
										continue;
									expect(
										got.value,
										"datagram echo must preserve every byte",
									).toEqual(new Uint8Array(size).fill(7));
									echoed.push(size === 0 ? "0" : "max");
									break;
								}
								if (pending) {
									throw new Error("datagram echo retry limit reached");
								}
							}
						} finally {
							client.close();
							writer.releaseLock();
							reader.releaseLock();
						}
					};
					const [sent, received] = await Promise.allSettled([
						echo(),
						exchange(),
					]);
					if (sent.status === "rejected") throw sent.reason;
					if (received.status === "rejected") throw received.reason;
					if (dropFirst)
						expect(
							emptyResent,
							"loss control must cause a retransmission",
						).toBe(true);
					return {
						echoed,
						maxIsPositive: Number.isSafeInteger(max) && max > 0,
					};
				}),
		}),
	),
];

describe.skipIf(!wasmAvailable)("cross-engine pairs (client-observed)", () => {
	for (const c of cases) {
		test(c.name, async () => {
			const results: Record<string, unknown> = {};
			for (const pair of PAIRS) results[label(pair)] = await c.run(pair);
			expect(
				Object.keys(results).sort(),
				"all four distinct client/server pairs",
			).toEqual([
				"native client → native server",
				"native client → wasm server",
				"wasm client → native server",
				"wasm client → wasm server",
			]);
			const want: Record<string, unknown> = {};
			for (const pair of PAIRS) {
				want[label(pair)] = c.documented
					? (c.documented.byPair?.[label(pair)] ??
						c.documented.byServer?.[pair.server])
					: c.expected;
			}
			if (c.name.startsWith("datagrams")) {
				for (const key of Object.keys(results)) {
					expect(results[key]).toMatchObject({ maxIsPositive: true });
					const { maxIsPositive: _, ...rest } = results[key] as Record<
						string,
						unknown
					>;
					results[key] = rest;
				}
			}
			expect(results).toStrictEqual(want);
		}, 60_000);
	}
});

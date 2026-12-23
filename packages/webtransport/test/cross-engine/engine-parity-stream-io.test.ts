/**
 * Engine parity: stream reads and writes (BYOB, read-ahead, concurrent and
 * slow readers, parked writes, peer RESET_STREAM / STOP_SENDING) on both
 * engines, asserting equal normalised results, plus a native end against a
 * wasm peer (rig: test/helpers/engine-parity-rig.ts).
 */
import { describe, expect, test } from "bun:test";
import { WebTransport, WebTransportError } from "../../src/index.js";
import {
	createServer,
	type PortableServer,
	type PortableServerSession,
} from "../../src/portable.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import {
	acceptNext,
	type ByobReader,
	type ClientTransport,
	type Engine,
	idlePair,
	type Outcome,
	openWritten,
	outcome,
	type ParityCase,
	type Rig,
	readBytes,
	type Side,
	streamOutcome,
	WAIT_MS,
	wasmModule,
	withRig,
	writeOutcome,
	writeUntilRefused,
} from "../helpers/engine-parity-rig.js";
import { readWithTimeout, sleep, withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

/**
 * A bidi stream open on both sides with a byte exchanged each way, as seen
 * from `side`: its reader and writer, and the other side's.
 */
async function openStreamPair(rig: Rig, side: Side) {
	const client = await rig.open();
	const session = await rig.session();
	const clientStream = await client.createBidirectionalStream();
	const clientWriter = clientStream.writable.getWriter();
	await clientWriter.write(Uint8Array.of(1));
	const accepted = await readWithTimeout(
		session.incomingBidirectionalStreams.getReader(),
		WAIT_MS,
		"accept",
	);
	if (accepted.done) throw new Error("no incoming stream");
	const serverReader = accepted.value.readable.getReader();
	expect(
		await readBytes(serverReader, 1),
		"server must see first setup marker",
	).toEqual([1]);
	const serverWriter = accepted.value.writable.getWriter();
	await serverWriter.write(Uint8Array.of(2));
	const clientReader = clientStream.readable.getReader();
	expect(
		await readBytes(clientReader, 1),
		"client must see reply marker",
	).toEqual([2]);
	const ends = {
		server: { reader: serverReader, writer: serverWriter },
		client: { reader: clientReader, writer: clientWriter },
	};
	return {
		local: ends[side],
		peer: ends[side === "server" ? "client" : "server"],
	};
}

/** The peer stops our sending half with code 41: how two writes end. */
async function writesAfterPeerStopSending(engine: Engine, side: Side) {
	return withRig(engine, {}, async (rig) => {
		const { local, peer } = await openStreamPair(rig, side);
		await withTimeout(peer.reader.cancel(41), WAIT_MS, "peer cancel");
		return writeUntilRefused(local.writer);
	});
}

/** The peer stops our sending half with code 41: our readable still delivers. */
async function readAfterPeerStopSending(engine: Engine, side: Side) {
	return withRig(engine, {}, async (rig) => {
		const { local, peer } = await openStreamPair(rig, side);
		await withTimeout(peer.reader.cancel(41), WAIT_MS, "peer cancel");
		const refused = (await writeUntilRefused(local.writer)).first;
		await peer.writer.write(Uint8Array.of(5));
		return { refused, read: await readBytes(local.reader, 1) };
	});
}

/** The peer resets its sending half with code 42: our read, then two writes. */
async function writesAfterPeerReset(engine: Engine, side: Side) {
	return withRig(engine, {}, async (rig) => {
		const { local, peer } = await openStreamPair(rig, side);
		await withTimeout(peer.writer.abort(42), WAIT_MS, "peer abort");
		const read = await streamOutcome(() =>
			readWithTimeout(local.reader, WAIT_MS, "read after reset"),
		);
		const write = await writeOutcome(local.writer);
		const writeAgain = await writeOutcome(local.writer);
		await withTimeout(local.writer.close(), WAIT_MS, "post-reset writer FIN");
		expect(
			await readBytes(peer.reader, 3),
			"post-reset writes through FIN",
		).toEqual([3, 3]);
		return { read, write, writeAgain };
	});
}

function peerStreamControlCases(): ParityCase[] {
	const out: ParityCase[] = [];
	for (const side of ["server", "client"] as const) {
		out.push(
			{
				name: `the peer stops sending with code 41: the ${side}'s write fails with E_STOP_SENDING 41, and so does the next`,
				expected: {
					first: {
						error: {
							code: "E_STOP_SENDING",
							source: "stream",
							streamErrorCode: 41,
						},
					},
					again: {
						error: {
							code: "E_STOP_SENDING",
							source: "stream",
							streamErrorCode: 41,
						},
					},
				},
				run: (engine) => writesAfterPeerStopSending(engine, side),
			},
			{
				name: `the peer stops sending with code 41: the ${side}'s readable still delivers after the refused write`,
				expected: {
					refused: {
						error: {
							code: "E_STOP_SENDING",
							source: "stream",
							streamErrorCode: 41,
						},
					},
					read: [5],
				},
				run: (engine) => readAfterPeerStopSending(engine, side),
			},
			{
				name: `the peer resets with code 42: the ${side}'s read fails with E_STREAM_RESET 42 and its writable stays usable`,
				expected: {
					read: {
						error: {
							code: "E_STREAM_RESET",
							source: "stream",
							streamErrorCode: 42,
						},
					},
					write: { ok: "undefined" },
					writeAgain: { ok: "undefined" },
				},
				run: (engine) => writesAfterPeerReset(engine, side),
			},
		);
	}
	return out;
}

/** One BYOB read into a fresh `size`-byte view: its bytes, or "done". */
async function byobRead(reader: ByobReader, size: number) {
	const r = await readWithTimeout(
		reader as unknown as Parameters<
			typeof readWithTimeout<Uint8Array, [Uint8Array]>
		>[0],
		WAIT_MS,
		"byob read",
		new Uint8Array(size),
	);
	return r.done ? "done" : Array.from(r.value ?? []);
}

/**
 * BYOB reads on a stream `sender` opened (bidi from the server, uni from the
 * client): an exact-size read, a short read of what is buffered, reads across
 * a later chunk to the FIN; then on a second stream a BYOB reader's cancel
 * with code 41, read back from the sender's next write.
 */
async function byobReads(engine: Engine, sender: Side) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			sender === "server" ? [session, client] : [client, session];
		const open = async () => {
			if (sender === "server") {
				return (await from.createBidirectionalStream()).writable.getWriter();
			}
			return (await from.createUnidirectionalStream()).getWriter();
		};
		const incoming = (
			sender === "server"
				? to.incomingBidirectionalStreams
				: to.incomingUnidirectionalStreams
		) as ReadableStream<unknown>;
		const accepts = incoming.getReader();
		const accept = async () => {
			const next = await readWithTimeout(accepts, WAIT_MS, "accept");
			if (next.done) throw new Error("no incoming stream");
			const readable = (
				sender === "server"
					? (next.value as { readable: ReadableStream<Uint8Array> }).readable
					: next.value
			) as ReadableStream<Uint8Array>;
			return (
				readable as unknown as {
					getReader(o: { mode: "byob" }): ByobReader;
				}
			).getReader({ mode: "byob" });
		};
		const bytes = (from: number, to: number) =>
			Uint8Array.from({ length: to - from + 1 }, (_, i) => from + i);

		const writer = await open();
		await writer.write(bytes(1, 10));
		const reader = await accept();
		const exact = await byobRead(reader, 4);
		await sleep(50);
		const short = await byobRead(reader, 100);
		await writer.write(bytes(11, 20));
		await writer.close();
		const across: unknown[] = [];
		for (let i = 0; i < 4; i++) {
			const r = await byobRead(reader, 8);
			across.push(r);
			if (r === "done") break;
		}

		const stopped = await open();
		await stopped.write(Uint8Array.of(1));
		const cancelled = await accept();
		await withTimeout(cancelled.cancel(41), WAIT_MS, "byob cancel");
		const afterCancel = await (async () => {
			for (let i = 0; i < 100; i++) {
				const w = await streamOutcome(() =>
					withTimeout(stopped.write(Uint8Array.of(2)), WAIT_MS, "write"),
				);
				if ("error" in w) return w;
				await sleep(20);
			}
			return "never refused";
		})();
		return { exact, short, across, afterCancel };
	});
}

/**
 * The peer writes a chunk, `reader` reads it, the peer writes a second chunk
 * the readable reads ahead into its queue, then `closer` closes the session:
 * the queued chunk is discarded and the next read fails with
 * E_SESSION_CLOSED (docs/SPEC.md, "Read-ahead").
 */
async function readAheadDiscardedAtSessionEnd(
	engine: Engine,
	reader: Side,
	closer: "reader" | "writer",
) {
	return withRig(engine, {}, async (rig) => {
		const raw = await rig.openRoot();
		const client =
			engine === "native"
				? new WebTransport(raw as never)
				: new WasmWebTransport(raw as never);
		await withTimeout(client.ready, WAIT_MS, "read ahead client ready");
		const session = await rig.session();
		const [from, to] =
			reader === "server" ? [client, session] : [session, client];
		const writer = (await from.createUnidirectionalStream()).getWriter();
		await writer.write(new Uint8Array(1000).fill(1));
		const next = await readWithTimeout(
			(to.incomingUnidirectionalStreams as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (next.done) throw new Error("no incoming stream");
		const r = (next.value as ReadableStream<Uint8Array>).getReader();
		const first = await readBytes(r, 1000);
		expect(first, "validate first read payload").toEqual(Array(1000).fill(1));
		const reads: unknown[] = [first.length];
		await writer.write(new Uint8Array(1000).fill(2));
		const observer =
			reader === "server"
				? session
				: (raw as unknown as { metricsSnapshot(): { queuedBytes: number } });
		const deadline = performance.now() + 2000;
		while (
			observer.metricsSnapshot().queuedBytes !== 1000 &&
			performance.now() < deadline
		)
			await sleep(10);
		expect(
			observer.metricsSnapshot().queuedBytes,
			"second chunk must be queued before session close",
		).toBe(1000);
		const closing = closer === "reader" ? to : from;
		if (closing === client) client.close({ closeCode: 4011, reason: "client" });
		else session.close({ code: 4012, reason: "server" });
		const serverFirst =
			reader === "server" ? closer === "reader" : closer === "writer";
		const info = await withTimeout(session.closed, WAIT_MS, "session closed");
		expect(
			info,
			"reader and writer close cases must use distinct causes",
		).toMatchObject(
			serverFirst
				? { code: 4012, reason: "server" }
				: { code: 4011, reason: "client" },
		);
		await withTimeout(client.closed, WAIT_MS, "client closed");
		const failure = await readWithTimeout(r, WAIT_MS, "read after end").then(
			() => null,
			(e) => e,
		);
		expect(failure).toBeInstanceOf(WebTransportError);
		reads.push(failure.code);
		const ended = await withTimeout(
			writer.closed.then(
				() => null,
				(error) => error,
			),
			WAIT_MS,
			"writer closure",
		);
		expect(ended).toBeInstanceOf(WebTransportError);
		expect(ended.code).toBe("E_SESSION_CLOSED");
		expect(writer.desiredSize).toBeNull();
		return reads;
	});
}

/**
 * A client reads one chunk with a waiting read, then the server writes a
 * second the readable reads ahead into its queue: that chunk is charged to
 * the client's stream budget and shows in its session's `queuedBytes`
 * (docs/METRICS.md).
 */
async function clientReadAheadCharged(engine: Engine) {
	const pair = await idlePair(engine, {}, {});
	try {
		const { reader } = await openWritten(pair.client, 1);
		const server = await acceptNext(pair.incoming);
		const writer = server.writable.getWriter();
		const waiting = readBytes(reader, 1000);
		await withTimeout(
			writer.write(new Uint8Array(1000).fill(1)),
			WAIT_MS,
			"first write",
		);
		const initial = await waiting;
		expect(initial).toEqual(Array(1000).fill(1));
		const first = initial.length;
		await withTimeout(
			writer.write(new Uint8Array(1000).fill(2)),
			WAIT_MS,
			"second write",
		);
		const queued = () =>
			(pair.raw.metricsSnapshot() as { queuedBytes: number }).queuedBytes;
		const deadline = performance.now() + 2000;
		while (queued() < 1000 && performance.now() < deadline) await sleep(10);
		expect(queued(), "exact read-ahead charge").toBe(1000);
		return { first, readAhead: "charged" };
	} finally {
		await pair.close();
	}
}

/**
 * `count` reads issued at once on a uni stream `reader` accepted, then one
 * single-byte chunk written per read, each only after the previous read
 * settled: every read gets its own chunk, in order. Bun pulls a byte stream
 * once for several waiting reads, so a source that enqueues only from pull
 * served the first read and parked every later chunk.
 */
async function concurrentReads(
	engine: Engine,
	reader: Side,
	mode: "default" | "byob",
	count: number,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			reader === "server" ? [client, session] : [session, client];
		const writer = (await from.createUnidirectionalStream()).getWriter();
		await writer.write(Uint8Array.of(0));
		const next = await readWithTimeout(
			(to.incomingUnidirectionalStreams as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (next.done) throw new Error("no incoming stream");
		const readable = next.value as ReadableStream<Uint8Array>;
		const read: () => Promise<{ done: boolean; value?: Uint8Array }> =
			mode === "byob"
				? (() => {
						const r = (
							readable as unknown as {
								getReader(o: { mode: "byob" }): ByobReader;
							}
						).getReader({ mode: "byob" });
						expect(r).toBeInstanceOf(ReadableStreamBYOBReader);
						return () =>
							readWithTimeout(
								r as unknown as Parameters<
									typeof readWithTimeout<Uint8Array, [Uint8Array]>
								>[0],
								WAIT_MS,
								"byob read",
								new Uint8Array(8),
							);
					})()
				: (() => {
						expect(mode, "use BYOB reader when requested").toBe("default");
						const r = readable.getReader();
						return () => readWithTimeout(r, WAIT_MS, "read");
					})();
		const first = await withTimeout(read(), WAIT_MS, "first read");
		const reads = Array.from({ length: count }, () => read());
		const results: unknown[] = [Array.from(first.value ?? [])];
		for (let i = 0; i < count; i++) {
			await writer.write(Uint8Array.of(i + 1));
			results.push(
				await outcome(async () => {
					const r = await withTimeout(
						reads[i] as Promise<{ value?: Uint8Array }>,
						2000,
						`read ${i + 1}`,
					);
					return Array.from(r.value ?? []);
				}),
			);
		}
		return results;
	});
}

/**
 * The peer writes `size` bytes on a uni stream in 64 KiB chunks while
 * `reader` pauses after every chunk it reads, so data arrives while no read
 * waits and resuming the stream hands over data the transport buffered:
 * every byte arrives, then FIN, and every write resolves.
 */
async function slowReaderGetsEverything(
	engine: Engine,
	reader: Side,
	size: number,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			reader === "server" ? [client, session] : [session, client];
		const writer = (await from.createUnidirectionalStream()).getWriter();
		const chunk = new Uint8Array(64 * 1024).fill(7);
		const written = outcome(async () => {
			for (let sent = 0; sent < size; sent += chunk.length) {
				await withTimeout(writer.write(chunk), WAIT_MS, "write");
			}
			await withTimeout(writer.close(), WAIT_MS, "close");
		});
		const next = await readWithTimeout(
			(to.incomingUnidirectionalStreams as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (next.done) throw new Error("no incoming stream");
		const r = (next.value as ReadableStream<Uint8Array>).getReader();
		let intact = true;
		const read = await outcome(async () => {
			let bytes = 0;
			for (let reads = 0; reads <= size; reads++) {
				const x = await readWithTimeout(r, WAIT_MS, `read at ${bytes}`);
				if (x.done) return bytes;
				intact &&= x.value.every((byte) => byte === 7);
				bytes += x.value.length;
				await sleep(3);
			}
			throw new Error("more reads than bytes");
		});
		expect(intact, "preserve all slow-reader bytes").toBe(true);
		return { read, written: await written };
	});
}

/**
 * The client opens `count` bidi streams and makes one write of `size` bytes
 * on each before the server accepts any, then closes it: every write and
 * close resolves and the server reads every byte of every stream and its
 * clean end. A write larger than the stream's send window parks until the
 * peer grants credit; with two parked writers the wasm client woke each from
 * the other's retry, a microtask loop that starved the event loop until
 * `backpressureTimeoutMs`. Each stream is closed, as every stream must be
 * (docs/SPEC.md, "Every stream must be finished").
 */
async function parkedWritesComplete(
	engine: Engine,
	count: number,
	size: number,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const writes: Promise<Outcome>[] = [];
		for (let i = 0; i < count; i++) {
			const writer = (
				await client.createBidirectionalStream()
			).writable.getWriter();
			writes.push(
				outcome(async () => {
					await withTimeout(
						writer.write(new Uint8Array(size).fill(i + 1)),
						WAIT_MS,
						"write",
					);
					await withTimeout(writer.close(), WAIT_MS, "close");
				}),
			);
		}
		const incoming = (
			session.incomingBidirectionalStreams as ReadableStream<{
				readable: ReadableStream<Uint8Array>;
			}>
		).getReader();
		const reads: Promise<Outcome>[] = [];
		const tags: number[] = [];
		let intact = true;
		for (let i = 0; i < count; i++) {
			const next = await readWithTimeout(incoming, WAIT_MS, "accept");
			if (next.done) throw new Error("no incoming stream");
			const r = next.value.readable.getReader();
			reads.push(
				outcome(async () => {
					let bytes = 0;
					let tag: number | undefined;
					while (bytes <= size) {
						const x = await readWithTimeout(r, WAIT_MS, `read at ${bytes}`);
						if (x.done) {
							if (tag !== undefined) tags.push(tag);
							return bytes;
						}
						if (!x.value.length) throw new Error("empty parked read");
						tag ??= x.value[0];
						intact &&= x.value.every((byte) => byte === tag);
						bytes += x.value.length;
					}
				}),
			);
		}
		const result = {
			writes: await Promise.all(writes),
			reads: await Promise.all(reads),
		};
		expect(
			{ intact, tags: tags.sort() },
			"both large stream payloads must be intact",
		).toEqual({ intact: true, tags: [1, 2] });
		return result;
	});
}

/**
 * A wasm peer resets its sending half with code 42 (RESET_STREAM alone) on a
 * stream to a native end on `side`: the native read, two writes after it, and
 * the first byte the wasm peer then receives.
 */
async function nativeAfterWasmPeerReset(side: Side) {
	const wasm = wasmModule;
	if (!wasm) throw new Error("wasm pkg unavailable");
	const cert = JSON.parse(
		wasm.wt_generate_cert("localhost", 14, Math.floor(Date.now() / 1000) - 60),
	) as { certPem: string; keyPem: string; hashBase64: string };
	const cleanup: (() => unknown)[] = [];
	let accepted: (s: PortableServerSession) => void = () => {};
	const nextSession = new Promise<PortableServerSession>((r) => {
		accepted = r;
	});
	try {
		let client: ClientTransport;
		if (side === "server") {
			const server = await createServer({
				backend: "native",
				host: "127.0.0.1",
				port: 0,
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				onSession: accepted,
			});
			cleanup.push(() => withTimeout(server.close(), WAIT_MS, "server close"));
			const udp = await BunUdpTransport.connect(
				"127.0.0.1",
				server.address.port,
			);
			cleanup.push(() => udp.close());
			const { session, manager } = await withTimeout(
				connectWasm(
					wasm,
					udp,
					"localhost",
					"127.0.0.1:0",
					`127.0.0.1:${server.address.port}`,
					{ certHashBase64: cert.hashBase64 },
				),
				WAIT_MS,
				"wasm client connect",
			);
			cleanup.push(() => manager.close());
			client = new WasmWebTransport(session);
		} else {
			const udp = await BunUdpTransport.bind("127.0.0.1", 0);
			const port = udp.localPort as number;
			const server = await createServer({
				backend: "wasm",
				host: "127.0.0.1",
				port,
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				wasmModule: wasm,
				wasmBind: async () => udp,
				onSession: accepted,
			});
			cleanup.push(() => withTimeout(server.close(), WAIT_MS, "server close"));
			client = new WebTransport(`https://127.0.0.1:${port}`, {
				serverCertificateHashes: [
					{
						algorithm: "sha-256",
						value: Buffer.from(cert.hashBase64, "base64"),
					},
				],
			});
			cleanup.push(() => client.close());
		}
		await withTimeout(client.ready, WAIT_MS, "client ready");
		const session = await withTimeout(nextSession, WAIT_MS, "server session");
		const pair = await openStreamPair(
			{
				engine: side === "server" ? "native" : "wasm",
				server: null as unknown as PortableServer,
				session: async () => session,
				open: async () => client,
				openCuttable: () => Promise.reject(new Error("unused")),
				wrapSession: () => Promise.reject(new Error("unused")),
				openRoot: () => Promise.reject(new Error("unused")),
				close: async () => {},
			},
			side,
		);
		await withTimeout(pair.peer.writer.abort(42), WAIT_MS, "peer abort");
		const read = await streamOutcome(() =>
			readWithTimeout(pair.local.reader, WAIT_MS, "read after reset"),
		);
		const write = await writeOutcome(pair.local.writer);
		await sleep(100);
		const writeAgain = await writeOutcome(pair.local.writer);
		await withTimeout(
			pair.local.writer.close(),
			WAIT_MS,
			"finish post-reset writes",
		);
		const peerRead = await streamOutcome(async () => {
			return readBytes(pair.peer.reader, 3);
		});
		expect(peerRead, "peer must receive both post-reset writes").toEqual({
			ok: [3, 3],
		});
		return { read, write, writeAgain, peerRead };
	} finally {
		for (const fn of cleanup.reverse()) await fn();
	}
}

const cases: ParityCase[] = [
	...(["server", "client"] as const).map(
		(sender): ParityCase => ({
			name: `BYOB readers on a stream the ${sender} opened: exact, short and cross-chunk reads, and a cancel with code 41`,
			expected: {
				exact: [1, 2, 3, 4],
				short: [5, 6, 7, 8, 9, 10],
				across: [[11, 12, 13, 14, 15, 16, 17, 18], [19, 20], "done"],
				afterCancel: {
					error: {
						code: "E_STOP_SENDING",
						source: "stream",
						streamErrorCode: 41,
					},
				},
			},
			run: (engine) => byobReads(engine, sender),
		}),
	),
	...(["server", "client"] as const).flatMap((reader) =>
		(["reader", "writer"] as const).map(
			(closer): ParityCase => ({
				name: `a chunk a ${reader} read ahead is discarded when the ${closer} closes the session`,
				expected: [1000, "E_SESSION_CLOSED"],
				run: (engine) => readAheadDiscardedAtSessionEnd(engine, reader, closer),
			}),
		),
	),
	{
		name: "a chunk a client read ahead shows in its session's queuedBytes",
		expected: { first: 1000, readAhead: "charged" },
		run: clientReadAheadCharged,
	},
	...[262_144, 1_000_000].map(
		(size): ParityCase => ({
			name: `two client streams each with one ${size}-byte write made before the server accepts complete`,
			expected: {
				writes: [{ ok: "undefined" }, { ok: "undefined" }],
				reads: [{ ok: size }, { ok: size }],
			},
			run: (engine) => parkedWritesComplete(engine, 2, size),
		}),
	),
	...(["server", "client"] as const).flatMap((reader) =>
		(["default", "byob"] as const).flatMap((mode) =>
			[2, 5].map(
				(count): ParityCase => ({
					name: `${count} concurrent ${mode} reads on a stream the ${reader} accepted each get their own chunk, in order`,
					expected: [
						[0],
						...Array.from({ length: count }, (_, i) => ({ ok: [i + 1] })),
					],
					run: (engine) => concurrentReads(engine, reader, mode, count),
				}),
			),
		),
	),
	...(["server", "client"] as const).map(
		(reader): ParityCase => ({
			name: `a ${reader} that pauses after every read still gets every byte of a 1 MiB uni stream, then FIN`,
			expected: { read: { ok: 1024 * 1024 }, written: { ok: "undefined" } },
			run: (engine) => slowReaderGetsEverything(engine, reader, 1024 * 1024),
		}),
	),
	...peerStreamControlCases(),
];

/**
 * Across engines: a reset from a wasm peer ends only the native end's
 * readable, and what the native end writes afterwards reaches the peer.
 */
describe.skipIf(!wasmAvailable)("native end with a wasm peer", () => {
	for (const side of ["server", "client"] as const) {
		test(`a peer RESET_STREAM fails the native ${side}'s read with the peer's code and leaves its writable usable`, async () => {
			expect(await nativeAfterWasmPeerReset(side)).toStrictEqual({
				read: {
					error: {
						code: "E_STREAM_RESET",
						source: "stream",
						streamErrorCode: 42,
					},
				},
				write: { ok: "undefined" },
				writeAgain: { ok: "undefined" },
				peerRead: { ok: [3, 3] },
			});
		}, 30_000);
	}
});

describe.skipIf(!wasmAvailable)("engine parity (native vs wasm)", () => {
	for (const c of cases) {
		test(c.name, async () => {
			const native = await c.run("native");
			const wasm = await c.run("wasm");
			expect(wasm).toStrictEqual(native);
			if ("expected" in c) expect(native).toStrictEqual(c.expected);
		}, 30_000);
	}
});

/**
 * Worker for the promise teardown tests. Each side leaves one native class's
 * promise operations in flight and reports which of its methods still have a
 * promise pending, so the parent terminates it with them unsettled:
 * `server` and `client` hold a session's datagram, accept and drain
 * operations; `client-streams` a client session's stream opens and accepts
 * and its connection-closed wait; `read-group` read groups' `next()`; `tls` a
 * server's TLS rotations; `streams` the stream handles' reads, writes and
 * finish waits. Runs under Bun and under Node's worker_threads.
 */
import { parentPort, workerData } from "node:worker_threads";
import type { ClientSession, ServerSession } from "../../src/index.js";
import { connect, createServer } from "../../src/index.js";
import { getNativeOrThrow } from "../../src/native/addon.js";
import {
	openReadSinkOnNativeHandle,
	type SinkCapableNativeHandle,
} from "../../src/sink/sink.js";
import { nextWithTimeout, readWithTimeout, withTimeout } from "./harness.js";

type Side =
	| "server"
	| "client"
	| "client-streams"
	| "read-group"
	| "tls"
	| "streams";
const { side, port } = workerData as { side: Side; port?: number };
const parent = parentPort;
if (!parent) throw new Error("not a worker");
const post = (message: unknown) => parent.postMessage(message);

const pending = new Map<string, number>();
let lastHandle: unknown;
/** Counts each pending promise of `handle`'s methods under `prefix` + the
 * method's name. */
function countPromises(
	handle:
		| "SessionHandle"
		| "ClientSessionHandle"
		| "StreamReadGroup"
		| "ServerHandle"
		| "ClientBidiStreamHandle"
		| "ClientUniSendHandle"
		| "ClientUniRecvHandle",
	prefix = "",
) {
	const native = getNativeOrThrow() as unknown as Record<
		typeof handle,
		{ prototype: Record<string, unknown> }
	>;
	const proto = native[handle].prototype;
	for (const name of Object.getOwnPropertyNames(proto)) {
		const original = Object.getOwnPropertyDescriptor(proto, name)?.value;
		if (name === "constructor" || typeof original !== "function") continue;
		const key = `${prefix}${name}`;
		proto[name] = function (this: unknown, ...args: unknown[]) {
			lastHandle = this;
			const result = original.apply(this, args);
			if (result instanceof Promise) {
				pending.set(key, (pending.get(key) ?? 0) + 1);
				const done = () => {
					const left = (pending.get(key) ?? 1) - 1;
					if (left) pending.set(key, left);
					else pending.delete(key);
				};
				result.then(done, done);
			}
			return result;
		};
	}
}

/** Internal on the server session; the facade keeps it off the type. */
type Discards = { discardIncomingDatagram(ms: number): Promise<unknown> };
const quiet = () => {};
const datagram = () => new Uint8Array(100);

/** Leaves every operation in flight, then reports once they are. A bounded
 * warmup reports the real shortfall if one never gets there. */
function hold(
	session: ServerSession | ClientSession,
	extra: () => void,
	ready = () => true,
) {
	session.closed.catch(quiet);
	session.draining.catch(quiet);
	// Each wait outlives the worker, which is terminated long before.
	nextWithTimeout(
		session.incomingDatagrams()[Symbol.asyncIterator](),
		60_000,
		"datagram",
	).catch(quiet);
	extra();
	let rounds = 0;
	let reported = false;
	const flood = () => {
		session
			.sendDatagramBatch(Array.from({ length: 32 }, datagram))
			.catch(quiet);
		// Sends go on until the worker is terminated.
		if (!reported && ++rounds >= 200 && (rounds === 800 || ready())) {
			reported = true;
			post({ ready: true, pending: [...pending.keys()] });
		}
		setImmediate(flood);
	};
	flood();
}

/** Calls `start` on every turn until the worker is terminated, and reports
 * the actual pending counts after at least `rounds` turns. A bounded
 * warmup reports the real shortfall if the backlog never forms. */
function keepGoing(rounds: number, start: () => void, ready = () => true) {
	let round = 0;
	let reported = false;
	const tick = () => {
		start();
		if (!reported && ++round >= rounds && (round === rounds * 4 || ready())) {
			reported = true;
			post({
				ready: true,
				pending: [...pending.keys()],
				depth: Object.fromEntries(pending),
			});
		}
		setImmediate(tick);
	};
	tick();
}

const tls = { certPem: "", keyPem: "" };
if (side === "client-streams") {
	countPromises("ClientSessionHandle");
	const session = await connect(`https://127.0.0.1:${port}`, {
		tls: { insecureSkipVerify: true },
	});
	session.closed.catch(quiet);
	// A datagram read reaches the session's native handle, which the rest
	// is called on directly: a stream the facade wrapped would start reads
	// and writes of its own, and those belong to the stream handles.
	nextWithTimeout(
		session.incomingDatagrams()[Symbol.asyncIterator](),
		60_000,
		"datagram",
	).catch(quiet);
	await new Promise((resolve) => setTimeout(resolve, 50));
	const handle = lastHandle as Record<
		| "acceptBidiStream"
		| "acceptUniStream"
		| "createBidiStream"
		| "createUniStream",
		() => Promise<unknown>
	>;
	if (!handle) throw new Error("no client session handle method ran");
	// The peer opens nothing: the accepts settle when the teardown ends the
	// session, after the worker is gone.
	handle.acceptBidiStream().catch(quiet);
	handle.acceptUniStream().catch(quiet);
	// The peer reads nothing, so 3 MiB over twelve streams (a 256 KiB stream
	// window each) uses up its 2 MiB connection window. A stream opened after
	// that waits for credit to write its header, the opens asked for behind
	// it wait in the open queue, and all of them settle only when the
	// teardown ends the session, after the worker is gone.
	type Filler = { write(chunk: Buffer): Promise<unknown> };
	const fillers: Filler[] = [];
	for (let i = 0; i < 12; i++) {
		const filler = await withTimeout(
			handle.createUniStream(),
			10_000,
			"filler stream",
		);
		if (!filler || typeof filler === "string")
			throw new Error(`filler stream: ${filler}`);
		fillers.push(filler as Filler);
	}
	const chunk = Buffer.alloc(64 * 1024, 7);
	for (const filler of fillers)
		for (let i = 0; i < 4; i++) filler.write(chunk).catch(quiet);
	Object.assign(globalThis, { fillers });
	await new Promise((resolve) => setTimeout(resolve, 100));
	keepGoing(
		200,
		() => {
			handle.createBidiStream().catch(quiet);
			handle.createUniStream().catch(quiet);
		},
		() =>
			(pending.get("createBidiStream") ?? 0) >= 120 &&
			(pending.get("createUniStream") ?? 0) >= 120,
	);
} else if (side === "streams") {
	countPromises("ClientSessionHandle");
	countPromises("ClientBidiStreamHandle", "bidi.");
	countPromises("ClientUniSendHandle", "uniSend.");
	countPromises("ClientUniRecvHandle", "uniRecv.");
	const session = await connect(`https://127.0.0.1:${port}`, {
		tls: { insecureSkipVerify: true },
	});
	session.closed.catch(quiet);
	// See client-streams: the streams are the native handles, not facade
	// streams, so every read and write below is one of this side's own.
	nextWithTimeout(
		session.incomingDatagrams()[Symbol.asyncIterator](),
		60_000,
		"datagram",
	).catch(quiet);
	await new Promise((resolve) => setTimeout(resolve, 50));
	type Stream = SinkCapableNativeHandle &
		Record<"read" | "finishWait", () => Promise<unknown>> & {
			feedReadGroup(group: number, key: number, max: number): Promise<unknown>;
			readBatch(max: number): Promise<unknown>;
			write(chunk: Buffer): Promise<unknown>;
		};
	const handle = lastHandle as Record<
		"createBidiStream" | "createUniStream" | "acceptUniStream",
		() => Promise<Stream | Error | null>
	>;
	if (!handle) throw new Error("no client session handle method ran");
	const open = async (
		how: "createBidiStream" | "createUniStream" | "acceptUniStream",
	) => {
		const stream = await withTimeout(handle[how](), 10_000, how);
		if (!stream || stream instanceof Error)
			throw new Error(`${how}: ${stream}`);
		return stream;
	};
	// A native read, bounded like any other read in these tests.
	const read = (stream: Stream, timeoutMs: number, label: string) =>
		readWithTimeout(
			stream as unknown as ReadableStreamDefaultReader<unknown>,
			timeoutMs,
			label,
		);
	const chunk = Buffer.alloc(64 * 1024, 7);
	// The peer never writes to these, so each read waits until the
	// teardown ends the session; one byte opens each stream to the peer.
	const reader = await open("createBidiStream");
	reader.write(chunk.subarray(0, 1)).catch(quiet);
	read(reader, 60_000, "bidi read").catch(quiet);
	const batcher = await open("createBidiStream");
	batcher.write(chunk.subarray(0, 1)).catch(quiet);
	batcher.readBatch(64 * 1024).catch(quiet);
	// The parent's server opens four streams and writes one byte to each.
	const recv = await open("acceptUniStream");
	await read(recv, 10_000, "first byte");
	Object.assign(globalThis, { teardownReceiver: recv });
	read(recv, 60_000, "uni read").catch(quiet);
	const retained: unknown[] = [];
	Object.assign(globalThis, { teardownStreams: retained });
	const uniBatch = await open("acceptUniStream");
	retained.push(uniBatch);
	await read(uniBatch, 10_000, "batch first byte");
	uniBatch.readBatch(64 * 1024).catch(quiet);
	const { StreamReadGroup } = getNativeOrThrow() as unknown as {
		StreamReadGroup: new () => {
			readonly id: number;
			prepare(key: number, credit: number): void;
		};
	};
	for (const how of ["createBidiStream", "acceptUniStream"] as const) {
		const feeder = await open(how);
		const sink = await open(how);
		const group = new StreamReadGroup();
		group.prepare(1, 1 << 30);
		feeder.feedReadGroup(group.id, 1, 64 * 1024).catch(quiet);
		const ring = openReadSinkOnNativeHandle(sink, { ringBytes: 65536 });
		retained.push(feeder, group, sink, ring);
		sink.sinkWaitExit(60_000).catch(quiet);
	}
	// The peer never reads what it is sent and its stream window is 256 KiB:
	// 2 MiB of writes leaves the later ones waiting for room.
	for (const how of ["createBidiStream", "createUniStream"] as const) {
		const stream = await open(how);
		for (let i = 0; i < 32; i++) stream.write(chunk).catch(quiet);
	}
	// 384 KiB is admitted (the native queue holds what the window cannot)
	// but never all sent, so the finish waits for an acknowledgment. Not on
	// the streams above: a finish settles the writes waiting there.
	for (const how of ["createBidiStream", "createUniStream"] as const) {
		const stream = await open(how);
		for (let i = 0; i < 6; i++)
			await withTimeout(stream.write(chunk), 10_000, "admitted write");
		stream.finishWait().catch(quiet);
	}
	setTimeout(() => post({ ready: true, pending: [...pending.keys()] }), 300);
} else if (side === "read-group") {
	countPromises("StreamReadGroup");
	const { StreamReadGroup } = getNativeOrThrow() as unknown as {
		StreamReadGroup: new () => {
			readonly id: number;
			prepare(key: number, credit: number): void;
			next(max: number): Promise<unknown>;
		};
	};
	// The parent feeds the groups only once this worker is gone, so each
	// pending next() settles after its environment was torn down.
	const groups = Array.from({ length: 16 }, () => new StreamReadGroup());
	for (const group of groups) {
		group.prepare(1, 1 << 30);
		// Asked again as each settles (the stream's first byte), so one is
		// always pending.
		const ask = (): void => {
			withTimeout(group.next(16), 60_000, "read group next").then(ask, quiet);
		};
		ask();
	}
	post({ feed: groups.map((group) => group.id) });
	parent.once("message", () =>
		post({ ready: true, pending: [...pending.keys()] }),
	);
} else if (side === "tls") {
	countPromises("ServerHandle");
	const { certPem, keyPem, sniCertPem, sniKeyPem } = workerData as Record<
		"certPem" | "keyPem" | "sniCertPem" | "sniKeyPem",
		string
	>;
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem, keyPem },
		onSession: quiet,
	});
	// Each rotation parses every entry's key under the server's lock, so
	// they queue far faster than they run, and the ones asked for last still
	// run, and settle, after the worker is gone. With 50 rounds Node outlived
	// the old `async fn` rotations in some runs; 200 turns left only 71 pending
	// on hosted macOS. Wait for a measured backlog with headroom for
	// termination, while keeping the parent’s independent depth assertion.
	const sni = Array.from({ length: 64 }, (_, i) => ({
		serverName: `n${i}.example.test`,
		certPem: sniCertPem,
		keyPem: sniKeyPem,
	}));
	keepGoing(
		200,
		() => {
			server.replaceSniCerts(sni).catch(quiet);
			server.updateCert({ certPem, keyPem }).catch(quiet);
			server.setUnknownSniPolicy("reject").catch(quiet);
			server.removeSniCert("absent.example.test").catch(quiet);
		},
		() => (pending.get("replaceSniCerts") ?? 0) >= 120,
	);
} else if (side === "server") {
	countPromises("SessionHandle");
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls,
		// Saturate local slots before peer credit so capacity waits stay parked.
		limits: { maxStreamsPerSessionBidi: 4 },
		onSession: (session) =>
			hold(
				session,
				() => {
					readWithTimeout(
						session.incomingUnidirectionalStreams.getReader(),
						60_000,
						"uni stream",
					).catch(quiet);
					(session as ServerSession & Discards)
						.discardIncomingDatagram(60_000)
						.catch(quiet);
					// Keep the successful opens alive so their slots stay occupied.
					const opened: unknown[] = [];
					Object.assign(globalThis, { opened });
					for (let i = 0; i < 400; i++)
						session
							.createBidirectionalStream({ waitUntilAvailable: true })
							.then((stream) => opened.push(stream), quiet);
				},
				// An open waits only after its first attempt was refused.
				() => pending.has("openBidiStreamWithin"),
			),
	});
	post({ port: server.address.port });
} else {
	countPromises("ClientSessionHandle");
	const session = await connect(`https://127.0.0.1:${port}`, {
		tls: { insecureSkipVerify: true },
	});
	hold(session, () => {});
}

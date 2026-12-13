/**
 * Engine parity: streams when the session ends (opens waiting for a slot,
 * pending and unread reads, FINs, writes right after close) on both engines,
 * asserting equal normalised results (rig: test/helpers/engine-parity-rig.ts).
 */
import { describe, expect, test } from "bun:test";
import {
	type ClientTransport,
	type CreditSide,
	type Engine,
	type Outcome,
	outcome,
	type ParityCase,
	refusedWith,
	rootPair,
	type Side,
	type StreamOpener,
	serverCreatedPair,
	settledWithin,
	streamOutcome,
	WAIT_MS,
	withRig,
	writeOutcome,
} from "../helpers/engine-parity-rig.js";
import { readWithTimeout, sleep, withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

type Closer = "server" | "client";
type StreamOutcome = Awaited<ReturnType<typeof streamOutcome>>;
type SideOutcome = {
	read: StreamOutcome;
	write: StreamOutcome;
	writeAgain: StreamOutcome;
};
type SessionEndRun = Promise<{ server: SideOutcome; client: SideOutcome }>;

const sessionEndRuns = new Map<string, SessionEndRun>();

/**
 * One bidi stream open on both sides with a byte exchanged each way; then
 * `closer` closes the session. Reports a read pending across the close and a
 * write after it, on each side. Memoized: several cases read one run.
 */
function streamsAtSessionEnd(engine: Engine, closer: Closer): SessionEndRun {
	const key = `${engine}:${closer}`;
	const cached = sessionEndRuns.get(key);
	if (cached) return cached;
	const run = withRig(engine, {}, async (rig) => {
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
		await readWithTimeout(serverReader, WAIT_MS, "server first read");
		const serverWriter = accepted.value.writable.getWriter();
		await serverWriter.write(Uint8Array.of(2));
		const clientReader = clientStream.readable.getReader();
		await readWithTimeout(clientReader, WAIT_MS, "client first read");

		const serverRead = streamOutcome(() =>
			readWithTimeout(serverReader, WAIT_MS, "server read"),
		);
		const clientRead = streamOutcome(() =>
			readWithTimeout(clientReader, WAIT_MS, "client read"),
		);
		if (closer === "server") session.close({ code: 7 });
		else client.close({ closeCode: 7 });
		await withTimeout(session.closed, WAIT_MS, "server closed");
		await withTimeout(client.closed, WAIT_MS, "client closed");
		const write = (writer: WritableStreamDefaultWriter<Uint8Array>) =>
			streamOutcome(() =>
				withTimeout(writer.write(Uint8Array.of(3)), WAIT_MS, "write"),
			);
		return {
			server: {
				read: await serverRead,
				write: await write(serverWriter),
				writeAgain: await write(serverWriter),
			},
			client: {
				read: await clientRead,
				write: await write(clientWriter),
				writeAgain: await write(clientWriter),
			},
		};
	});
	sessionEndRuns.set(key, run);
	return run;
}

function sessionEndCases(): ParityCase[] {
	const out: ParityCase[] = [];
	for (const closer of ["server", "client"] as const) {
		for (const side of ["server", "client"] as const) {
			for (const op of ["read", "write", "writeAgain"] as const) {
				out.push({
					name: `${closer} closes the session: a ${op} on an open stream on the ${side} fails with E_SESSION_CLOSED`,
					expected: {
						error: {
							code: "E_SESSION_CLOSED",
							source: "session",
							streamErrorCode: null,
						},
					},
					async run(engine) {
						return (await streamsAtSessionEnd(engine, closer))[side][op];
					},
				});
			}
		}
	}
	return out;
}

/** Server-created streams once their session is closed by `closer`. */
async function createdStreamsAtSessionEnd(engine: Engine, closer: Closer) {
	return withRig(engine, {}, async (rig) => {
		const { client, session, server } = await serverCreatedPair(rig);
		const uni = (await session.createUnidirectionalStream()).getWriter();
		await uni.write(Uint8Array.of(1));
		const pendingRead = streamOutcome(() =>
			readWithTimeout(server.reader, WAIT_MS, "server read"),
		);
		if (closer === "server") session.close({ code: 7 });
		else client.close({ closeCode: 7 });
		await withTimeout(session.closed, WAIT_MS, "server closed");
		return {
			read: await pendingRead,
			write: await writeOutcome(server.writer),
			uniWrite: await writeOutcome(uni),
		};
	});
}

const SESSION_CLOSED = {
	error: { code: "E_SESSION_CLOSED", source: "session", streamErrorCode: null },
};

/**
 * Client-created streams, one the server accepted and one it never did, bidi
 * and uni, with no read pending when `closer` closes the session; 150 ms
 * after both ends report closed, each is written twice, closed and (bidi)
 * read.
 */
async function idleClientStreamsAtSessionEnd(engine: Engine, closer: Closer) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const open = async (kind: "bidi" | "uni") => {
			if (kind === "uni") {
				const writer = (await client.createUnidirectionalStream()).getWriter();
				await writer.write(Uint8Array.of(1));
				return { writer, readable: null };
			}
			const stream = await client.createBidirectionalStream();
			const writer = stream.writable.getWriter();
			await writer.write(Uint8Array.of(1));
			return { writer, readable: stream.readable };
		};
		const acceptedBidi = await open("bidi");
		const bidi = await readWithTimeout(
			session.incomingBidirectionalStreams.getReader(),
			WAIT_MS,
			"accept bidi",
		);
		if (bidi.done) throw new Error("no incoming bidi stream");
		await readWithTimeout(bidi.value.readable.getReader(), WAIT_MS, "read 1");
		const acceptedUni = await open("uni");
		const uni = await readWithTimeout(
			session.incomingUnidirectionalStreams.getReader(),
			WAIT_MS,
			"accept uni",
		);
		if (uni.done) throw new Error("no incoming uni stream");
		await readWithTimeout(uni.value.getReader(), WAIT_MS, "read 1");
		const unacceptedBidi = await open("bidi");
		const unacceptedUni = await open("uni");
		const closedFirstBidi = await open("bidi");
		const closedFirstUni = await open("uni");
		await sleep(50);
		if (closer === "server") session.close({ code: 7 });
		else client.close({ closeCode: 7 });
		await withTimeout(session.closed, WAIT_MS, "server closed");
		await withTimeout(client.closed, WAIT_MS, "client closed");
		await sleep(150);
		const read = async (end: Awaited<ReturnType<typeof open>>) =>
			end.readable
				? {
						read: await streamOutcome(() =>
							readWithTimeout(end.readable.getReader(), WAIT_MS, "read"),
						),
					}
				: {};
		const close = (end: Awaited<ReturnType<typeof open>>) =>
			streamOutcome(() => withTimeout(end.writer.close(), WAIT_MS, "close"));
		const after = async (end: Awaited<ReturnType<typeof open>>) => ({
			write: await writeOutcome(end.writer),
			writeAgain: await writeOutcome(end.writer),
			...(await read(end)),
		});
		const closedFirst = async (end: Awaited<ReturnType<typeof open>>) => ({
			close: await close(end),
			write: await writeOutcome(end.writer),
			...(await read(end)),
		});
		return {
			acceptedBidi: await after(acceptedBidi),
			acceptedUni: await after(acceptedUni),
			unacceptedBidi: await after(unacceptedBidi),
			unacceptedUni: await after(unacceptedUni),
			closedFirstBidi: await closedFirst(closedFirstBidi),
			closedFirstUni: await closedFirst(closedFirstUni),
		};
	});
}

/**
 * `sender` writes 5000 bytes on a stream it opened (with a FIN when `fin`),
 * waits until the peer has accepted the stream and the bytes have had time to
 * arrive, then closes the session. The peer starts reading only after both
 * ends report closed: what it reads, and how its reading ends.
 */
async function unreadBytesAtSessionEnd(
	engine: Engine,
	sender: Side,
	kind: "bidi" | "uni",
	fin: boolean,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			sender === "server" ? [session, client] : [client, session];
		const open = async () => {
			if (kind === "uni") return from.createUnidirectionalStream();
			return (await from.createBidirectionalStream()).writable;
		};
		const writer = (await open()).getWriter();
		await writer.write(new Uint8Array(5000).fill(9));
		if (fin) await withTimeout(writer.close(), WAIT_MS, "sender close");
		const incoming =
			kind === "uni"
				? to.incomingUnidirectionalStreams
				: to.incomingBidirectionalStreams;
		const accepted = await readWithTimeout(
			(incoming as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (accepted.done) throw new Error("no incoming stream");
		const readable = (
			kind === "uni"
				? accepted.value
				: (accepted.value as { readable: ReadableStream<Uint8Array> }).readable
		) as ReadableStream<Uint8Array>;
		await sleep(200);
		if (sender === "server") session.close({ code: 3 });
		else client.close({ closeCode: 3 });
		await withTimeout(session.closed, WAIT_MS, "server closed");
		await withTimeout(client.closed, WAIT_MS, "client closed");
		const reader = readable.getReader();
		let bytes = 0;
		const end = await streamOutcome(async () => {
			for (;;) {
				const { done, value } = await readWithTimeout(reader, WAIT_MS, "read");
				if (done) return "FIN";
				bytes += value.byteLength;
			}
		});
		return { bytes, end };
	});
}

/**
 * `sender` writes 100 bytes on a uni stream; the peer reads them, and only
 * then does the sender close the stream (FIN) and, once that had time to
 * arrive, the session. What the peer's next read sees: the readable reads one
 * chunk ahead of a reader that took everything, so the FIN reached it before
 * the session ended.
 */
async function finAfterLastReadAtSessionEnd(engine: Engine, sender: Side) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			sender === "server" ? [session, client] : [client, session];
		const writer = (await from.createUnidirectionalStream()).getWriter();
		await writer.write(new Uint8Array(100).fill(4));
		const accepted = await readWithTimeout(
			(to.incomingUnidirectionalStreams as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (accepted.done) throw new Error("no incoming stream");
		const reader = (accepted.value as ReadableStream<Uint8Array>).getReader();
		const first = await readWithTimeout(reader, WAIT_MS, "first read");
		await withTimeout(writer.close(), WAIT_MS, "sender close");
		await sleep(200);
		if (sender === "server") session.close({ code: 3 });
		else client.close({ closeCode: 3 });
		await withTimeout(session.closed, WAIT_MS, "server closed");
		await withTimeout(client.closed, WAIT_MS, "client closed");
		const end = await streamOutcome(async () => {
			const { done } = await readWithTimeout(reader, WAIT_MS, "read");
			return done ? "FIN" : "data";
		});
		return { first: first.value?.byteLength, end };
	});
}

const WAITED_BYTES = 256 * 1024;

/**
 * The peer reads a `kind` stream the `sender` opened, a read always waiting,
 * while the sender writes 256 KiB, finishes the stream (`fin`, awaiting its
 * acknowledgement) or not, and closes the session at once. What the reader
 * got and how its reading ended.
 */
async function waitingReaderAtSessionEnd(
	engine: Engine,
	sender: Side,
	kind: "bidi" | "uni",
	fin: boolean,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			sender === "server" ? [session, client] : [client, session];
		const writable =
			kind === "uni"
				? await from.createUnidirectionalStream()
				: (await from.createBidirectionalStream()).writable;
		const writer = writable.getWriter();
		await writer.write(Uint8Array.of(1));
		const incoming =
			kind === "uni"
				? to.incomingUnidirectionalStreams
				: to.incomingBidirectionalStreams;
		const accepted = await readWithTimeout(
			(incoming as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (accepted.done) throw new Error("no incoming stream");
		const readable = (
			kind === "uni"
				? accepted.value
				: (accepted.value as { readable: ReadableStream<Uint8Array> }).readable
		) as ReadableStream<Uint8Array>;
		const reader = readable.getReader();
		let bytes = 0;
		const end = streamOutcome(async () => {
			for (;;) {
				const { done, value } = await readWithTimeout(reader, WAIT_MS, "read");
				if (done) return "FIN";
				bytes += value.byteLength;
			}
		});
		await writer.write(new Uint8Array(WAITED_BYTES - 1).fill(6));
		if (fin) await withTimeout(writer.close(), WAIT_MS, "sender close");
		if (sender === "server") session.close({ code: 3 });
		else client.close({ closeCode: 3 });
		const ended = await end;
		await withTimeout(session.closed, WAIT_MS, "server closed");
		await withTimeout(client.closed, WAIT_MS, "client closed");
		return fin ? { bytes, end: ended } : { end: ended };
	});
}

type WriteRole =
	| "root server"
	| "portable server"
	| "W3C client"
	| "root client";

/** One write on whatever shape a role's open hands back. */
async function writeOnce(stream: unknown): Promise<void> {
	const data = Uint8Array.of(1);
	const s = stream as Record<string, unknown>;
	if (typeof s.writeAll === "function") {
		await (s.writeAll as (d: Uint8Array) => Promise<void>).call(stream, data);
		return;
	}
	if (typeof s.write === "function" && "writableLength" in s) {
		await new Promise<void>((resolve, reject) =>
			(s.write as (d: Uint8Array, cb: (e?: Error | null) => void) => void).call(
				stream,
				data,
				(e) => (e ? reject(e) : resolve()),
			),
		);
		return;
	}
	const writable = (
		s.writable instanceof WritableStream ? s.writable : stream
	) as WritableStream<Uint8Array>;
	const writer = writable.getWriter();
	try {
		await writer.write(data);
	} finally {
		writer.releaseLock();
	}
}

/**
 * A stream of `kind` the role opened takes a write, then `close()` is called
 * (not awaited) and the next write is made at once: it fails with
 * E_SESSION_CLOSED on every role. Until 1.0.0 the native root sessions ended
 * their Node streams only when `closed` settled, so that write succeeded.
 */
async function writeRightAfterClose(engine: Engine, role: WriteRole) {
	return withRig(engine, {}, async (rig) => {
		let opener: StreamOpener;
		if (role === "W3C client") {
			opener = (await rig.open()) as unknown as StreamOpener;
		} else if (role === "root client") {
			opener = await rig.openRoot();
		} else if (role === "root server") {
			const pair = await rootPair(engine, {}, {});
			try {
				const accepted = await acceptedBidi(pair.client, pair.session);
				return await writeCodesAfterClose(pair.session, accepted);
			} finally {
				await pair.close();
			}
		} else {
			const client = await rig.open();
			opener = (await rig.session()) as unknown as StreamOpener;
			return writeCodesAfterClose(opener, await acceptedBidi(client, opener));
		}
		return writeCodesAfterClose(opener);
	});
}

/** A bidi stream `client` opened and wrote to, as the server accepted it. */
async function acceptedBidi(client: ClientTransport, server: unknown) {
	const stream = await client.createBidirectionalStream();
	await withTimeout(writeOnce(stream), WAIT_MS, "prime client bidi");
	const next = await readWithTimeout(
		(
			server as { incomingBidirectionalStreams: ReadableStream<unknown> }
		).incomingBidirectionalStreams.getReader(),
		WAIT_MS,
		"accept",
	);
	if (next.done) throw new Error("no incoming stream");
	return { server: next.value, peer: stream };
}

async function writeCodesAfterClose(
	opener: StreamOpener,
	accepted?: Awaited<ReturnType<typeof acceptedBidi>>,
) {
	const streams: Record<string, unknown> = {
		bidi: await opener.createBidirectionalStream(),
		uni: await opener.createUnidirectionalStream(),
	};
	if (accepted !== undefined) {
		streams.accepted = accepted.server;
		// Exercise collection between acceptance and the first reverse write.
		Bun.gc(true);
		await Bun.sleep(1);
		Bun.gc(true);
	}
	const before: Record<string, Outcome> = {};
	for (const [kind, stream] of Object.entries(streams)) {
		before[kind] = await outcome(() => writeOnce(stream));
	}
	opener.close();
	const after: Record<string, string | null> = {};
	for (const [kind, stream] of Object.entries(streams)) {
		const r = await outcome(() =>
			withTimeout(writeOnce(stream), WAIT_MS, "write after close"),
		);
		after[kind] = "error" in r ? r.error.code : "resolved";
	}
	// Keep the initiating client half live until both sets of writes settle.
	if (accepted) expect(accepted.peer.readable).toBeDefined();
	return { before, after };
}

/**
 * The server writes on a bidi stream it accepted with a writer taken before
 * `close()`, in the same tick as the close: the write fails with
 * E_SESSION_CLOSED, and the client's pending read fails with
 * E_SESSION_CLOSED, never E_STREAM_RESET. Until 1.0.0 a native server
 * ended accepted W3C streams a microtask after close(), so that write
 * resolved and its bytes reached the peer.
 */
async function acceptedWriteInCloseTick(
	engine: Engine,
	role: "root server" | "portable server",
) {
	const run = async (client: ClientTransport, session: StreamOpener) => {
		const stream = await client.createBidirectionalStream();
		await writeOnce(stream);
		const accepted = await readWithTimeout(
			(
				session as unknown as {
					incomingBidirectionalStreams: ReadableStream<unknown>;
				}
			).incomingBidirectionalStreams.getReader(),
			WAIT_MS,
			"accept",
		);
		if (accepted.done) throw new Error("no incoming stream");
		const writer = (
			accepted.value as { writable: WritableStream<Uint8Array> }
		).writable.getWriter();
		const clientRead = outcome(() =>
			readWithTimeout(stream.readable.getReader(), WAIT_MS, "client read"),
		);
		session.close();
		const write = await outcome(() =>
			withTimeout(writer.write(Uint8Array.of(9)), WAIT_MS, "write in tick"),
		);
		const read = await clientRead;
		return {
			write: "error" in write ? write.error.code : "resolved",
			clientRead: "error" in read ? read.error.code : read.ok,
		};
	};
	if (role === "root server") {
		const pair = await rootPair(engine, {}, {});
		try {
			return await run(pair.client, pair.session);
		} finally {
			await pair.close();
		}
	}
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		return run(client, (await rig.session()) as unknown as StreamOpener);
	});
}

const IDLE_STREAM_AT_SESSION_END = {
	write: SESSION_CLOSED,
	writeAgain: SESSION_CLOSED,
};
const IDLE_BIDI_AT_SESSION_END = {
	...IDLE_STREAM_AT_SESSION_END,
	read: SESSION_CLOSED,
};

type SessionEnder = "local close" | "peer close" | "server close";

const WAITING_OPENS = 3;
const BEFORE_END = "opened before its side saw the end";

/**
 * `side` holds its one bidi and one uni slot, queues WAITING_OPENS more opens
 * of each kind with `waitUntilAvailable`, then its session ends by `ender`.
 * The slots the session's streams give back as it ends must not hand a
 * waiting open a stream: every one rejects with E_SESSION_CLOSED.
 *
 * When the other side ends the session, its STOP_SENDING for a held stream
 * can reach `side` before its close does. An open that takes that slot while
 * `side` still sees a live session is a real open, so it is left out of
 * `ended`; one handed back after `side` saw the end is reported as "opened".
 */
async function waitingOpensAtSessionEnd(
	engine: Engine,
	side: CreditSide,
	ender: SessionEnder,
) {
	const caps = {
		maxStreamsPerSessionBidi: 1,
		maxStreamsPerSessionUni: 1,
		backpressureTimeoutMs: 20_000,
	};
	const pair = await rootPair(
		engine,
		side === "server" ? caps : {},
		side === "client" ? caps : {},
	);
	try {
		const from = (
			side === "client" ? pair.client : pair.session
		) as StreamOpener & { closed: Promise<unknown> };
		const peer: StreamOpener = side === "client" ? pair.session : pair.client;
		const held = [
			await from.createBidirectionalStream(),
			await from.createUnidirectionalStream(),
		];
		let endSeen = false;
		const sawEnd = () => {
			endSeen = true;
		};
		from.closed.then(sawEnd, sawEnd);
		// Keep any pre-close grant alive until every waiter has settled. Its
		// collection would return another slot and invalidate the bound.
		const granted = { bidi: [] as unknown[], uni: [] as unknown[] };
		const whenOpened = (kind: keyof typeof granted) => (stream: unknown) => {
			if (endSeen) return "opened";
			granted[kind].push(stream);
			return BEFORE_END;
		};
		const opens: Promise<unknown>[] = [];
		for (let i = 0; i < WAITING_OPENS; i++) {
			opens.push(
				from
					.createBidirectionalStream({ waitUntilAvailable: true })
					.then(whenOpened("bidi")),
				from
					.createUnidirectionalStream({ waitUntilAvailable: true })
					.then(whenOpened("uni")),
			);
		}
		for (const open of opens) open.catch(() => {});
		const whileHeld = await settledWithin(Promise.race(opens), 100);
		if (ender === "local close") {
			endSeen = true;
			from.close();
		} else if (ender === "peer close") peer.close();
		else
			await withTimeout(
				Promise.resolve(pair.closeServer()),
				WAIT_MS,
				"server close",
			);
		const outcomes = await Promise.all(
			opens.map((open) =>
				streamOutcome(() =>
					withTimeout(open, WAIT_MS, "waiting open after session end"),
				),
			),
		);
		const beforeEnd = outcomes.filter(
			(outcome) => "ok" in outcome && outcome.ok === BEFORE_END,
		);
		// One slot of each kind is all a peer's STOP_SENDING can free.
		const allowed = ender === "local close" ? 0 : 1;
		expect(granted.bidi.length).toBeLessThanOrEqual(allowed);
		expect(granted.uni.length).toBeLessThanOrEqual(allowed);
		expect(beforeEnd.length).toBe(granted.bidi.length + granted.uni.length);
		const ended = [
			...new Set(
				outcomes
					.filter((outcome) => !beforeEnd.includes(outcome))
					.map((outcome) => JSON.stringify(outcome)),
			),
		].map((outcome) => JSON.parse(outcome) as unknown);
		// Still referenced: a collected native stream gives its slot back.
		expect(held).toHaveLength(2);
		return { whileHeld, settled: outcomes.length, ended };
	} finally {
		await pair.close();
	}
}

const RACE_ROUNDS = 20;

/** Abort a held send stream, W3C or Node, giving its slot back. */
function abortHeld(stream: unknown): void {
	const s = stream as {
		getWriter?: () => WritableStreamDefaultWriter<Uint8Array>;
		destroy?: (error: Error) => void;
	};
	if (s.getWriter)
		s.getWriter()
			.abort(1)
			.catch(() => {});
	else s.destroy?.(new Error("release the slot"));
}

/**
 * `side` holds its one uni slot with opens waiting behind it, aborts the held
 * stream and closes its session up to a few milliseconds later, so a woken
 * open can still be in the addon when `close()` runs. An open may have opened
 * before the close; none may hand back a stream after it.
 */
async function slotFreedAsSessionCloses(engine: Engine, side: CreditSide) {
	const caps = { maxStreamsPerSessionUni: 1, backpressureTimeoutMs: 20_000 };
	const after = new Set<string>();
	for (let round = 0; round < RACE_ROUNDS; round++) {
		const pair = await rootPair(
			engine,
			side === "server" ? caps : {},
			side === "client" ? caps : {},
		);
		try {
			const from: StreamOpener = side === "client" ? pair.client : pair.session;
			const held = await from.createUnidirectionalStream();
			let closed = false;
			const opens = Array.from({ length: 4 }, () =>
				from.createUnidirectionalStream({ waitUntilAvailable: true }).then(
					() => (closed ? "opened after close()" : "opened before close()"),
					(error: { code?: string }) => `rejected ${error.code}`,
				),
			);
			await sleep(20);
			abortHeld(held);
			const spinUntil = performance.now() + (round % 10) * 0.5;
			while (performance.now() < spinUntil) await Promise.resolve();
			closed = true;
			from.close();
			for (const end of await withTimeout(
				Promise.all(opens),
				WAIT_MS,
				"opens after close",
			))
				if (end !== "opened before close()") after.add(end);
		} finally {
			await pair.close();
		}
	}
	return [...after].sort();
}

function waitingOpenAtSessionEndCases(): ParityCase[] {
	const enders: SessionEnder[] = ["local close", "peer close", "server close"];
	return (["client", "server"] as const).flatMap((side): ParityCase[] => [
		...enders.map(
			(ender): ParityCase => ({
				name: `${side} opens waiting for a slot when the session ends by ${ender}: after observing closure, all waiters reject with E_SESSION_CLOSED`,
				expected: {
					whileHeld: "pending",
					settled: WAITING_OPENS * 2,
					ended: [refusedWith("E_SESSION_CLOSED")],
				},
				run: (engine) => waitingOpensAtSessionEnd(engine, side, ender),
			}),
		),
		{
			name: `${side} opens woken by a slot freed as the session closes: none hands back a stream after close(), the rest reject with E_SESSION_CLOSED`,
			expected: ["rejected E_SESSION_CLOSED"],
			run: (engine) => slotFreedAsSessionCloses(engine, side),
		},
	]);
}

const cases: ParityCase[] = [
	...waitingOpenAtSessionEndCases(),
	...(
		["root server", "portable server", "W3C client", "root client"] as const
	).map(
		(role): ParityCase => ({
			name: `a write made right after the ${role} calls close() fails with E_SESSION_CLOSED`,
			expected: role.endsWith("server")
				? {
						before: {
							bidi: { ok: "undefined" },
							uni: { ok: "undefined" },
							accepted: { ok: "undefined" },
						},
						after: {
							bidi: "E_SESSION_CLOSED",
							uni: "E_SESSION_CLOSED",
							accepted: "E_SESSION_CLOSED",
						},
					}
				: {
						before: { bidi: { ok: "undefined" }, uni: { ok: "undefined" } },
						after: { bidi: "E_SESSION_CLOSED", uni: "E_SESSION_CLOSED" },
					},
			run: (engine) => writeRightAfterClose(engine, role),
		}),
	),
	...(["root server", "portable server"] as const).map(
		(role): ParityCase => ({
			name: `a write on an accepted stream in the same tick as the ${role}'s close() fails with E_SESSION_CLOSED and the client's read fails with E_SESSION_CLOSED`,
			expected: { write: "E_SESSION_CLOSED", clientRead: "E_SESSION_CLOSED" },
			run: (engine) => acceptedWriteInCloseTick(engine, role),
		}),
	),
	...sessionEndCases(),
	...(["server", "client"] as const).map(
		(closer): ParityCase => ({
			name: `${closer} closes the session: server-created streams fail with E_SESSION_CLOSED`,
			expected: {
				read: SESSION_CLOSED,
				write: SESSION_CLOSED,
				uniWrite: SESSION_CLOSED,
			},
			run: (engine) => createdStreamsAtSessionEnd(engine, closer),
		}),
	),
	...(["server", "client"] as const).map(
		(closer): ParityCase => ({
			name: `${closer} closes the session: client streams with no read pending fail every write, close and read with E_SESSION_CLOSED`,
			expected: {
				acceptedBidi: IDLE_BIDI_AT_SESSION_END,
				acceptedUni: IDLE_STREAM_AT_SESSION_END,
				unacceptedBidi: IDLE_BIDI_AT_SESSION_END,
				unacceptedUni: IDLE_STREAM_AT_SESSION_END,
				closedFirstBidi: {
					close: SESSION_CLOSED,
					write: SESSION_CLOSED,
					read: SESSION_CLOSED,
				},
				closedFirstUni: { close: SESSION_CLOSED, write: SESSION_CLOSED },
			},
			run: (engine) => idleClientStreamsAtSessionEnd(engine, closer),
		}),
	),
	...(["server", "client"] as const).flatMap((sender) =>
		(["bidi", "uni"] as const).flatMap((kind) =>
			[true, false].map(
				(fin): ParityCase => ({
					name: `bytes the ${sender} sent on a ${kind} stream${fin ? " with its FIN" : ""} and the peer had not read when the ${sender} closed the session are discarded: the peer's read fails with E_SESSION_CLOSED`,
					expected: { bytes: 0, end: SESSION_CLOSED },
					run: (engine) => unreadBytesAtSessionEnd(engine, sender, kind, fin),
				}),
			),
		),
	),
	...(["server", "client"] as const).map(
		(sender): ParityCase => ({
			name: `a FIN the ${sender} sent after the peer read every byte, before closing the session, ends the peer's readable cleanly`,
			expected: { first: 100, end: { ok: "FIN" } },
			run: (engine) => finAfterLastReadAtSessionEnd(engine, sender),
		}),
	),
	...(["server", "client"] as const).flatMap((sender) =>
		(["bidi", "uni"] as const).flatMap((kind) => [
			{
				name: `a ${kind} stream the ${sender} finished just before closing the session reaches a waiting reader whole, ending cleanly`,
				expected: { bytes: WAITED_BYTES, end: { ok: "FIN" } },
				run: (engine: Engine) =>
					waitingReaderAtSessionEnd(engine, sender, kind, true),
			},
			{
				name: `a ${kind} stream the ${sender} left unfinished when it closed the session fails a waiting reader with E_SESSION_CLOSED, never a clean end`,
				expected: { end: SESSION_CLOSED },
				run: (engine: Engine) =>
					waitingReaderAtSessionEnd(engine, sender, kind, false),
			},
		]),
	),
];

describe.skipIf(!wasmAvailable)("engine parity (native vs wasm)", () => {
	for (const c of cases) {
		test(c.name, async () => {
			const native = await c.run("native");
			const wasm = await c.run("wasm");
			expect(wasm).toStrictEqual(native);
			expect(c).toHaveProperty("expected");
			expect(native).toStrictEqual(c.expected);
		}, 30_000);
	}
});

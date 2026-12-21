/**
 * Engine parity: opening streams (stream caps, WT_MAX_STREAMS credit,
 * waitUntilAvailable, server-created streams, peer streams over the cap, a
 * writer whose peer never reads) on both engines, asserting equal normalised
 * results (rig: test/helpers/engine-parity-rig.ts).
 */
import { describe, expect, test } from "bun:test";
import { WebTransportError } from "../../src/index.js";
import {
	type CreditSide,
	type Engine,
	outcome,
	type ParityCase,
	readBytes,
	refusedWith,
	rootPair,
	type StreamOpener,
	serverCreatedPair,
	settledWithin,
	streamOutcome,
	WAIT_MS,
	withRig,
	writeOutcome,
	writeUntilRefused,
} from "../helpers/engine-parity-rig.js";
import { readWithTimeout, sleep, withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

/**
 * The server's two bidi slots are taken by streams it opened itself, so the
 * client's stream is over the cap: report how the client's writes end.
 */
async function overCapPeerStream(engine: Engine) {
	return withRig(
		engine,
		{ limits: { maxStreamsPerSessionBidi: 2 } },
		async (rig) => {
			const client = await rig.open();
			const session = await rig.session();
			const held = [
				await session.createBidirectionalStream(),
				await session.createBidirectionalStream(),
			];
			expect(session.metricsSnapshot().streamsActive).toBe(held.length);
			const stream = await client.createBidirectionalStream();
			const writer = stream.writable.getWriter();
			const refused = await streamOutcome(async () => {
				for (let i = 0; i < 100; i++) {
					await withTimeout(writer.write(Uint8Array.of(i)), WAIT_MS, "write");
					await sleep(20);
				}
				return "never refused";
			});
			// Retain the slot owners until the client observes the refusal.
			expect(held.every((s) => !s.writable.locked)).toBe(true);
			expect(session.metricsSnapshot().streamsActive).toBe(held.length);
			return refused;
		},
	);
}

type StreamOpenCase = ParityCase & { expected: unknown };

const STREAM_CODE_REASONS: [string, (code: number) => unknown][] = [
	["number", (code) => code],
	["{ streamErrorCode }", (code) => ({ streamErrorCode: code })],
	[
		"WebTransportError",
		(code) =>
			new WebTransportError("E_STREAM_RESET", "app", { streamErrorCode: code }),
	],
];

/** How a server-created stream's abort and cancel reach the client. */
async function createdStreamCodes(engine: Engine) {
	const out: Record<string, unknown> = {};
	for (const [label, reason] of STREAM_CODE_REASONS) {
		out[`bidi abort(${label})`] = await withRig(engine, {}, async (rig) => {
			const { server, peer } = await serverCreatedPair(rig);
			await withTimeout(server.writer.abort(reason(77)), WAIT_MS, "abort");
			return streamOutcome(() =>
				readWithTimeout(peer.reader, WAIT_MS, "client read"),
			);
		});
		out[`bidi cancel(${label})`] = await withRig(engine, {}, async (rig) => {
			const { server, peer } = await serverCreatedPair(rig);
			await withTimeout(server.reader.cancel(reason(78)), WAIT_MS, "cancel");
			return (await writeUntilRefused(peer.writer)).first;
		});
		out[`uni abort(${label})`] = await withRig(engine, {}, async (rig) => {
			const client = await rig.open();
			const session = await rig.session();
			const writable = await session.createUnidirectionalStream();
			const writer = writable.getWriter();
			await writer.write(Uint8Array.of(1));
			const accepted = await readWithTimeout(
				client.incomingUnidirectionalStreams.getReader(),
				WAIT_MS,
				"client accept uni",
			);
			if (accepted.done) throw new Error("no incoming stream");
			const reader = accepted.value.getReader();
			await readWithTimeout(reader, WAIT_MS, "client first read");
			await withTimeout(writer.abort(reason(77)), WAIT_MS, "abort");
			return streamOutcome(() =>
				readWithTimeout(reader, WAIT_MS, "client read"),
			);
		});
	}
	return out;
}

function chunkOutcome(write: () => Promise<unknown>) {
	return outcome(write).then((o) =>
		"error" in o ? { error: { ...o.error, message: undefined } } : o,
	);
}

/** Which chunk types a server-created stream's writable takes. */
async function createdStreamChunkTypes(engine: Engine) {
	return withRig(engine, {}, async (rig) => {
		const { server, peer } = await serverCreatedPair(rig);
		const arrayBuffer = await chunkOutcome(() =>
			server.writer.write(Uint8Array.of(2).buffer as unknown as Uint8Array),
		);
		const typedArray = await chunkOutcome(() =>
			server.writer.write(new Uint16Array([0x0403]) as unknown as Uint8Array),
		);
		const received = await readBytes(peer.reader, 3);
		let errorName: string | null = null;
		const string = await outcome(async () => {
			try {
				await server.writer.write("text" as unknown as Uint8Array);
			} catch (error) {
				errorName = (error as Error).name;
				throw error;
			}
		});
		return {
			arrayBuffer,
			typedArray,
			received,
			string: "error" in string ? { errorName } : string,
		};
	});
}

/**
 * A refused chunk sends nothing: the peer sees no reset, and the readable
 * still delivers.
 */
async function createdStreamAfterRefusedChunk(engine: Engine) {
	return withRig(engine, {}, async (rig) => {
		const { server, peer } = await serverCreatedPair(rig);
		let refused: string | null = null;
		await server.writer.write("text" as unknown as Uint8Array).catch((e) => {
			refused = (e as Error).name;
		});
		const peerRead = await readWithTimeout(peer.reader, 300, "peer read").then(
			() => "settled",
			(e: Error) =>
				e.message.startsWith("timeout after") ? "pending" : "settled",
		);
		await peer.writer.write(Uint8Array.of(4));
		return { refused, peerRead, read: await readBytes(server.reader, 1) };
	});
}

/** Each half of a server-created bidi stream outlives the other's teardown. */
async function createdStreamHalves(
	engine: Engine,
	ended: "readable" | "writable",
) {
	return withRig(engine, {}, async (rig) => {
		const { server, peer } = await serverCreatedPair(rig);
		if (ended === "readable") {
			await withTimeout(server.reader.cancel(78), WAIT_MS, "cancel");
			const write = await writeOutcome(server.writer);
			return { write, peerRead: await readBytes(peer.reader, 1) };
		}
		await withTimeout(server.writer.abort(77), WAIT_MS, "abort");
		const peerWrite = await writeOutcome(peer.writer);
		const read = await streamOutcome(async () => {
			const { value } = await readWithTimeout(server.reader, WAIT_MS, "read");
			return Array.from(value ?? []);
		});
		return { peerWrite, read };
	});
}

/** A created bidi stream completes both ways without the peer closing first. */
async function createdStreamClose(engine: Engine) {
	return withRig(engine, {}, async (rig) => {
		const { server, peer } = await serverCreatedPair(rig);
		const close = await withTimeout(
			server.writer.close().then(
				() => "fulfilled",
				() => "rejected",
			),
			2000,
			"server writer close",
		);
		expect(close, "server writer close must fulfill").toBe("fulfilled");
		const peerEnd = await readWithTimeout(peer.reader, WAIT_MS, "peer end");
		await peer.writer.write(Uint8Array.of(5));
		const read = await readWithTimeout(server.reader, WAIT_MS, "server read");
		return {
			close,
			peerDone: peerEnd.done,
			read: Array.from(read.value ?? []),
		};
	});
}

/**
 * Under a one-stream cap, a second open with `waitUntilAvailable` waits for
 * the first stream to finish both ways, then opens.
 */
async function createdStreamWaitsForSlot(engine: Engine) {
	return withRig(
		engine,
		{ limits: { maxStreamsPerSessionBidi: 1 } },
		async (rig) => {
			const { session, server, peer } = await serverCreatedPair(rig);
			const second = session.createBidirectionalStream({
				waitUntilAvailable: true,
			});
			second.catch(() => {});
			const whileOpen = await settledWithin(second, 300);
			await server.writer.close();
			await readWithTimeout(peer.reader, WAIT_MS, "peer end");
			await peer.writer.close();
			await readWithTimeout(server.reader, WAIT_MS, "server end");
			return {
				whileOpen,
				afterRelease: await outcome(async () => {
					const stream = await withTimeout(second, WAIT_MS, "second open");
					return stream.writable instanceof WritableStream;
				}),
			};
		},
	);
}
type CreditKind = "bidi" | "uni";
type CreditMode = "no wait" | "wait" | "wait, then the opener closes";

const CREDIT_TIMEOUT_MS = 500;
/** Opens tried before the peer's credit must have run out (native: cap + 16 QUIC headroom). */
const MAX_CREDIT_OPENS = 40;

/**
 * Open streams of `kind` from `side` until one is refused, the opener's own
 * cap (`local`) or the peer's stream credit (`peer`) being 1, and report
 * how the refused open ends under `mode`. Every open is bounded: an open
 * that neither settles nor times out reads "pending".
 */
async function openWithoutCredit(
	engine: Engine,
	side: CreditSide,
	limit: "local" | "peer",
	kind: CreditKind,
	mode: CreditMode,
) {
	const cap =
		kind === "bidi" ? "maxStreamsPerSessionBidi" : "maxStreamsPerSessionUni";
	const opener: Record<string, number> = {
		backpressureTimeoutMs: CREDIT_TIMEOUT_MS,
	};
	const peer: Record<string, number> = {};
	(limit === "local" ? opener : peer)[cap] = 1;
	const pair = await rootPair(
		engine,
		side === "server" ? opener : peer,
		side === "client" ? opener : peer,
	);
	try {
		const from: StreamOpener = side === "client" ? pair.client : pair.session;
		const wait = mode !== "no wait";
		const open = () =>
			kind === "bidi"
				? from.createBidirectionalStream({ waitUntilAvailable: wait })
				: from.createUnidirectionalStream({ waitUntilAvailable: wait });
		// Keep every owner reachable through refusal. A collected uni stream
		// can release its slot while the next open is waiting.
		const held: unknown[] = [];
		const openedBeforeRefusal = () =>
			held.length > 0 &&
			held.every((stream) => typeof stream === "object" && stream !== null);
		for (;;) {
			const started = performance.now();
			const attempt = open();
			attempt.catch(() => {});
			if (mode === "wait, then the opener closes") {
				const first = await settledWithin(attempt, 100);
				if (first === "pending") {
					// The opener's own close: a peer's close resets the peer's
					// streams first, which may hand the waiting open a slot.
					from.close();
					const ended = await streamOutcome(() =>
						withTimeout(attempt, WAIT_MS, "open after close"),
					);
					return { openedBeforeRefusal: openedBeforeRefusal(), ended };
				}
			}
			const result = await streamOutcome(() =>
				withTimeout(attempt, CREDIT_TIMEOUT_MS + WAIT_MS, "stream open"),
			);
			const ms = performance.now() - started;
			if ("ok" in result) {
				held.push(result.ok);
				if (limit === "local")
					expect(held.length, "local stream cap permits exactly one open").toBe(
						1,
					);
				if (held.length > MAX_CREDIT_OPENS)
					return { neverRefused: held.length };
				continue;
			}
			return {
				openedBeforeRefusal: openedBeforeRefusal(),
				refused: result,
				settled:
					mode === "no wait"
						? ms < 250
							? "at once"
							: `after ${Math.round(ms)} ms`
						: ms >= CREDIT_TIMEOUT_MS - 20 && ms < CREDIT_TIMEOUT_MS + 1500
							? "after backpressureTimeoutMs"
							: `after ${Math.round(ms)} ms`,
			};
		}
	} finally {
		await pair.close();
	}
}

/**
 * The W3C rule for a stream open with no stream available, whether the
 * opener's own per-session cap is reached or the peer gave no stream credit:
 * without `waitUntilAvailable` it rejects at once with E_LIMIT_EXCEEDED; with
 * it, it waits at most backpressureTimeoutMs (E_BACKPRESSURE_TIMEOUT) and
 * ends with E_SESSION_CLOSED when the session closes first. A client's peer
 * credit runs out only against a wasm server (native servers grant no
 * WebTransport stream credit and refuse an over-cap stream after it opens),
 * so that cell is pinned per pair in `cross-engine.test.ts`.
 */
function streamCreditCases(): StreamOpenCase[] {
	const out: StreamOpenCase[] = [];
	const cells: [CreditSide, "local" | "peer"][] = [
		["client", "local"],
		["server", "local"],
		["server", "peer"],
	];
	for (const [side, limit] of cells) {
		for (const kind of ["bidi", "uni"] as const) {
			const what = `${side} ${kind} open ${limit === "local" ? "at its own cap" : "without peer stream credit"}`;
			out.push(
				{
					name: `${what}: rejects at once with E_LIMIT_EXCEEDED`,
					expected: {
						openedBeforeRefusal: true,
						refused: refusedWith("E_LIMIT_EXCEEDED"),
						settled: "at once",
					},
					run: (engine) =>
						openWithoutCredit(engine, side, limit, kind, "no wait"),
				},
				{
					name: `${what}: waitUntilAvailable waits backpressureTimeoutMs, then E_BACKPRESSURE_TIMEOUT`,
					expected: {
						openedBeforeRefusal: true,
						refused: refusedWith("E_BACKPRESSURE_TIMEOUT"),
						settled: "after backpressureTimeoutMs",
					},
					run: (engine) => openWithoutCredit(engine, side, limit, kind, "wait"),
				},
				{
					name: `${what}: closing the session ends a waiting open with E_SESSION_CLOSED`,
					expected: {
						openedBeforeRefusal: true,
						ended: refusedWith("E_SESSION_CLOSED"),
					},
					run: (engine) =>
						openWithoutCredit(
							engine,
							side,
							limit,
							kind,
							"wait, then the opener closes",
						),
				},
			);
		}
	}
	return out;
}

/**
 * The server writes 16 KiB chunks on a stream the client never reads. What
 * the writes may buffer is bounded by the stream budget and the peer's stream
 * window, both derived from `maxQueuedBytesPerStream` (256 KiB each by
 * default), and the write that does not fit fails after the timeout.
 */
async function writerAgainstStalledPeer(engine: Engine) {
	const timeoutMs = 500;
	return withRig(
		engine,
		{ limits: { backpressureTimeoutMs: timeoutMs } },
		async (rig) => {
			const client = await rig.open();
			const session = await rig.session();
			const stream = await session.createBidirectionalStream();
			const writer = stream.writable.getWriter();
			const chunk = new Uint8Array(16 * 1024);
			let written = 0;
			let started = 0;
			const refused = await streamOutcome(async () => {
				for (let i = 0; i < 1000; i++) {
					started = Date.now();
					await withTimeout(writer.write(chunk), WAIT_MS, "write");
					written += chunk.length;
				}
				return "never refused";
			});
			const waited = Date.now() - started;
			expect(
				written,
				"writes must make progress before backpressure",
			).toBeGreaterThan(0);
			void client;
			return {
				refused,
				waitedTheTimeout: waited >= timeoutMs - 50 && waited < timeoutMs + 1500,
				withinBudget: written <= 2 * 256 * 1024 + chunk.length,
			};
		},
	);
}

/**
 * The client opens 150 bidi streams and keeps them all open: QUIC must not
 * stop it below the session's stream cap (wasm's QUIC limit was quinn's
 * default of 100 per connection until 1.0.0).
 */
async function manyConcurrentPeerStreams(engine: Engine) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const incoming = session.incomingBidirectionalStreams.getReader();
		const opened = await outcome(async () => {
			const writers = [];
			for (let i = 0; i < 150; i++) {
				const stream = await withTimeout(
					client.createBidirectionalStream(),
					WAIT_MS,
					`open ${i}`,
				);
				const writer = stream.writable.getWriter();
				await withTimeout(writer.write(Uint8Array.of(1)), WAIT_MS, "write");
				writers.push(writer);
			}
			return writers.length;
		});
		let accepted = 0;
		while (accepted < 150) {
			const next = await outcome(() =>
				readWithTimeout(incoming, 1000, "accept"),
			);
			if ("error" in next || (next.ok as { done: boolean }).done) break;
			accepted++;
		}
		return { opened, accepted };
	});
}

const reset = {
	error: { code: "E_STREAM_RESET", source: "stream", streamErrorCode: 77 },
};
const stopped = {
	error: { code: "E_STOP_SENDING", source: "stream", streamErrorCode: 78 },
};

const cases: StreamOpenCase[] = [
	...streamCreditCases(),
	{
		name: "maxStreamsPerSessionBidi: 0 refuses every server-opened bidi stream",
		expected: { open: "E_LIMIT_EXCEEDED" },
		async run(engine) {
			return withRig(
				engine,
				{ limits: { maxStreamsPerSessionBidi: 0 } },
				async (rig) => {
					await rig.open();
					const session = await rig.session();
					const open = await outcome(async () => {
						await session.createBidirectionalStream();
						return "opened";
					});
					return { open: "error" in open ? open.error.code : open };
				},
			);
		},
	},
	{
		name: "a server-created bidi stream: writer.close() resolves while the peer's half is open",
		expected: { close: "fulfilled", peerDone: true, read: [5] },
		run: createdStreamClose,
	},
	{
		name: "a server-created stream's abort and cancel put their code on the wire",
		expected: {
			"bidi abort(number)": reset,
			"bidi cancel(number)": stopped,
			"uni abort(number)": reset,
			"bidi abort({ streamErrorCode })": reset,
			"bidi cancel({ streamErrorCode })": stopped,
			"uni abort({ streamErrorCode })": reset,
			"bidi abort(WebTransportError)": reset,
			"bidi cancel(WebTransportError)": stopped,
			"uni abort(WebTransportError)": reset,
		},
		run: createdStreamCodes,
	},
	{
		name: "a server-created bidi stream: cancelling the readable leaves the writable usable",
		expected: { write: { ok: "undefined" }, peerRead: [3] },
		run: (engine) => createdStreamHalves(engine, "readable"),
	},
	{
		name: "a server-created bidi stream: aborting the writable leaves the readable usable",
		expected: { peerWrite: { ok: "undefined" }, read: { ok: [3] } },
		run: (engine) => createdStreamHalves(engine, "writable"),
	},
	{
		name: "a server-created stream takes BufferSource chunks and refuses a string",
		expected: {
			arrayBuffer: { ok: "undefined" },
			typedArray: { ok: "undefined" },
			received: [2, 3, 4],
			string: { errorName: "TypeError" },
		},
		run: createdStreamChunkTypes,
	},
	{
		name: "a server-created stream that refused a chunk sent nothing: no reset, the readable still delivers",
		expected: { refused: "TypeError", peerRead: "pending", read: [4] },
		run: createdStreamAfterRefusedChunk,
	},
	{
		name: "waitUntilAvailable: a server-created stream opens once a slot frees",
		expected: { whileOpen: "pending", afterRelease: { ok: true } },
		run: createdStreamWaitsForSlot,
	},
	{
		name: "a peer stream over the server's stream cap is refused with STOP_SENDING code 0",
		expected: {
			error: { code: "E_STOP_SENDING", source: "stream", streamErrorCode: 0 },
		},
		run: overCapPeerStream,
	},
	{
		name: "a session takes 150 concurrent peer bidi streams under the default cap of 200",
		expected: { opened: { ok: 150 }, accepted: 150 },
		run: manyConcurrentPeerStreams,
	},
	{
		name: "a server writer whose peer never reads: writes complete, then one waits backpressureTimeoutMs and fails with E_BACKPRESSURE_TIMEOUT",
		expected: {
			refused: {
				error: {
					code: "E_BACKPRESSURE_TIMEOUT",
					source: "session",
					streamErrorCode: null,
				},
			},
			waitedTheTimeout: true,
			withinBudget: true,
		},
		run: writerAgainstStalledPeer,
	},
];

describe.skipIf(!wasmAvailable)("engine parity (native vs wasm)", () => {
	for (const c of cases) {
		test(c.name, async () => {
			const native = await c.run("native");
			const wasm = await c.run("wasm");
			expect(wasm).toStrictEqual(native);
			expect(native).toStrictEqual(c.expected);
		}, 30_000);
	}
});

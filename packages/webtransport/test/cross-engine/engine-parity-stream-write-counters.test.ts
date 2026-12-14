/**
 * Engine parity: `streamWriteWaitCount` and `streamWriteTimeoutCount` on the
 * writer's session (server and client) and on the server, asserting equal
 * results on both engines (rig: test/helpers/engine-parity-rig.ts).
 *
 * A write waits when its peer does not read. The reader starts only once the
 * writer's counter shows the wait, then reads every byte with bounded reads,
 * so the counts depend on no timing except the timeout case's own
 * `backpressureTimeoutMs`.
 */
import { describe, expect, test } from "bun:test";
import {
	acceptNext,
	type Engine,
	idlePair,
	openWritten,
	type ParityCase,
	type Side,
	streamOutcome,
	WAIT_MS,
	withRig,
} from "../helpers/engine-parity-rig.js";
import { readWithTimeout, sleep, withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

const KiB = 1024;
/** Sixteen times the stream window: the write cannot go in at once. */
const BIG = 1024 * KiB;
/** Each end's stream budget, so each end's stream window too. */
const WINDOW = { maxQueuedBytesPerStream: 64 * KiB };
const TIMEOUT_MS = 300;

type Counts = { wait: number; timeout: number };
type Reader = Parameters<typeof readWithTimeout<Uint8Array>>[0];

function counts(snapshot: unknown): Counts {
	const s = snapshot as {
		streamWriteWaitCount?: number;
		streamWriteTimeoutCount?: number;
	};
	return {
		wait: s.streamWriteWaitCount ?? -1,
		timeout: s.streamWriteTimeoutCount ?? -1,
	};
}

/** Read `count` bytes (bounded per read) and return how many arrived. */
async function readCount(reader: Reader, count: number): Promise<number> {
	let got = 0;
	while (got < count) {
		const { done, value } = await readWithTimeout(reader, WAIT_MS, "read");
		if (done) break;
		got += value.byteLength;
	}
	return got;
}

async function until(what: string, check: () => boolean): Promise<void> {
	const deadline = Date.now() + WAIT_MS;
	while (!check()) {
		if (Date.now() > deadline) throw new Error(`timed out: ${what}`);
		await sleep(5);
	}
}

/**
 * One bidi stream between a root server and a client of `engine`, the
 * `side` end writing with `limits`. The client opened it and wrote one byte,
 * which the server read.
 */
async function writerOn(
	engine: Engine,
	side: Side,
	limits: Record<string, number>,
) {
	const writerLimits = { ...WINDOW, ...limits };
	const pair = await idlePair(
		engine,
		side === "server" ? writerLimits : WINDOW,
		side === "client" ? writerLimits : WINDOW,
	);
	try {
		const opened = await openWritten(pair.client, 1);
		const accepted = await acceptNext(pair.incoming as never);
		const serverReader = accepted.readable.getReader();
		await readCount(serverReader, 1);
		const client = side === "client";
		return {
			writer: client ? opened.writer : accepted.writable.getWriter(),
			reader: client ? serverReader : opened.reader,
			counts: () =>
				client
					? { session: counts(pair.raw.metricsSnapshot()) }
					: {
							session: counts(pair.session.metricsSnapshot()),
							server: counts(pair.serverMetrics()),
						},
			close: pair.close,
		};
	} catch (error) {
		await pair.close();
		throw error;
	}
}

const write = (
	writer: WritableStreamDefaultWriter<Uint8Array>,
	bytes: number,
) =>
	streamOutcome(() =>
		withTimeout(writer.write(new Uint8Array(bytes)), 2 * WAIT_MS, "write"),
	);

const code = (result: Awaited<ReturnType<typeof streamOutcome>>) =>
	"error" in result ? result.error.code : "ok";

function sideCounts(side: Side, c: Counts) {
	return side === "client" ? { session: c } : { session: c, server: c };
}

function streamWriteCounterCases(): ParityCase[] {
	return (["server", "client"] as const).flatMap((side): ParityCase[] => [
		{
			name: `a ${side} stream write that waits for the peer counts one wait however many steps it waits`,
			expected: {
				small: "ok",
				afterSmall: sideCounts(side, { wait: 0, timeout: 0 }),
				big: "ok",
				read: BIG,
				after: sideCounts(side, { wait: 1, timeout: 0 }),
			},
			async run(engine) {
				const w = await writerOn(engine, side, {
					backpressureTimeoutMs: 10_000,
				});
				try {
					const small = code(await write(w.writer, KiB));
					await readCount(w.reader, KiB);
					const afterSmall = w.counts();
					const big = write(w.writer, BIG);
					await until("the write waits", () => w.counts().session.wait >= 1);
					const read = await readCount(w.reader, BIG);
					return {
						small,
						afterSmall,
						big: code(await big),
						read,
						after: w.counts(),
					};
				} finally {
					await w.close();
				}
			},
		},
		{
			name: `a ${side} stream write the peer never reads times out once, and the write after it adds nothing`,
			expected: {
				first: "E_BACKPRESSURE_TIMEOUT",
				second: "E_BACKPRESSURE_TIMEOUT",
				after: sideCounts(side, { wait: 1, timeout: 1 }),
			},
			async run(engine) {
				const w = await writerOn(engine, side, {
					backpressureTimeoutMs: TIMEOUT_MS,
				});
				try {
					const first = code(await write(w.writer, BIG));
					const second = code(await write(w.writer, 1));
					return { first, second, after: w.counts() };
				} finally {
					await w.close();
				}
			},
		},
	]);
}

/** A `/portable` server session reports the same counters. */
const portableCase: ParityCase = {
	name: "a /portable server session counts a stream write that times out",
	expected: {
		write: "E_BACKPRESSURE_TIMEOUT",
		session: { wait: 1, timeout: 1 },
	},
	run: (engine) =>
		withRig(
			engine,
			{ limits: { backpressureTimeoutMs: TIMEOUT_MS } },
			async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				const peer = await openWritten(client, 1);
				const accepted = await acceptNext(
					session.incomingBidirectionalStreams.getReader() as never,
				);
				const writer = accepted.writable.getWriter();
				try {
					const result = code(await write(writer, 32 * BIG));
					return { write: result, session: counts(session.metricsSnapshot()) };
				} finally {
					// Collecting an abandoned native receive half sends STOP_SENDING.
					// Keep the slow peer alive through the write deadline.
					peer.reader.releaseLock();
					peer.writer.releaseLock();
				}
			},
		),
};

const cases = [...streamWriteCounterCases(), portableCase];

describe.skipIf(!wasmAvailable)("engine parity (native vs wasm)", () => {
	for (const c of cases) {
		test(c.name, async () => {
			const native = await c.run("native");
			const wasm = await c.run("wasm");
			expect({ native, wasm }).toStrictEqual({
				native: c.expected,
				wasm: c.expected,
			});
		}, 30_000);
	}
});

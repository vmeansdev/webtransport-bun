/**
 * Engine parity: idle streams (`limits.streamIdleWarningMs`, `streamsIdle` and
 * the idle-stream warning) on both engines, asserting equal normalised results
 * (rig: test/helpers/engine-parity-rig.ts).
 */
import { describe, expect, test } from "bun:test";
import {
	createServer as createNativeRootServer,
	WebTransportError,
} from "../../src/index.js";
import { normalizeWasmEndpointOptions } from "../../src/wasm/api.js";
import {
	acceptNext,
	type Engine,
	idlePair,
	type LogLine,
	nativeTls,
	openWritten,
	type ParityCase,
	type Side,
	streamOutcome,
	WAIT_MS,
	withRig,
} from "../helpers/engine-parity-rig.js";
import { readWithTimeout, sleep, withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

const STREAM_IDLE_MS = 100;
/** Comfortably past the threshold, so a stream left alone is idle. */
const PAST_IDLE_MS = 180;
/** Two bidi streams and no uni ones: native reads one total for both kinds,
 * so its cap is the sum (docs/SPEC.md, "Idle streams"). */
const IDLE_CAPS = {
	maxStreamsPerSessionBidi: 2,
	maxStreamsPerSessionUni: 0,
	streamIdleWarningMs: STREAM_IDLE_MS,
};

/** The idle-stream warnings among `events`, as `{ level, msg }`. */
function idleWarnings(events: LogLine[]): { level: unknown; msg: unknown }[] {
	return events
		.filter(
			(e) =>
				typeof e.msg === "string" && e.msg.startsWith("stream limit reached"),
		)
		.map(({ level, msg }) => ({ level, msg }));
}

const streamsIdle = (s: { metricsSnapshot(): unknown }) =>
	(s.metricsSnapshot() as { streamsIdle?: number }).streamsIdle;

/** The code a refused open failed with, or "opened". */
const refusalCode = (result: Awaited<ReturnType<typeof streamOutcome>>) =>
	"error" in result ? result.error.code : "opened";

/**
 * The server holds two streams the client opened and wrote to. One it never
 * touches goes idle; handing out the second takes the session to its cap, so
 * the session warns once. Reading one and writing the other make them active
 * again; a refused open at the cap later warns no more.
 */
async function serverIdleStreams(engine: Engine) {
	const pair = await idlePair(engine, IDLE_CAPS, {});
	// The client's streams stay referenced to the end: a native client stream
	// the collector takes ends with a FIN, and the server, which reads one
	// chunk ahead, would see it and give the stream's slot back.
	const held: Awaited<ReturnType<typeof openWritten>>[] = [];
	try {
		held.push(await openWritten(pair.client, 1));
		const a = await acceptNext(pair.incoming);
		await sleep(PAST_IDLE_MS);
		const peerWroteOnly = streamsIdle(pair.session);
		const beforeCap = idleWarnings(pair.serverLogs).length;
		held.push(await openWritten(pair.client, 2));
		const b = await acceptNext(pair.incoming);
		const atCap = idleWarnings(pair.serverLogs);
		const justHandedOut = streamsIdle(pair.session);
		await sleep(PAST_IDLE_MS);
		const bothIdle = streamsIdle(pair.session);
		const read = await readWithTimeout(a.readable.getReader(), WAIT_MS, "read");
		const afterRead = streamsIdle(pair.session);
		await withTimeout(
			b.writable.getWriter().write(new Uint8Array([3])),
			WAIT_MS,
			"write",
		);
		const afterWrite = streamsIdle(pair.session);
		await sleep(PAST_IDLE_MS);
		const refused = refusalCode(
			await streamOutcome(() =>
				withTimeout(
					pair.session.createBidirectionalStream(),
					WAIT_MS,
					"open at cap",
				),
			),
		);
		const afterSecondCap = idleWarnings(pair.serverLogs).length;
		pair.session.close();
		const afterClose = streamsIdle(pair.session);
		return {
			metrics: {
				peerWroteOnly,
				justHandedOut,
				bothIdle,
				read: read.value?.[0],
				afterRead,
				afterWrite,
				refused,
				afterClose,
			},
			warnings: { beforeCap, atCap, afterSecondCap },
		};
	} finally {
		for (const stream of held) stream.writer.releaseLock();
		await pair.close();
	}
}

/**
 * The client's side of the same: opening its second stream takes it to its
 * cap while the first is idle; a stream only the peer writes to stays idle.
 */
async function clientIdleStreams(engine: Engine, thresholdMs: number) {
	const pair = await idlePair(
		engine,
		{},
		{
			...IDLE_CAPS,
			streamIdleWarningMs: thresholdMs,
		},
	);
	try {
		const a = await openWritten(pair.client, 1);
		await sleep(PAST_IDLE_MS);
		const oneIdle = streamsIdle(pair.raw);
		const b = await openWritten(pair.client, 2);
		const atCap = idleWarnings(pair.clientLogs);
		const refused = refusalCode(
			await streamOutcome(() =>
				withTimeout(pair.client.createBidirectionalStream(), WAIT_MS, "open"),
			),
		);
		const accepted = await acceptNext(pair.incoming);
		await withTimeout(
			accepted.writable.getWriter().write(new Uint8Array([9])),
			WAIT_MS,
			"peer write",
		);
		await sleep(PAST_IDLE_MS);
		const peerWroteOnly = streamsIdle(pair.raw);
		await withTimeout(b.writer.write(new Uint8Array([4])), WAIT_MS, "write");
		const afterWrite = streamsIdle(pair.raw);
		const read = await readWithTimeout(a.reader, WAIT_MS, "read");
		const afterRead = streamsIdle(pair.raw);
		const warnings = idleWarnings(pair.clientLogs);
		pair.raw.close();
		return {
			metrics: {
				oneIdle,
				refused,
				peerWroteOnly,
				afterWrite,
				read: read.value?.[0],
				afterRead,
				afterClose: streamsIdle(pair.raw),
			},
			warnings: { atCap, all: warnings },
		};
	} finally {
		await pair.close();
	}
}

/**
 * `reader` reads a stream once, then leaves a second read parked past the
 * threshold while the peer stays quiet: a stream waiting on a read is not
 * idle, and neither is one a `pipeTo` is draining. The peer's next byte
 * answers the read; left without a new read past the threshold, the stream
 * is idle.
 */
async function pendingReadIdle(engine: Engine, reader: Side) {
	const limits = { streamIdleWarningMs: STREAM_IDLE_MS };
	const pair = await idlePair(
		engine,
		reader === "server" ? limits : {},
		reader === "client" ? limits : {},
	);
	// Every client stream stays referenced to the end (see serverIdleStreams).
	const held: Awaited<ReturnType<typeof openWritten>>[] = [];
	try {
		const opened = await openWritten(pair.client, 1);
		held.push(opened);
		const accepted = await acceptNext(pair.incoming);
		const peerWriter =
			reader === "server" ? opened.writer : accepted.writable.getWriter();
		if (reader === "client") {
			await withTimeout(peerWriter.write(Uint8Array.of(1)), WAIT_MS, "write");
		}
		const r =
			reader === "server" ? accepted.readable.getReader() : opened.reader;
		const counted = reader === "server" ? pair.session : pair.raw;
		const first = await readWithTimeout(r, WAIT_MS, "first read");
		const pending = readWithTimeout(r, WAIT_MS, "parked read");
		await sleep(PAST_IDLE_MS);
		const parked = streamsIdle(counted);
		await withTimeout(peerWriter.write(Uint8Array.of(2)), WAIT_MS, "write");
		const answered = await pending;
		await sleep(PAST_IDLE_MS);
		const afterAnswered = streamsIdle(counted);
		const piped = await openWritten(pair.client, 3);
		held.push(piped);
		const pipedPeer = await acceptNext(pair.incoming);
		const target =
			reader === "server" ? pipedPeer.readable : piped.stream.readable;
		if (reader === "client") piped.reader.releaseLock();
		const got: number[] = [];
		void target
			.pipeTo(
				new WritableStream<Uint8Array>({ write: (c) => void got.push(...c) }),
			)
			.catch(() => {});
		await sleep(PAST_IDLE_MS);
		const whilePiping = streamsIdle(counted);
		return {
			first: Array.from(first.value ?? []),
			parked,
			answered: Array.from(answered.value ?? []),
			afterAnswered,
			whilePiping,
		};
	} finally {
		for (const stream of held) stream.writer.releaseLock();
		await pair.close();
	}
}

/**
 * A stream the server handed to a read sink is not idle while the sink is
 * attached, however long nothing else touches it. (What closing the sink
 * leaves behind differs: wasm ends the stream, native keeps it open.)
 */
async function sinkAttachedIdle(engine: Engine) {
	const pair = await idlePair(
		engine,
		{ streamIdleWarningMs: STREAM_IDLE_MS },
		{},
	);
	try {
		const writer = (
			(await withTimeout(
				pair.client.createUnidirectionalStream(),
				WAIT_MS,
				"open uni",
			)) as WritableStream<Uint8Array>
		).getWriter();
		await withTimeout(writer.write(Uint8Array.of(1)), WAIT_MS, "write");
		const incoming = (
			pair.session as unknown as {
				incomingUnidirectionalStreams: ReadableStream<
					ReadableStream<Uint8Array>
				>;
			}
		).incomingUnidirectionalStreams.getReader();
		const next = await readWithTimeout(incoming, WAIT_MS, "accept uni");
		if (!next.value) throw new Error("incoming uni streams ended");
		const sink = (
			next.value as unknown as {
				openReadSink(): { close(): Promise<void> };
			}
		).openReadSink();
		await sleep(PAST_IDLE_MS);
		const attached = streamsIdle(pair.session);
		await withTimeout(sink.close(), WAIT_MS, "sink close");
		return { attached };
	} finally {
		await pair.close();
	}
}

const idleMessage = (count: number) =>
	`stream limit reached with ${count === 1 ? "1 idle stream" : `${count} idle streams`} (no application activity for ${STREAM_IDLE_MS} ms or more): a stream dropped without close() or cancel() keeps its slot until the stream ends or the session closes (or, for some native streams, until garbage collection)`;

/**
 * A `/portable` server at a one-stream cap, with `debug`, a `log` that
 * throws after recording, holds an idle stream and then has its own open
 * refused: one warning, with the session and peer named, and the session
 * keeps working after the callback threw.
 */
async function portableIdleWarning(engine: Engine) {
	const events: Record<string, unknown>[] = [];
	return withRig(
		engine,
		{
			limits: {
				maxStreamsPerSessionBidi: 1,
				streamIdleWarningMs: STREAM_IDLE_MS,
			},
			debug: true,
			log: (event) => {
				events.push(event as Record<string, unknown>);
				if (String(event.msg).startsWith("stream limit reached")) {
					throw new Error("log callback failed on purpose");
				}
			},
		},
		async (rig) => {
			const client = await rig.open();
			const opened = await openWritten(client, 1);
			const session = await rig.session();
			const accepted = await acceptNext(
				session.incomingBidirectionalStreams.getReader() as never,
			);
			await sleep(PAST_IDLE_MS);
			const refused = refusalCode(
				await streamOutcome(() =>
					withTimeout(session.createBidirectionalStream(), WAIT_MS, "open"),
				),
			);
			const warnings = events.filter((e) =>
				String(e.msg).startsWith("stream limit reached"),
			);
			for (const warning of warnings) {
				expect(
					warning.peerIp,
					"idle warning identifies the session peer IP",
				).toBe(session.peer.ip);
				expect(
					warning.peerPort,
					"idle warning identifies the session peer port",
				).toBe(session.peer.port);
			}
			await withTimeout(
				accepted.writable.getWriter().write(new Uint8Array([5])),
				WAIT_MS,
				"write after the callback threw",
			);
			const echoed = await readWithTimeout(opened.reader, WAIT_MS, "read");
			return {
				refused,
				warnings: warnings.map((e) => ({
					level: e.level,
					msg: e.msg,
					sessionId: e.sessionId === session.id,
					peer: typeof e.peerIp === "string" && typeof e.peerPort === "number",
				})),
				echoed: echoed.value?.[0],
			};
		},
	);
}

function streamIdleCases(): ParityCase[] {
	return [
		{
			name: "a server session that reaches its stream cap with an idle stream logs one warning",
			expected: {
				beforeCap: 0,
				atCap: [{ level: "warn", msg: idleMessage(1) }],
				afterSecondCap: 1,
			},
			run: async (engine) => (await serverIdleStreams(engine)).warnings,
		},
		{
			name: "a client session that reaches its stream cap with an idle stream logs one warning",
			expected: {
				atCap: [{ level: "warn", msg: idleMessage(1) }],
				all: [{ level: "warn", msg: idleMessage(1) }],
			},
			run: async (engine) =>
				(await clientIdleStreams(engine, STREAM_IDLE_MS)).warnings,
		},
		{
			name: "a /portable server's log gets the idle-stream warning, with debug fields, and survives a throwing callback",
			expected: {
				refused: "E_LIMIT_EXCEEDED",
				warnings: [
					{ level: "warn", msg: idleMessage(1), sessionId: true, peer: true },
				],
				echoed: 5,
			},
			run: portableIdleWarning,
		},
		{
			name: "streamIdleWarningMs 0 logs no idle-stream warning",
			expected: { atCap: [], all: [] },
			run: async (engine) => (await clientIdleStreams(engine, 0)).warnings,
		},
		{
			name: "streamsIdle on a server session counts the streams it holds and has not used for streamIdleWarningMs",
			expected: {
				peerWroteOnly: 1,
				justHandedOut: 1,
				bothIdle: 2,
				read: 1,
				afterRead: 1,
				afterWrite: 0,
				refused: "E_LIMIT_EXCEEDED",
				afterClose: 0,
			},
			run: async (engine) => (await serverIdleStreams(engine)).metrics,
		},
		{
			name: "streamsIdle on a client session counts the streams it holds and has not used for streamIdleWarningMs",
			expected: {
				oneIdle: 1,
				refused: "E_LIMIT_EXCEEDED",
				peerWroteOnly: 2,
				afterWrite: 1,
				read: 9,
				afterRead: 0,
				afterClose: 0,
			},
			run: async (engine) =>
				(await clientIdleStreams(engine, STREAM_IDLE_MS)).metrics,
		},
		...(["server", "client"] as const).map(
			(reader): ParityCase => ({
				name: `a stream the ${reader} waits on with a read, or drains with pipeTo, is not idle however long it waits; once the read is answered and the threshold passes without a new one, it is`,
				expected: {
					first: [1],
					parked: 0,
					answered: [2],
					afterAnswered: 1,
					whilePiping: 1,
				},
				run: (engine) => pendingReadIdle(engine, reader),
			}),
		),
		{
			name: "a stream attached to a read sink is not idle while the sink is attached",
			expected: { attached: 0 },
			run: sinkAttachedIdle,
		},
		{
			name: "streamIdleWarningMs 0 reads streamsIdle as 0",
			expected: {
				oneIdle: 0,
				refused: "E_LIMIT_EXCEEDED",
				peerWroteOnly: 0,
				afterWrite: 0,
				read: 9,
				afterRead: 0,
				afterClose: 0,
			},
			run: async (engine) => (await clientIdleStreams(engine, 0)).metrics,
		},
		{
			name: "a /portable session reports streamsIdle, 0 under the default threshold",
			expected: {
				threshold: {
					keys: [
						"datagramsIn",
						"datagramsOut",
						"queuedBytes",
						"streamWriteTimeoutCount",
						"streamWriteWaitCount",
						"streamsActive",
						"streamsIdle",
					],
					held: 1,
					afterClose: 0,
				},
				default: {
					keys: [
						"datagramsIn",
						"datagramsOut",
						"queuedBytes",
						"streamWriteTimeoutCount",
						"streamWriteWaitCount",
						"streamsActive",
						"streamsIdle",
					],
					held: 0,
					afterClose: 0,
				},
			},
			run: async (engine) => ({
				threshold: await portableIdleMetric(engine, {
					streamIdleWarningMs: STREAM_IDLE_MS,
				}),
				default: await portableIdleMetric(engine),
			}),
		},
		{
			name: "limits.streamIdleWarningMs is validated through the shared limit ranges",
			expected: {
				"a string":
					"E_INVALID_ARGUMENT: limits.streamIdleWarningMs must be a finite number, got 100",
				null: "E_INVALID_ARGUMENT: limits.streamIdleWarningMs must not be null",
				NaN: "E_INVALID_ARGUMENT: limits.streamIdleWarningMs must be a finite number, got NaN",
				"a negative value":
					"E_INVALID_ARGUMENT: limits.streamIdleWarningMs must be an integer >= 0, got -1",
				"a fraction":
					"E_INVALID_ARGUMENT: limits.streamIdleWarningMs must be an integer >= 0, got 2.5",
				"2^31":
					"E_INVALID_ARGUMENT: limits.streamIdleWarningMs must be <= 2147483647, got 2147483648",
				"0": "accepted",
				"2^31 - 1": "accepted",
				misspelt:
					'E_INVALID_ARGUMENT: unknown option "limits.streamIdleWarning"',
			},
			async run(engine) {
				const out: Record<string, string> = {};

				for (const [name, value] of IDLE_LIMIT_VALUES) {
					out[name] = await serverLimitsOutcome(engine, {
						streamIdleWarningMs: value,
					});
				}
				out.misspelt = await serverLimitsOutcome(engine, {
					streamIdleWarning: 100,
				});
				return out;
			},
		},
	];
}

const IDLE_LIMIT_VALUES: [string, unknown][] = [
	["a string", "100"],
	["null", null],
	["NaN", Number.NaN],
	["a negative value", -1],
	["a fraction", 2.5],
	["2^31", 2 ** 31],
	["0", 0],
	["2^31 - 1", 2 ** 31 - 1],
];

/** How `limits` fares on the engine's server options. */
async function serverLimitsOutcome(
	engine: Engine,
	limits: Record<string, unknown>,
) {
	let server: ReturnType<typeof createNativeRootServer>;
	try {
		if (engine === "wasm") {
			normalizeWasmEndpointOptions({ limits } as never);
			return "accepted";
		}
		server = createNativeRootServer({
			host: "127.0.0.1",
			port: 0,
			tls: nativeTls,
			limits: limits as never,
			onSession: () => {},
		});
	} catch (error) {
		expect(
			error,
			"idle threshold validation must throw WebTransportError",
		).toBeInstanceOf(WebTransportError);
		expect(
			(error as WebTransportError).code,
			"idle threshold validation code",
		).toBe("E_INVALID_ARGUMENT");
		return (error as Error).message;
	}
	await withTimeout(server.close(), WAIT_MS, "server close");
	return "accepted";
}

/** A `/portable` session's `metricsSnapshot()` around one stream it never touches. */
async function portableIdleMetric(
	engine: Engine,
	limits?: { streamIdleWarningMs: number },
) {
	return withRig(engine, limits ? { limits } : {}, async (rig) => {
		const client = await rig.open();
		await openWritten(client, 1);
		const session = await rig.session();
		const incoming = session.incomingBidirectionalStreams.getReader();
		await acceptNext(incoming as never);
		await sleep(PAST_IDLE_MS);
		const held = session.metricsSnapshot();
		session.close();
		return {
			keys: Object.keys(held).sort(),
			held: held.streamsIdle,
			afterClose: session.metricsSnapshot().streamsIdle,
		};
	});
}

const cases: ParityCase[] = [...streamIdleCases()];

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

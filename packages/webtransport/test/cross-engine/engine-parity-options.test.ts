/**
 * Engine parity: options, arguments and error shapes. Every case runs on both
 * engines through `/portable` `createServer` (and each engine's W3C client
 * facade where it needs a client) and asserts the normalised results are
 * equal; the rig and shared helpers live in test/helpers/engine-parity-rig.ts.
 *
 * Adding a case: push `{ name, run, expected }` onto `cases`, where `run(engine)` returns
 * a plain value. Wrap calls that may throw in `outcome()` so an error becomes
 * `{ error: { code, message } }` instead of failing the run.
 */
import { describe, expect, test } from "bun:test";
import {
	createServer as createNativeRootServer,
	WebTransport,
} from "../../src/index.js";
import { nativeToWebTransportLike } from "../../src/native/facade/webtransport-like-native.js";
import { wasmToWebTransportLike } from "../../src/wasm/facade/webtransport-like-wasm.js";
import { createServer as createWasmRootServer } from "../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import {
	type Engine,
	nativeTls,
	type Outcome,
	outcome,
	type ParityCase,
	rootPair,
	settledWithin,
	WAIT_MS,
	wasmModule,
	withRig,
} from "../helpers/engine-parity-rig.js";
import { readWithTimeout, sleep, withTimeout } from "../helpers/harness.js";
import { nextRelayPort } from "../helpers/network.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

const BAD_CLOSE_VALUES: [string, unknown][] = [
	["string code", "7"],
	["negative code", -1],
	["fractional code", 1.5],
	["NaN code", Number.NaN],
	["code above u32", 2 ** 32 + 5],
];
const BAD_REASONS: [string, unknown][] = [
	["3000-char reason", "x".repeat(3000)],
	["non-string reason", 5],
];

/**
 * Start each engine's root server with `limits` and report whether it was
 * accepted. `/portable` declares only three limits, so the range case goes
 * through the root entry points, which take every field.
 */
function rootServerAccepts(
	engine: Engine,
	limits: Record<string, number>,
): Promise<Outcome> {
	return rootServerWith(engine, { limits });
}

/** Start each engine's root server with `extra` options, then close it. */
async function rootServerWith(
	engine: Engine,
	extra: Record<string, unknown>,
): Promise<Outcome> {
	return outcome(async () => {
		if (engine === "native") {
			const server = createNativeRootServer({
				host: "127.0.0.1",
				port: 0,
				tls: nativeTls,
				onSession: () => {},
				...extra,
			});
			await withTimeout(server.close(), WAIT_MS, "native root close");
			return "accepted";
		}
		if (!wasmModule) throw new Error("wasm pkg unavailable");
		const relay = new InMemoryRelay();
		const addr = { address: "127.0.0.1", port: nextRelayPort(9100, 1000) };
		const server = await createWasmRootServer({
			host: addr.address,
			port: addr.port,
			tls: { allowSelfSigned: true },
			wasm: wasmModule,
			bind: async () => relay.endpoint(addr),
			onSession: () => {},
			...extra,
		});
		await withTimeout(server.close(), WAIT_MS, "wasm root close");
		return "accepted";
	});
}

/** Options set to `null` that each engine used to read as omitted. */
const NULL_SERVER_OPTIONS: [string, Record<string, unknown>][] = [
	["host", { host: null }],
	["congestionControl", { congestionControl: null }],
	["limits.maxSessions", { limits: { maxSessions: null } }],
	["rateLimits.handshakesBurst", { rateLimits: { handshakesBurst: null } }],
	["rateLimits.streamsPerSec", { rateLimits: { streamsPerSec: null } }],
	["tls.serverName", { tls: { ...nativeTls, serverName: null } }],
];

const U32_MAX = 0xffff_ffff;
const TIMER_MAX = 2_147_483_647;

/**
 * Boundary values per `limits` field. `base` sets companion fields so the
 * wasm-only cross-field checks (docs/SPEC.md, "Accepted limit ranges") stay
 * out of the way and the case compares the per-field ranges alone.
 */
const LIMIT_RANGES: {
	key: string;
	values: number[];
	base?: Record<string, number>;
}[] = [
	{ key: "maxSessions", values: [-1, 0, 1, 1.5, Number.NaN] },
	{ key: "maxHandshakesInFlight", values: [-1, 0, 1, 1.5] },
	{ key: "maxDatagramSize", values: [-1, 0, 1, 1200] },
	{
		key: "maxStreamsPerSessionBidi",
		values: [-1, 0, 1, 1.5, 65_536, 65_537],
		base: { maxStreamsGlobal: 65_536 },
	},
	{
		key: "maxStreamsPerSessionUni",
		values: [-1, 0, 1, 65_536, 65_537],
		base: { maxStreamsGlobal: 65_536 },
	},
	{
		key: "maxStreamsGlobal",
		values: [-1, 0, 1, 1.5],
		base: { maxStreamsPerSessionBidi: 0, maxStreamsPerSessionUni: 0 },
	},
	{
		key: "maxQueuedBytesGlobal",
		values: [-1, 1, U32_MAX],
		base: { maxQueuedBytesPerSession: 1, maxQueuedBytesPerStream: 1 },
	},
	{
		key: "maxQueuedBytesPerSession",
		values: [-1, 1, 1.5],
		base: { maxQueuedBytesPerStream: 1 },
	},
	{
		key: "maxQueuedBytesPerStream",
		values: [-1, 0, 1, Number.POSITIVE_INFINITY],
	},
	{
		key: "backpressureTimeoutMs",
		values: [-1, 0, 1, 99, 100, TIMER_MAX, TIMER_MAX + 1],
	},
	{
		key: "handshakeTimeoutMs",
		values: [0, 99, 100, TIMER_MAX, TIMER_MAX + 1],
		base: { idleTimeoutMs: TIMER_MAX },
	},
	{
		key: "idleTimeoutMs",
		values: [0, 999, 1000, TIMER_MAX, TIMER_MAX + 1],
		base: { handshakeTimeoutMs: 100 },
	},
];

const W3C_NAMES: Record<string, string> = {
	E_SESSION_CLOSED: "InvalidStateError",
	E_STREAM_RESET: "AbortError",
	E_STOP_SENDING: "AbortError",
	E_LIMIT_EXCEEDED: "QuotaExceededError",
};

/**
 * Every facade failure of one session, under `strictW3CErrors` on or off: a
 * peer stop-sending on a bidi and a uni writable (and the writer's `closed`),
 * a peer reset on a bidi and an incoming uni readable, the client's own uni
 * cap, and after the server closes the session a pending read, a stream
 * write, both stream opens, a datagram write and a `createWritable()` write.
 */
async function facadeErrorShapes(engine: Engine, strict: boolean) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.wrapSession(
			{ strictW3CErrors: strict },
			{ maxStreamsPerSessionUni: 2 },
		);
		const session = await rig.session();
		const shape = async (fn: () => Promise<unknown>) => {
			try {
				await withTimeout(fn(), WAIT_MS, "facade failure");
				return "no error";
			} catch (error) {
				const e = error as {
					name?: unknown;
					code?: unknown;
					source?: unknown;
					streamErrorCode?: unknown;
				};
				return {
					name: e.name,
					code: e.code,
					source: e.source ?? null,
					streamErrorCode: e.streamErrorCode ?? null,
				};
			}
		};
		const writeUntilFails = (w: WritableStreamDefaultWriter<Uint8Array>) =>
			shape(async () => {
				for (let i = 0; i < 100; i++) {
					await w.write(Uint8Array.of(i));
					await sleep(20);
				}
			});
		const out: Record<string, unknown> = {};

		const bidi = await client.createBidirectionalStream();
		const bidiWriter = bidi.writable.getWriter();
		await bidiWriter.write(Uint8Array.of(1));
		const accepted = await readWithTimeout(
			session.incomingBidirectionalStreams.getReader(),
			WAIT_MS,
			"accept bidi",
		);
		if (accepted.done) throw new Error("no incoming bidi stream");
		await accepted.value.readable.cancel(5);
		out.bidiWriteAfterPeerStop = await writeUntilFails(bidiWriter);
		out.writerClosedAfterPeerStop = await shape(() => bidiWriter.closed);
		await accepted.value.writable.abort(6);
		const bidiReader = bidi.readable.getReader();
		out.bidiReadAfterPeerReset = await shape(async () => {
			for (;;) {
				const r = await readWithTimeout(bidiReader, WAIT_MS, "read");
				if (r.done) return;
			}
		});

		const uniWriter = (await client.createUnidirectionalStream()).getWriter();
		await uniWriter.write(Uint8Array.of(1));
		const uni = await readWithTimeout(
			session.incomingUnidirectionalStreams.getReader(),
			WAIT_MS,
			"accept uni",
		);
		if (uni.done) throw new Error("no incoming uni stream");
		await uni.value.cancel(7);
		out.uniWriteAfterPeerStop = await writeUntilFails(uniWriter);

		const serverUni = (await session.createUnidirectionalStream()).getWriter();
		await serverUni.write(Uint8Array.of(1));
		const incomingUni = await readWithTimeout(
			client.incomingUnidirectionalStreams.getReader(),
			WAIT_MS,
			"client accept uni",
		);
		if (incomingUni.done) throw new Error("no incoming uni stream");
		await serverUni.abort(8);
		const incomingReader = incomingUni.value.getReader();
		out.incomingUniReadAfterPeerReset = await shape(async () => {
			for (;;) {
				const r = await readWithTimeout(incomingReader, WAIT_MS, "read");
				if (r.done) return;
			}
		});

		// Native GC may release abandoned streams. Keep both cap holders live
		// through the third open and prove each is still writable afterwards.
		const first = await client.createUnidirectionalStream();
		const second = await client.createUnidirectionalStream();
		out.uniOverOwnCap = await shape(() => client.createUnidirectionalStream());
		for (const holder of [first, second]) {
			const writer = holder.getWriter();
			try {
				await withTimeout(
					writer.write(Uint8Array.of(1)),
					WAIT_MS,
					"cap holder",
				);
			} finally {
				writer.releaseLock();
			}
		}

		const open = await client.createBidirectionalStream();
		const openWriter = open.writable.getWriter();
		await openWriter.write(Uint8Array.of(1));
		const openReader = open.readable.getReader();
		const pendingRead = shape(() =>
			readWithTimeout(openReader, WAIT_MS, "read across close"),
		);
		session.close({ code: 2 });
		const closed = await withTimeout(client.closed, WAIT_MS, "client closed");
		expect(closed).toMatchObject({ closeCode: 2 });
		out.readAcrossClose = await pendingRead;
		out.streamWriteAfterClose = await shape(() =>
			openWriter.write(Uint8Array.of(1)),
		);
		out.createBidiAfterClose = await shape(() =>
			client.createBidirectionalStream(),
		);
		out.createUniAfterClose = await shape(() =>
			client.createUnidirectionalStream(),
		);
		out.datagramWriteAfterClose = await shape(() =>
			client.datagrams.writable.getWriter().write(Uint8Array.of(1)),
		);
		out.createWritableWriteAfterClose = await shape(() =>
			client.datagrams.createWritable().getWriter().write(Uint8Array.of(1)),
		);
		out.createWritableThrowsAfterClose = await shape(async () => {
			client.datagrams.createWritable();
		});
		return out;
	});
}

/** What `facadeErrorShapes` must report: one name per code, from SPEC's table. */
function expectedFacadeErrorShapes(strict: boolean) {
	const err = (
		code: string,
		source: "stream" | "session",
		streamErrorCode: number | null = null,
	) => ({
		name: strict ? W3C_NAMES[code] : "WebTransportError",
		code,
		source,
		streamErrorCode,
	});
	return {
		bidiWriteAfterPeerStop: err("E_STOP_SENDING", "stream", 5),
		writerClosedAfterPeerStop: err("E_STOP_SENDING", "stream", 5),
		bidiReadAfterPeerReset: err("E_STREAM_RESET", "stream", 6),
		uniWriteAfterPeerStop: err("E_STOP_SENDING", "stream", 7),
		incomingUniReadAfterPeerReset: err("E_STREAM_RESET", "stream", 8),
		uniOverOwnCap: err("E_LIMIT_EXCEEDED", "session"),
		readAcrossClose: err("E_SESSION_CLOSED", "session"),
		streamWriteAfterClose: err("E_SESSION_CLOSED", "session"),
		createBidiAfterClose: err("E_SESSION_CLOSED", "session"),
		createUniAfterClose: err("E_SESSION_CLOSED", "session"),
		datagramWriteAfterClose: err("E_SESSION_CLOSED", "session"),
		createWritableWriteAfterClose: err("E_SESSION_CLOSED", "session"),
		createWritableThrowsAfterClose: err("E_SESSION_CLOSED", "session"),
	};
}

const CONNECT_TIME_OPTIONS: [string, unknown][] = [
	["congestionControl", "low-latency"],
	["allowPooling", false],
	["requireUnreliable", true],
	[
		"serverCertificateHashes",
		[{ algorithm: "sha-256", value: new Uint8Array(32) }],
	],
	["tls", { insecureSkipVerify: true }],
	["limits", { maxDatagramSize: 1000 }],
	["certHashBase64", "AAAA"],
	["caPem", "-----BEGIN CERTIFICATE-----"],
];

type TlsServer = {
	updateCert(tls: unknown): Promise<void>;
	updateTls(tls: unknown): Promise<void>;
	replaceSniCerts(sni: unknown): Promise<void>;
	upsertSniCert(entry: unknown): Promise<void>;
	removeSniCert(serverName: unknown): Promise<void>;
	setUnknownSniPolicy(policy: unknown): Promise<void>;
	tlsSnapshot(): { unknownSniPolicy: string; sniServerNames: string[] };
	close(): Promise<void>;
};

/** Start each engine's root server with `tls` (wasm adds `allowSelfSigned`). */
async function startTlsServer(
	engine: Engine,
	tls: Record<string, unknown> = {},
): Promise<TlsServer> {
	if (engine === "native") {
		return createNativeRootServer({
			host: "127.0.0.1",
			port: 0,
			tls: { ...nativeTls, ...tls } as never,
			onSession: () => {},
		}) as unknown as TlsServer;
	}
	if (!wasmModule) throw new Error("wasm pkg unavailable");
	const relay = new InMemoryRelay();
	const addr = { address: "127.0.0.1", port: nextRelayPort(9100, 1000) };
	return (await createWasmRootServer({
		host: addr.address,
		port: addr.port,
		tls: { allowSelfSigned: true, ...tls } as never,
		wasm: wasmModule,
		bind: async () => relay.endpoint(addr),
		onSession: () => {},
	})) as unknown as TlsServer;
}

/** The code a call fails with, or "accepted". */
async function codeOf(call: () => unknown): Promise<string> {
	const result = await outcome(call);
	return "error" in result ? String(result.error.code) : "accepted";
}

const TLS_ARGUMENT_REFUSALS: [string, (s: TlsServer) => unknown, string][] = [
	[
		"updateCert() with only certPem",
		(s) => s.updateCert({ certPem: nativeTls.certPem }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateCert(undefined)",
		(s) => s.updateCert(undefined),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateCert() with numeric PEM",
		(s) => s.updateCert({ certPem: 5, keyPem: 5 }),
		"E_INVALID_ARGUMENT",
	],
	[
		"setUnknownSniPolicy(undefined)",
		(s) => s.setUnknownSniPolicy(undefined),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with unknownSniPolicy 3",
		(s) => s.updateTls({ unknownSniPolicy: 3 }),
		"E_INVALID_ARGUMENT",
	],
	["updateTls(undefined)", (s) => s.updateTls(undefined), "E_INVALID_ARGUMENT"],
	[
		"updateTls() with sni 'x'",
		(s) => s.updateTls({ sni: "x" }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with sniUpsert 'x'",
		(s) => s.updateTls({ sniUpsert: "x" }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with sniRemove 'x'",
		(s) => s.updateTls({ sniRemove: "x" }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with sniRemove [5]",
		(s) => s.updateTls({ sniRemove: [5] }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with a numeric serverName in sni",
		(s) => s.updateTls({ sni: [{ ...nativeTls, serverName: 5 }] }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with caPem",
		(s) => s.updateTls({ caPem: "x" }),
		"E_UNSUPPORTED_ARGUMENT",
	],
	[
		"updateTls() with serverName",
		(s) => s.updateTls({ serverName: "x" }),
		"E_UNSUPPORTED_ARGUMENT",
	],
	["removeSniCert(5)", (s) => s.removeSniCert(5), "E_INVALID_ARGUMENT"],
	[
		"removeSniCert(undefined)",
		(s) => s.removeSniCert(undefined),
		"E_INVALID_ARGUMENT",
	],
	["replaceSniCerts('x')", (s) => s.replaceSniCerts("x"), "E_INVALID_ARGUMENT"],
	[
		"replaceSniCerts(undefined)",
		(s) => s.replaceSniCerts(undefined),
		"E_INVALID_ARGUMENT",
	],
	[
		"replaceSniCerts() with a numeric serverName",
		(s) => s.replaceSniCerts([{ ...nativeTls, serverName: 5 }]),
		"E_INVALID_ARGUMENT",
	],
	[
		"upsertSniCert(undefined)",
		(s) => s.upsertSniCert(undefined),
		"E_INVALID_ARGUMENT",
	],
	[
		"upsertSniCert() with a numeric serverName",
		(s) => s.upsertSniCert({ ...nativeTls, serverName: 5 }),
		"E_INVALID_ARGUMENT",
	],
];

type OptionCase = ParityCase & { expected: unknown };

function tlsArgumentCases(): OptionCase[] {
	return [
		{
			name: "the server TLS methods refuse malformed arguments with the same code and change nothing",
			expected: {
				codes: Object.fromEntries(
					TLS_ARGUMENT_REFUSALS.map(([name, , code]) => [name, code]),
				),
				snapshot: { unknownSniPolicy: "reject", sniServerNames: [] },
			},
			async run(engine) {
				const server = await startTlsServer(engine);
				try {
					const codes: Record<string, string> = {};
					for (const [name, call] of TLS_ARGUMENT_REFUSALS) {
						codes[name] = await codeOf(() => call(server));
					}
					const { unknownSniPolicy, sniServerNames } = server.tlsSnapshot();
					return { codes, snapshot: { unknownSniPolicy, sniServerNames } };
				} finally {
					await withTimeout(server.close(), WAIT_MS, "server close");
				}
			},
		},
		{
			name: "createServer refuses the client-only tls.caPem and tls.serverName with E_UNSUPPORTED_ARGUMENT",
			expected: {
				caPem: "E_UNSUPPORTED_ARGUMENT",
				serverName: "E_UNSUPPORTED_ARGUMENT",
				emptyCaPem: "accepted",
			},
			async run(engine) {
				const start = async (tls: Record<string, unknown>) =>
					codeOf(async () => {
						const server = await startTlsServer(engine, tls);
						await withTimeout(server.close(), WAIT_MS, "server close");
					});
				return {
					caPem: await start({ caPem: nativeTls.certPem }),
					serverName: await start({ serverName: "example.test" }),
					emptyCaPem: await start({ caPem: "" }),
				};
			},
		},
	];
}

/**
 * SPEC's `CommonSession` members on the engine's own client session and on the
 * server's session, and the server's `draining` after the client drains.
 */
async function sessionMembers(engine: Engine) {
	const pair = await rootPair(engine, {}, {}, true);
	try {
		const client = pair.client as unknown as Record<string, unknown> & {
			drain(): unknown;
		};
		const server = pair.session as unknown as Record<string, unknown>;
		const read = (session: Record<string, unknown>) => ({
			id:
				typeof session.id === "string" && session.id.length > 0
					? "non-empty string"
					: session.id,
			peer: typeof session.peer,
			has0Rtt: session.has0Rtt,
			accepted0Rtt: session.accepted0Rtt,
			handshakeConfirmed: session.handshakeConfirmed,
			ready: session.ready instanceof Promise,
			closed: session.closed instanceof Promise,
			draining: session.draining instanceof Promise,
		});
		const out: Record<string, unknown> = {
			client: read(client),
			server: read(server),
		};
		client.drain();
		out.serverDraining = await withTimeout(
			(server.draining as Promise<void>).then(() => "resolved"),
			WAIT_MS,
			"server draining",
		);
		return out;
	} finally {
		await pair.close();
	}
}

/**
 * The 0-RTT members of a server session read for the first time after the
 * session ended, client and server: they keep what they said while it was
 * open (without 0-RTT: false, false, true).
 */
async function sessionMembersAfterEnd(engine: Engine) {
	const pair = await rootPair(engine, {}, {}, true);
	try {
		const client = pair.client as unknown as Record<string, unknown> & {
			close(): unknown;
			closed: Promise<unknown>;
		};
		const server = pair.session as unknown as Record<string, unknown> & {
			closed: Promise<unknown>;
		};
		client.close();
		await withTimeout(client.closed, WAIT_MS, "client closed");
		await withTimeout(server.closed, WAIT_MS, "server closed");
		const read = (session: Record<string, unknown>) => ({
			has0Rtt: session.has0Rtt,
			accepted0Rtt: session.accepted0Rtt,
			handshakeConfirmed: session.handshakeConfirmed,
		});
		return { client: read(client), server: read(server) };
	} finally {
		await pair.close();
	}
}

const invalidArgument = {
	error: { code: "E_INVALID_ARGUMENT", message: expect.any(String) },
};
const invalidClose = Object.fromEntries(
	[...BAD_CLOSE_VALUES, ...BAD_REASONS].map(([label]) => [
		label,
		invalidArgument,
	]),
);

// Independent accepted points from SPEC.md, “Accepted limit ranges”.
const allowedLimits: Record<string, number[]> = {
	maxSessions: [1],
	maxHandshakesInFlight: [1],
	maxDatagramSize: [1, 1200],
	maxStreamsPerSessionBidi: [0, 1, 65536],
	maxStreamsPerSessionUni: [0, 1, 65536],
	maxStreamsGlobal: [0, 1],
	maxQueuedBytesGlobal: [1, 4294967295],
	maxQueuedBytesPerSession: [1],
	maxQueuedBytesPerStream: [1],
	backpressureTimeoutMs: [100, 2147483647],
	handshakeTimeoutMs: [100, 2147483647],
	idleTimeoutMs: [1000, 2147483647],
};

const cases: OptionCase[] = [
	{
		name: "the client and server sessions carry every CommonSession member, and a client drain() resolves the server session's draining",
		run: sessionMembers,
		expected: {
			...Object.fromEntries(
				["client", "server"].map((side) => [
					side,
					{
						id: "non-empty string",
						peer: "object",
						has0Rtt: false,
						accepted0Rtt: false,
						handshakeConfirmed: true,
						ready: true,
						closed: true,
						draining: true,
					},
				]),
			),
			serverDraining: "resolved",
		},
	},
	{
		name: "the 0-RTT members of client and server sessions read first after the session ended keep their values",
		run: sessionMembersAfterEnd,
		expected: Object.fromEntries(
			["client", "server"].map((side) => [
				side,
				{ has0Rtt: false, accepted0Rtt: false, handshakeConfirmed: true },
			]),
		),
	},
	{
		name: "a server congestionControl outside the three W3C values is refused the same way",
		async run(engine) {
			const out: Record<string, Outcome> = {};
			for (const value of [5, true, {}, [], "bbr", "throughput"]) {
				out[JSON.stringify(value)] = await rootServerWith(engine, {
					congestionControl: value,
				});
			}
			return out;
		},
		expected: {
			...Object.fromEntries(
				[5, true, {}, [], "bbr"].map((value) => [
					JSON.stringify(value),
					{
						error: {
							code: "E_INVALID_ARGUMENT",
							message: `E_INVALID_ARGUMENT: congestionControl must be "default", "throughput", or "low-latency", got "${String(value)}"`,
						},
					},
				]),
			),
			'"throughput"': { ok: "accepted" },
		},
	},
	{
		name: "a server option set to null is refused naming it, never read as omitted",
		async run(engine) {
			const out: Record<string, Outcome> = {};
			for (const [path, extra] of NULL_SERVER_OPTIONS) {
				out[path] = await rootServerWith(engine, extra);
			}
			return out;
		},
		expected: Object.fromEntries(
			NULL_SERVER_OPTIONS.map(([path]) => [
				path,
				{
					error: {
						code: "E_INVALID_ARGUMENT",
						message: `E_INVALID_ARGUMENT: ${path} must not be null`,
					},
				},
			]),
		),
	},
	{
		name: "a facade wrapping a session refuses a non-boolean strictW3CErrors",
		run: (engine) =>
			withRig(engine, {}, async (rig) => {
				const refused: Record<string, Outcome> = {};
				for (const value of [1, "yes", null]) {
					refused[String(value)] = await outcome(async () => {
						await rig.wrapSession({ strictW3CErrors: value });
						return "wrapped";
					});
				}
				return refused;
			}),
		expected: Object.fromEntries(
			["1", "yes", "null"].map((key) => [
				key,
				{
					error: {
						code: "E_INVALID_ARGUMENT",
						message: "E_INVALID_ARGUMENT: strictW3CErrors must be a boolean",
					},
				},
			]),
		),
	},
	{
		name: "a facade wrapping a session refuses connect-time options and reports the session's own congestion control",
		run: (engine) =>
			withRig(engine, {}, async (rig) => {
				const refused: Record<string, Outcome> = {};
				for (const [key, value] of CONNECT_TIME_OPTIONS) {
					refused[key] = await outcome(async () => {
						await rig.wrapSession({ [key]: value });
						return "wrapped";
					});
				}
				const wrapped = await rig.wrapSession({
					strictW3CErrors: false,
					datagramsReadableType: "bytes",
					notAnOption: 1,
				});
				return {
					refused,
					congestionControl: wrapped.congestionControl,
				};
			}),
		expected: {
			refused: Object.fromEntries(
				CONNECT_TIME_OPTIONS.map(([key]) => [
					key,
					{
						error: {
							code: "E_INVALID_ARGUMENT",
							message: `E_INVALID_ARGUMENT: ${key} cannot apply to an existing session; pass it when connecting`,
						},
					},
				]),
			),
			congestionControl: "throughput",
		},
	},
	{
		name: "LIMIT_RANGES: every limits field accepts and refuses the same values",
		expected: Object.fromEntries(
			LIMIT_RANGES.flatMap(({ key, values }) =>
				values.map((value) => [
					`${key}=${value}`,
					allowedLimits[key]?.includes(value)
						? { ok: "accepted" }
						: invalidArgument,
				]),
			),
		),
		async run(engine) {
			const results: Record<string, Outcome> = {};
			for (const { key, values, base } of LIMIT_RANGES) {
				for (const value of values) {
					results[`${key}=${value}`] = await rootServerAccepts(engine, {
						...base,
						[key]: value,
					});
				}
			}
			return results;
		},
	},
	{
		name: "server session close(closeInfo) refuses malformed arguments",
		expected: {
			results: { ...invalidClose, "not an object": invalidArgument },
			stillOpen: "pending",
			closed: { code: 42, reason: "bye" },
		},
		async run(engine) {
			return withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				const results: Record<string, Outcome> = {};
				for (const [label, code] of BAD_CLOSE_VALUES) {
					results[label] = await outcome(() =>
						session.close({ code } as { code: number }),
					);
				}
				for (const [label, reason] of BAD_REASONS) {
					results[label] = await outcome(() =>
						session.close({ reason } as { reason: string }),
					);
				}
				results["not an object"] = await outcome(() =>
					session.close("bye" as unknown as { code: number }),
				);
				const stillOpen = await settledWithin(session.closed, 100);
				session.close({ code: 42, reason: "bye" });
				const closed = await withTimeout(session.closed, WAIT_MS, "closed");
				client.close();
				return { results, stillOpen, closed };
			});
		},
	},
	{
		name: "client W3C close(closeInfo) refuses malformed arguments",
		expected: {
			results: invalidClose,
			stillOpen: "pending",
			closed: { closeCode: 7, reason: "done" },
		},
		async run(engine) {
			return withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				await rig.session();
				const results: Record<string, Outcome> = {};
				for (const [label, closeCode] of BAD_CLOSE_VALUES) {
					results[label] = await outcome(() =>
						client.close({ closeCode } as { closeCode: number }),
					);
				}
				for (const [label, reason] of BAD_REASONS) {
					results[label] = await outcome(() =>
						client.close({ reason } as { reason: string }),
					);
				}
				const stillOpen = await settledWithin(client.closed, 100);
				client.close({ closeCode: 7, reason: "done" });
				const closed = await withTimeout(client.closed, WAIT_MS, "closed");
				return { results, stillOpen, closed };
			});
		},
	},
	{
		name: 'closed reports reason "" when no reason was given',
		expected: {
			serverClose: {
				server: { code: 5, reason: "" },
				client: { closeCode: 5, reason: "" },
			},
			clientClose: {
				server: { code: 6, reason: "" },
				client: { closeCode: 6, reason: "" },
			},
		},
		async run(engine) {
			const serverClose = await withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				session.close({ code: 5 });
				return {
					server: await withTimeout(session.closed, WAIT_MS, "server closed"),
					client: await withTimeout(client.closed, WAIT_MS, "client closed"),
				};
			});
			const clientClose = await withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				client.close({ closeCode: 6, reason: "" });
				return {
					server: await withTimeout(session.closed, WAIT_MS, "server closed"),
					client: await withTimeout(client.closed, WAIT_MS, "client closed"),
				};
			});
			return { serverClose, clientClose };
		},
	},
	{
		name: "session metricsSnapshot keeps its last counters after close",
		expected: {
			before: { datagramsOut: 3, streamsActive: 1 },
			after: {
				datagramsIn: 0,
				datagramsOut: 3,
				streamsActive: 0,
				streamsIdle: 0,
				streamWriteWaitCount: 0,
				streamWriteTimeoutCount: 0,
				queuedBytes: 0,
			},
		},
		async run(engine) {
			return withRig(engine, {}, async (rig) => {
				await rig.open();
				const session = await rig.session();
				for (let i = 0; i < 3; i++) {
					await session.sendDatagram(Uint8Array.of(i));
				}
				const stream = await session.createBidirectionalStream();
				const writer = stream.writable.getWriter();
				await writer.write(Uint8Array.of(1, 2, 3));
				writer.releaseLock();
				// queuedBytes before close depends on how far the write has
				// flushed, so only the settled fields are compared there.
				const { datagramsOut, streamsActive } = session.metricsSnapshot();
				session.close({ code: 1 });
				await withTimeout(session.closed, WAIT_MS, "server closed");
				return {
					before: { datagramsOut, streamsActive },
					after: session.metricsSnapshot(),
				};
			});
		},
	},
	{
		name: "createServer accepts IP literals only for host",
		expected: {
			"not an ip": invalidArgument,
			localhost: invalidArgument,
			"1.2.3": invalidArgument,
			"fe80::1%en0": invalidArgument,
			"[::1]": { ok: "::1" },
		},
		async run(engine) {
			const results: Record<string, Outcome> = {};
			for (const host of ["not an ip", "localhost", "1.2.3", "fe80::1%en0"]) {
				results[host] = await outcome(() =>
					withRig(engine, { host }, async () => "accepted"),
				);
			}
			results["[::1]"] = await outcome(() =>
				withRig(
					engine,
					{ host: "[::1]" },
					async (rig) => rig.server.address.host,
				),
			);
			return results;
		},
	},
	{
		name: "WebTransportLike adapters expose getStats with the shared fields",
		expected: {
			bytesSent: "number",
			bytesReceived: "number",
			packetsSent: "number",
			packetsReceived: "number",
		},
		async run(engine) {
			return withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const like =
					client instanceof WebTransport
						? nativeToWebTransportLike(client)
						: wasmToWebTransportLike(client);
				if (typeof like.getStats !== "function") return "no getStats";
				const stats = await withTimeout(like.getStats(), WAIT_MS, "getStats");
				return Object.fromEntries(
					(
						[
							"bytesSent",
							"bytesReceived",
							"packetsSent",
							"packetsReceived",
						] as const
					).map((key) => [key, typeof stats[key]]),
				);
			});
		},
	},
	{
		name: "/portable binds loopback when host is omitted",
		expected: { host: "127.0.0.1" },
		async run(engine) {
			return withRig(engine, { host: undefined }, async (rig) => ({
				host: rig.server.address.host,
			}));
		},
	},
	...[false, true].map(
		(strict): OptionCase => ({
			name: `every facade failure carries its E_* code and, with strictW3CErrors ${strict ? "on" : "off"}, the name SPEC's mapping table gives that code`,
			expected: expectedFacadeErrorShapes(strict),
			run: (engine) => facadeErrorShapes(engine, strict),
		}),
	),
	...tlsArgumentCases(),
];

describe.skipIf(!wasmAvailable)("engine parity (native vs wasm)", () => {
	for (const field of ["maxQueuedBytesGlobal", "maxQueuedBytesPerSession"]) {
		test(`zero ${field} is native-only because WASM requires ordered byte limits`, async () => {
			const limits = {
				maxQueuedBytesPerSession: 1,
				maxQueuedBytesPerStream: 1,
				[field]: 0,
			};
			expect(await rootServerAccepts("native", limits)).toStrictEqual({
				ok: "accepted",
			});
			expect(await rootServerAccepts("wasm", limits)).toMatchObject({
				error: { code: "E_INVALID_ARGUMENT" },
			});
		});
	}
	for (const c of cases) {
		test(c.name, async () => {
			const native = await c.run("native");
			const wasm = await c.run("wasm");
			expect(wasm).toStrictEqual(native);
			expect(native).toStrictEqual(c.expected);
		}, 30_000);
	}
});

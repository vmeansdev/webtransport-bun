// Freezes the three-surface public API model for 1.0:
//
//   root        native, Node-API server/client API (sync createServer)
//   ./wasm      async WASM/IWA API, backend-specific extensions allowed
//   ./portable  the common async server/session subset both backends implement
//
// Two kinds of assertion live here. The `type _Assert*` aliases are checked by
// `tsc --noEmit` and the focused compiler probe; the `test(...)` blocks check the same
// contract at runtime, on a real session from each backend, because a
// structural type says nothing about what the object actually does.

import { describe, expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import * as rootSurface from "../../src/index.js";
import { INTERNAL_METRIC_KEYS } from "../../src/native/server/server-internals.js";
import type {
	PortableLimits,
	PortableServer,
	PortableServerSession,
} from "../../src/portable.js";
import * as portableSurface from "../../src/portable.js";
import * as sinkReaderSurface from "../../src/sink-reader.js";
import type { WasmLimitsOptions } from "../../src/wasm/api.js";
import { connectWasm } from "../../src/wasm/api.js";
import type { WasmServerSession } from "../../src/wasm/server/wasm-server-session.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import * as wasmSurface from "../../src/wasm.js";
import { generateLocalhostCert } from "../helpers/certs.js";
import { nextWithTimeout, withTimeout } from "../helpers/harness.js";
import { openWTWithRetry } from "../helpers/network.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const packageJson = JSON.parse(
	readFileSync(
		fileURLToPath(new URL("../../package.json", import.meta.url)),
		"utf8",
	),
) as { exports: Record<string, unknown> };

// --- compile-time half of the contract ------------------------------------

type Assert<T extends true> = T;
type Not<T extends boolean> = T extends true ? false : true;
type Extends<A, B> = A extends B ? true : false;
type HasKey<T, K extends PropertyKey> = K extends keyof T ? true : false;

// Both adapters must satisfy the common session contract structurally.
type _AssertWasmSessionIsPortable = Assert<
	Extends<WasmServerSession, PortableServerSession>
>;

// The portable entrypoint must return the common server contract.
type _AssertPortableServer = Assert<
	Extends<
		Awaited<ReturnType<typeof portableSurface.createServer>>,
		PortableServer
	>
>;

// Backend-specific capabilities must stay off the common contract. `goAway()`
// is native-only on purpose: the wasm h3 module has no control-stream GOAWAY
// handling, so promising it here would be a lie the type system would enforce.
type _AssertNoGoAwayOnPortable = Assert<
	Not<HasKey<PortableServerSession, "goAway">>
>;
// `/portable` takes the module the documented `/wasm` loaders return, while
// its own option type keeps the raw wasm-bindgen ABI off the stable surface.
type _AssertLoadedModuleIsPortable = Assert<
	Extends<
		Awaited<ReturnType<typeof wasmSurface.loadWasmModule>>,
		portableSurface.PortableWasmModule
	>
>;
type _AssertWebModuleIsPortable = Assert<
	Extends<
		Awaited<ReturnType<typeof wasmSurface.loadWasmWebModule>>,
		NonNullable<portableSurface.PortableCreateServerOptions["wasmModule"]>
	>
>;
type _AssertPortableModuleIsOpaque = Assert<
	Not<HasKey<portableSurface.PortableWasmModule, "wt_new_endpoint">>
>;
type _AssertNoUnwrapOnPortable = Assert<
	Not<HasKey<PortableServerSession, "unwrap">>
>;
// `sendDatagramBatch()` is native-only for the same reason batched *receiving*
// is: it exists to amortize the N-API crossing, and wasm has none.
type _AssertNoSendDatagramBatchOnPortable = Assert<
	Not<HasKey<PortableServerSession, "sendDatagramBatch">>
>;
// ...and it is genuinely on the native session, so the assertion above is a
// statement about the portable surface rather than about a method nobody has.
type _AssertSendDatagramBatchOnNative = Assert<
	Extends<
		rootSurface.ServerSession,
		{ sendDatagramBatch(datagrams: readonly Uint8Array[]): unknown }
	>
>;
type _AssertNoGetStatsOnPortable = Assert<
	Not<HasKey<PortableServerSession, "getStats">>
>;

// Raw attribution stages are available only through the explicitly internal
// native connection snapshot. They must not silently become W3C getStats()
// fields, whose supported contract remains unchanged.
type RawDatagramStageKeys =
	| "datagramFramesSent"
	| "datagramFramesReceived"
	| "udpDatagramsSent"
	| "udpDatagramsReceived";
type _AssertRawStagesOnInternalSnapshot = Assert<
	HasKey<rootSurface.QuicConnectionStats, RawDatagramStageKeys>
>;
type _AssertRawStagesOffPublicGetStats = Assert<
	Not<
		HasKey<
			Awaited<ReturnType<rootSurface.WebTransport["getStats"]>>,
			RawDatagramStageKeys
		>
	>
>;

// The portable server exposes no native-only lifecycle knobs (cert rotation,
// SNI, congestion control all live on the root `WebTransportServer`).
type _AssertNoUpdateCertOnPortable = Assert<
	Not<HasKey<PortableServer, "updateCert">>
>;

// `sendDatagramMirror()` is native-only for the same reason batched sending is:
// its entire content is amortizing a Node-API crossing wasm does not have, and
// wasm has no session registry to fan out through. See PARITY_MATRIX.md §3.
type _AssertNoSendDatagramMirrorOnPortable = Assert<
	Not<HasKey<PortableServer, "sendDatagramMirror">>
>;
// ...and it is genuinely on the native root server, so the assertion above is a
// statement about the portable surface rather than about a method nobody has.
type _AssertSendDatagramMirrorOnNative = Assert<
	Extends<
		rootSurface.WebTransportServer,
		{
			sendDatagramMirror(
				targets: readonly string[],
				payload: Uint8Array,
			): unknown;
		}
	>
>;

// The paced mirror and its report reader are additive members of the same
// native-only family, and native-only for the same reason: both are about the
// egress pacer's schedule and the session registry it fans out through, neither
// of which wasm has. Added rather than substituted — `sendDatagramMirror` above
// keeps its own assertions, because the paced API exists precisely so that one
// does not change.
type _AssertNoPacedMirrorOnPortable = Assert<
	Not<HasKey<PortableServer, "sendDatagramMirrorPaced">>
>;
type _AssertNoReadMirrorReportsOnPortable = Assert<
	Not<HasKey<PortableServer, "readMirrorReports">>
>;
type _AssertPacedMirrorOnNative = Assert<
	Extends<
		rootSurface.WebTransportServer,
		{
			sendDatagramMirrorPaced(
				targets: readonly string[],
				payload: Uint8Array,
			): unknown;
			readMirrorReports(max?: number): unknown;
		}
	>
>;
type _AssertNoReflectorOnPortable = Assert<
	Not<HasKey<PortableServer, "setDatagramReflector">>
>;
// The datagram reflector is excluded from the 1.0 surface altogether: it is a
// capacity-campaign instrument, reachable only through the unstable
// `__TESTING__.serverInternals(server)` accessor. Off the native root server
// too, not just off the portable one.
type _AssertNoReflectorOnNative = Assert<
	Not<HasKey<rootSurface.WebTransportServer, "setDatagramReflector">>
>;

// Explicit QUIC flow-control windows are native-only (PARITY_MATRIX.md §3):
// they configure quinn's transport, which the wasm backend does not expose. They
// are on the root `LimitsOptions` (server and client), and on neither the wasm
// limits nor the portable ones.
type QuicWindowKeys = "streamReceiveWindow" | "receiveWindow" | "sendWindow";
type _AssertQuicWindowsOnNativeLimits = Assert<
	HasKey<rootSurface.LimitsOptions, QuicWindowKeys>
>;
type _AssertNoQuicWindowsOnWasmLimits = Assert<
	Not<HasKey<WasmLimitsOptions, QuicWindowKeys>>
>;
type _AssertNoQuicWindowsOnPortableLimits = Assert<
	Not<HasKey<PortableLimits, QuicWindowKeys>>
>;
type _AssertQuicWindowsOptional = Assert<
	Extends<
		Record<string, never>,
		Pick<rootSurface.LimitsOptions, QuicWindowKeys>
	>
>;

// The native stream sink's E_SINK_* codes are on the ErrorCode union, as an
// experimental subset: present for programmatic matching, but not under the
// stable-code promise (SPEC.md, "Experimental surfaces").
const EXPERIMENTAL_SINK_CODES = [
	"E_SINK_ACTIVE",
	"E_SINK_ALREADY_OPEN",
	"E_SINK_BAD_BUFFER",
	"E_SINK_BAD_OPTIONS",
	"E_SINK_CLOSED",
	"E_SINK_FRAME_FAULT",
	"E_SINK_INTERNAL",
	"E_SINK_LIMIT",
	"E_SINK_OVERSIZED",
	"E_SINK_READ_ACTIVE",
	"E_SINK_STALLED",
] as const satisfies readonly rootSurface.ExperimentalSinkErrorCode[];
type _AssertSinkCodesOnErrorCode = Assert<
	Extends<rootSurface.ExperimentalSinkErrorCode, rootSurface.ErrorCode>
>;
type _AssertSinkCodeListComplete = Assert<
	Extends<
		rootSurface.ExperimentalSinkErrorCode,
		(typeof EXPERIMENTAL_SINK_CODES)[number]
	>
>;

// Every public `MetricsSnapshot` key, listed once. `satisfies` makes this
// exhaustive in both directions at compile time: a key added to the type and
// not here, or listed here and not on the type, fails `tsc --noEmit`. The
// runtime test below then proves the native snapshot emits nothing outside it.
const TYPED_METRICS_KEYS = {
	nowMs: true,
	sessionsActive: true,
	sessionTasksActive: true,
	streamTasksActive: true,
	handshakesInFlight: true,
	streamsActive: true,
	datagramsIn: true,
	datagramsOut: true,
	datagramsDropped: true,
	datagramsDroppedRateLimited: true,
	datagramsDroppedTooLarge: true,
	datagramsDroppedQueueGlobal: true,
	datagramsDroppedQueueSession: true,
	datagramsDroppedTransportBuffer: true,
	datagramsSkippedQueueFull: true,
	queuedBytesGlobal: true,
	backpressureWaitCount: true,
	backpressureTimeoutCount: true,
	streamWriteWaitCount: true,
	streamWriteTimeoutCount: true,
	datagramSendsAsync: true,
	datagramMirrorCalls: true,
	datagramMirrorTargets: true,
	datagramMirrorPacedCalls: true,
	datagramMirrorPacedTargets: true,
	mirrorReportsDropped: true,
	rateLimitedCount: true,
	limitExceededCount: true,
	sniCertSelections: true,
	defaultCertSelections: true,
	unknownSniRejectedCount: true,
	nativeSessionRegistryEntries: true,
	nativeTrackedTasks: true,
	nativeRateLimitEntries: true,
	nativeBidiHandlesLive: true,
	nativeUniSendHandlesLive: true,
	nativeUniRecvHandlesLive: true,
	nativeAsyncOpsPending: true,
	sinksActive: true,
	sinkDroppedRecords: true,
	streamsAbandoned: true,
	sessionsClosedByIdle: true,
	sessionsClosedByReap: true,
	sessionsClosedOther: true,
	handshakeLatency: true,
	datagramEnqueueLatency: true,
	streamOpenLatency: true,
} as const satisfies Record<keyof rootSurface.MetricsSnapshot, true>;
type _AssertTypedMetricsKeysExact = Assert<
	Extends<keyof rootSurface.MetricsSnapshot, keyof typeof TYPED_METRICS_KEYS>
>;

// --- the frozen export sets -----------------------------------------------

const ROOT_EXPORTS = [
	"DEFAULT_LIMITS",
	"DEFAULT_RATE_LIMITS",
	"E_BACKPRESSURE_TIMEOUT",
	"E_HANDSHAKE_TIMEOUT",
	"E_INTERNAL",
	"E_INVALID_ARGUMENT",
	"E_LIMIT_EXCEEDED",
	"E_QUEUE_FULL",
	"E_RATE_LIMITED",
	"E_SERVER_CLOSING",
	"E_SESSION_CLOSED",
	"E_SESSION_IDLE_TIMEOUT",
	"E_STOP_SENDING",
	"E_STREAM_RESET",
	"E_TLS",
	"E_UNSUPPORTED_ARGUMENT",
	"METRICS_PREFIX",
	// The native stream sink's Worker-side consumer (RFC_STREAM_SINK).
	// Additive (semver-minor); also reachable via the "./sink-reader"
	// subpath for workers that must not load native code.
	"SinkReader",
	"WT_RESET",
	"WT_STOP_SENDING",
	"WebTransport",
	"WebTransportError",
	"WebTransportSendGroup",
	"clientPoolMetricsSnapshot",
	"connect",
	"createServer",
	// The QUIC-LB connection-ID decoders. Added deliberately, as an additive
	// (semver-minor) widening of the native surface rather than a reshaping of
	// it: they are the balancer's half of the `quicLb` server option, and a
	// balancer cannot reach them anywhere else — the package's `exports` map is
	// pinned to exactly four subpaths by the test below, so a module that is
	// not re-exported from one of them is unreachable for consumers.
	"decodeQuicLbConfigRotation",
	"decodeQuicLbServerId",
	"exportTicketVault",
	"importTicketVault",
	"metricsToPrometheus",
	"nativeToWebTransportLike",
	// Opens a native read sink on a stream (RFC_STREAM_SINK). Additive
	// (semver-minor) like the QUIC-LB decoders above.
	"openReadSink",
	// Ships with the two decoders above and for the same reason: a balancer
	// reading a connection ID gets its LENGTH from configuration, never from
	// the wire, so the decoders are only usable alongside the function that
	// computes it. Additive (semver-minor) like they were.
	"quicLbCidLength",
	"releaseNativeMemory",
	"toWebTransport",
];

const WASM_EXPORTS = [
	"DEFAULT_WASM_LIMITS",
	"DEFAULT_WASM_RATE_LIMITS",
	"DirectSocketsUdpTransport",
	"FileTicketStoreHost",
	"InMemoryRelay",
	"IndexedDBTicketStoreHost",
	"MemoryTicketStoreHost",
	"WasmCertRotator",
	"WasmServerSession",
	"WasmTransportManager",
	"WasmWebTransport",
	"WasmWebTransportSendGroup",
	"connectWasm",
	"connectWasmUnified",
	"createIwaServer",
	"createServer",
	"createUnifiedClient",
	"createW3CMappedError",
	"createWasmServer",
	"generateCert",
	"isWasmRuntime",
	"loadWasmModule",
	"loadWasmWebModule",
	"normalizeW3CBrowserName",
	"normalizeWasmEndpointOptions",
	"selectBackend",
	"serveOverUdp",
	"serverCertificateHashes",
	"toWasmServerSession",
	"validateW3CClientOptions",
	"validateWasmWebTransportOptions",
	"wasmClientPoolMetricsSnapshot",
];

const PORTABLE_EXPORTS = ["createServer"];

/** Member name -> the `typeof` every backend must report for it. */
const SESSION_CONTRACT: Record<string, "string" | "object" | "function"> = {
	id: "string",
	peer: "object",
	ready: "object",
	closed: "object",
	incomingBidirectionalStreams: "object",
	incomingUnidirectionalStreams: "object",
	close: "function",
	drain: "function",
	sendDatagram: "function",
	incomingDatagrams: "function",
	createBidirectionalStream: "function",
	createUnidirectionalStream: "function",
	metricsSnapshot: "function",
};

const METRICS_FIELDS = [
	"datagramsIn",
	"datagramsOut",
	"queuedBytes",
	"streamWriteTimeoutCount",
	"streamWriteWaitCount",
	"streamsActive",
	"streamsIdle",
];

/** Capabilities that must never leak onto the common session contract. */
const BACKEND_ONLY_SESSION_MEMBERS = ["goAway", "unwrap", "getStats"];

/**
 * Native-only *server* members must be absent in fact, not merely absent from
 * the type. Both adapters build an explicit object literal, so a leak here
 * means a projection turned into a spread.
 */
function assertServerContract(server: PortableServer): void {
	const bag = server as unknown as Record<string, unknown>;
	expect(bag.sendDatagramMirror).toBeUndefined();
	expect(bag.sendDatagramMirrorPaced).toBeUndefined();
	expect(bag.readMirrorReports).toBeUndefined();
	expect(bag.updateCert).toBeUndefined();
	expect(bag.setDatagramReflector).toBeUndefined();
}

function assertSessionContract(session: PortableServerSession): void {
	const bag = session as unknown as Record<string, unknown>;
	for (const [member, kind] of Object.entries(SESSION_CONTRACT)) {
		expect(`${member} is ${typeof bag[member]}`).toBe(`${member} is ${kind}`);
	}
	expect(session.ready).toBeInstanceOf(Promise);
	expect(session.closed).toBeInstanceOf(Promise);
	expect(session.incomingBidirectionalStreams).toBeInstanceOf(ReadableStream);
	expect(session.incomingUnidirectionalStreams).toBeInstanceOf(ReadableStream);
	expect(session.id.length).toBeGreaterThan(0);
	expect(typeof session.peer.ip).toBe("string");
	expect(typeof session.peer.port).toBe("number");

	const metrics = session.metricsSnapshot();
	expect(Object.keys(metrics).sort()).toEqual(METRICS_FIELDS);
	for (const field of METRICS_FIELDS) {
		expect(typeof (metrics as unknown as Record<string, unknown>)[field]).toBe(
			"number",
		);
	}

	// Native-only members must be absent in fact, not merely absent from the
	// type: the native adapter projects the session member by member, and a
	// projection that leaked one would make the portable surface backend-shaped.
	expect(bag.sendDatagramBatch).toBeUndefined();
	expect(bag.goAway).toBeUndefined();

	// One datagram consumer per session: repeated calls hand back the same
	// iterable rather than a second view racing for the same source.
	expect(session.incomingDatagrams()).toBe(session.incomingDatagrams());
}

/** Datagrams a live peer pushes at the server, in the order given. */
const DATAGRAM_BURST = 8;
/**
 * Both live sessions run over loopback against a local in-process server and
 * deliver all 8. The floor absorbs two losses so an unlucky run cannot flake,
 * and still fails a backend that drops most of a burst.
 */
const MIN_DATAGRAMS_DELIVERED = 6;
// Leave room for setup, the loss probe and a separate termination deadline.
const PORTABLE_SESSION_TEST_MS = 20_000;

/**
 * The COMMON half of the narrowed `/portable` incoming-datagram contract, run
 * on a live session of each backend: one memoized single-consumer iterable,
 * `Uint8Array` items delivered one per yield, and this backend's own receive
 * order preserved.
 *
 * What it deliberately does not assert is hidden buffering — how deep either
 * backend reads ahead, and how much of a close-time backlog survives. Native
 * batches its Node-API reads and wasm does not, so those numbers differ by
 * design; the native depth is pinned in the Task 3 batch tests instead. Loss is
 * tolerated here too, because this is an unreliable transport.
 */
async function assertIncomingDatagramFlow(
	session: PortableServerSession,
	send: (payload: Uint8Array) => Promise<void>,
): Promise<AsyncIterator<Uint8Array>> {
	const iterable = session.incomingDatagrams();
	expect(iterable).toBe(session.incomingDatagrams());
	expect(typeof iterable[Symbol.asyncIterator]).toBe("function");
	const iterator = iterable[Symbol.asyncIterator]();

	for (let id = 0; id < DATAGRAM_BURST; id += 1) {
		await send(new Uint8Array([id]));
	}

	const ids: number[] = [];
	while (ids.length < DATAGRAM_BURST) {
		let elapsed = false;
		const next = await nextWithTimeout(
			iterator,
			5000,
			"portable incoming datagram",
			() => {
				elapsed = true;
			},
		).catch((error: unknown) => {
			if (!elapsed) throw error;
			return null;
		});
		// Only the probe's deadline indicates possible loss. The peer has
		// not closed yet, so early EOF or an iterator rejection is a failure.
		if (next === null) break;
		expect(next.done).not.toBe(true);
		// One item per yield — a batched backend must not surface its batch.
		expect(next.value).toBeInstanceOf(Uint8Array);
		expect((next.value as Uint8Array).length).toBe(1);
		const id = (next.value as Uint8Array)[0] as number;
		expect(id).toBeLessThan(DATAGRAM_BURST);
		ids.push(id);
	}

	expect(ids.length).toBeGreaterThanOrEqual(MIN_DATAGRAMS_DELIVERED);
	expect(new Set(ids).size).toBe(ids.length);
	expect([...ids].sort((a, b) => a - b)).toEqual(ids);
	return iterator;
}

/**
 * Bounded termination: once the session is closed the iterable ends, and every
 * item it yields on the way out is still a `Uint8Array`. The count of those
 * trailing items is per-backend buffering and is intentionally not asserted.
 */
async function assertIncomingDatagramsTerminate(
	iterator: AsyncIterator<Uint8Array>,
): Promise<void> {
	let done = false;
	for (let step = 0; step < DATAGRAM_BURST * 4 && !done; step += 1) {
		const next = await nextWithTimeout(
			iterator,
			5000,
			"portable incoming datagram termination",
		);
		if (next.done) done = true;
		else expect(next.value).toBeInstanceOf(Uint8Array);
	}
	expect(done).toBe(true);
}

describe("three-surface public API model", () => {
	test("the package exports exactly the documented subpaths", () => {
		// "./sink-reader" ships the Worker-side sink consumer without any
		// native loading (RFC_STREAM_SINK §3) — additive, semver-minor.
		expect(Object.keys(packageJson.exports).sort()).toEqual([
			".",
			"./portable",
			"./sink-reader",
			"./wasm",
		]);
	});

	test("the native root surface is frozen", () => {
		// __TESTING__ is the one tolerated non-public name on the root module:
		// an explicitly unstable bag of test seams (see SPEC's semver section).
		// It is excluded from the frozen list so reshaping or deleting it is
		// NOT a semver-major event, and pinned here so nothing else sneaks in.
		const names = Object.keys(rootSurface).sort();
		const extras = names.filter((name) => !ROOT_EXPORTS.includes(name));
		expect(extras).toEqual(["__TESTING__"]);
		expect(names.filter((name) => name !== "__TESTING__")).toEqual(
			ROOT_EXPORTS,
		);
	});

	test("the /wasm surface is frozen", () => {
		expect(Object.keys(wasmSurface).sort()).toEqual(WASM_EXPORTS);
	});

	test("the experimental /sink-reader surface is frozen", () => {
		// The fourth entrypoint: the native-free Worker half of the stream sink.
		expect(Object.keys(sinkReaderSurface).sort()).toEqual(["SinkReader"]);
		expect(sinkReaderSurface.SinkReader).toBe(rootSurface.SinkReader);
	});

	test("the /portable surface is the common subset, and only that", () => {
		expect(Object.keys(portableSurface).sort()).toEqual(PORTABLE_EXPORTS);
	});

	test("native-only APIs stay on the root surface", () => {
		// Node-API memory release, the ticket vault, and the Node-stream client
		// have no wasm or portable equivalent and must not appear to have one.
		for (const nativeOnly of [
			"releaseNativeMemory",
			"exportTicketVault",
			"importTicketVault",
			"connect",
			"metricsToPrometheus",
		]) {
			expect(ROOT_EXPORTS).toContain(nativeOnly);
			expect(WASM_EXPORTS).not.toContain(nativeOnly);
			expect(PORTABLE_EXPORTS).not.toContain(nativeOnly);
		}
	});

	test("the root createServer returns a bound server synchronously", async () => {
		const server = rootSurface.createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			expect(server).not.toBeInstanceOf(Promise);
			expect(server.address.port).toBeGreaterThan(0);
		} finally {
			await server.close();
		}
	});

	test.skipIf(!wasmAvailable)(
		"the wasm createServer returns a promise of a bound server",
		async () => {
			const relay = new InMemoryRelay();
			const address = { address: "127.0.0.1", port: 4732 };
			const opening = wasmSurface.createServer({
				host: address.address,
				port: address.port,
				tls: { allowSelfSigned: true },
				wasm,
				bind: async () => relay.endpoint(address),
				onSession: () => {},
			});
			const server = await opening;
			try {
				expect(opening).toBeInstanceOf(Promise);
				expect(server.address.port).toBe(address.port);
			} finally {
				await server.close();
			}
		},
	);
});

describe("experimental sink error codes", () => {
	test("every E_SINK_* code the sink can produce is on the ErrorCode union", () => {
		// Drift guard: a new sink code in the TypeScript or native sources must
		// be added to the union (and this list) before it can ship.
		const roots = [
			new URL("../../src/", import.meta.url),
			new URL("../../../../crates/core/src/", import.meta.url),
			new URL("../../../../crates/native/src/", import.meta.url),
		];
		const found = new Set<string>();
		const walk = (dir: URL) => {
			for (const entry of readdirSync(dir, { withFileTypes: true })) {
				const child = new URL(
					entry.isDirectory() ? `${entry.name}/` : entry.name,
					dir,
				);
				if (entry.isDirectory()) {
					walk(child);
				} else if (entry.isFile() && /\.(ts|rs)$/.test(entry.name)) {
					const text = readFileSync(child, "utf8");
					for (const m of text.matchAll(/\bE_SINK_[A-Z_]+\b/g)) {
						// A fixed-width padding literal in stream_sink.rs, not a code.
						if (!m[0].includes("_PAD")) found.add(m[0]);
					}
				}
			}
		};
		for (const root of roots) walk(root);
		expect([...found].sort()).toEqual([...EXPERIMENTAL_SINK_CODES]);
	});

	test("the sink throws codes from that set", () => {
		expect(() => rootSurface.openReadSink({} as never)).toThrow(
			/^E_SINK_BAD_OPTIONS: /,
		);
	});
});

describe("server metrics snapshot", () => {
	test("every key the native snapshot emits after stripping is typed", async () => {
		const seen = Promise.withResolvers<rootSurface.ServerSession>();
		const server = rootSurface.createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: (session) => seen.resolve(session),
		});
		try {
			// A live session, so per-connection and latency fields are emitted.
			const { port } = server.address;
			const client = await rootSurface.connect(`https://127.0.0.1:${port}`, {
				tls: { insecureSkipVerify: true },
			});
			await withTimeout(seen.promise, 5000, "metrics session");
			const typed = new Set(Object.keys(TYPED_METRICS_KEYS));
			const untyped = Object.keys(server.metricsSnapshot()).filter(
				(key) => !typed.has(key),
			);
			expect(untyped).toEqual([]);
			// And the unfiltered native snapshot holds nothing that is neither
			// public nor a declared internal counter.
			const internal = new Set<string>(INTERNAL_METRIC_KEYS);
			const unknown = Object.keys(
				rootSurface.__TESTING__.serverInternals(server).metricsSnapshot(),
			).filter((key) => !typed.has(key) && !internal.has(key));
			expect(unknown).toEqual([]);
			client.close();
		} finally {
			await server.close();
		}
	});
});

describe("explicit QUIC windows (native-only)", () => {
	test("the root server accepts all three windows and the addon applies them", async () => {
		const windows = {
			streamReceiveWindow: 512 * 1024,
			receiveWindow: 4 * 1024 * 1024,
			sendWindow: 3 * 1024 * 1024,
		};
		const applied = rootSurface.__TESTING__.transportWindowsForLimitsForTests(
			windows,
		) as Record<string, number> | undefined;
		expect(applied).toMatchObject(windows);
		const server = rootSurface.createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: windows,
			onSession: () => {},
		});
		await server.close();
	});

	test("they default to absent, so the governors keep deriving them", () => {
		for (const key of ["streamReceiveWindow", "receiveWindow", "sendWindow"]) {
			expect(key in rootSurface.DEFAULT_LIMITS).toBe(false);
		}
	});
});

describe("/portable runtime contract", () => {
	test(
		"the native adapter satisfies the common session contract",
		async () => {
			const seen = Promise.withResolvers<PortableServerSession>();
			// /portable requires a PEM pair on native (no development fallback).
			const cert = generateLocalhostCert();
			if (!cert) throw new Error("failed to generate the portable certificate");
			const opening = portableSurface.createServer({
				backend: "native",
				host: "127.0.0.1",
				port: 0,
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				onSession: (session) => seen.resolve(session),
			});

			const server = await opening;
			try {
				expect(opening).toBeInstanceOf(Promise);
				expect(server.backend).toBe("native");
				expect(typeof server.address.host).toBe("string");
				// Chain validation, not pinning: no hash to hand a client.
				expect(server.certHashBase64).toBeUndefined();
				assertServerContract(server);

				const wt = await openWTWithRetry(
					`https://127.0.0.1:${server.address.port}`,
					{
						tls: { insecureSkipVerify: true },
					},
				);
				const session = await withTimeout(
					seen.promise,
					5000,
					"portable native session",
				);
				assertSessionContract(session);
				expect(wt.createSendGroup()).toBeInstanceOf(
					rootSurface.WebTransportSendGroup,
				);
				const writer = wt.datagrams.writable.getWriter();
				const datagrams = await assertIncomingDatagramFlow(session, (payload) =>
					writer.write(payload),
				);
				writer.releaseLock();
				expect(session.drain()).toBeUndefined();
				expect(session.close({ code: 0, reason: "" })).toBeUndefined();
				await assertIncomingDatagramsTerminate(datagrams);
				wt.close();
			} finally {
				const closed = server.close();
				expect(closed).toBeInstanceOf(Promise);
				await expect(closed).resolves.toBeUndefined();
				cert.cleanup();
			}
		},
		PORTABLE_SESSION_TEST_MS,
	);

	test.skipIf(!wasmAvailable)(
		"the wasm adapter satisfies the same session contract",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4731 };
			const clientAddr = { address: "127.0.0.1", port: 5731 };
			const seen = Promise.withResolvers<PortableServerSession>();

			const opening = portableSurface.createServer({
				backend: "wasm",
				host: serverAddr.address,
				port: serverAddr.port,
				tls: { allowSelfSigned: true },
				wasmModule: wasm,
				wasmBind: async () => relay.endpoint(serverAddr),
				onSession: (session) => seen.resolve(session),
			});

			const server = await opening;
			try {
				expect(opening).toBeInstanceOf(Promise);
				expect(server.backend).toBe("wasm");
				// Clients pin the hash instead of chain-validating.
				expect(typeof server.certHashBase64).toBe("string");
				assertServerContract(server);

				const { session: clientSession, manager } = await connectWasm(
					wasm,
					relay.endpoint(clientAddr),
					"localhost",
					`${clientAddr.address}:${clientAddr.port}`,
					`${serverAddr.address}:${serverAddr.port}`,
					{ certHashBase64: server.certHashBase64 },
				);
				await withTimeout(
					clientSession.ready,
					5000,
					"portable wasm client ready",
				);

				const session = await withTimeout(
					seen.promise,
					5000,
					"portable wasm session",
				);
				assertSessionContract(session);
				const datagrams = await assertIncomingDatagramFlow(session, (payload) =>
					clientSession.sendDatagram(payload),
				);
				expect(session.drain()).toBeUndefined();
				expect(session.close({ code: 0, reason: "" })).toBeUndefined();
				await assertIncomingDatagramsTerminate(datagrams);
				manager.close();
			} finally {
				const closed = server.close();
				expect(closed).toBeInstanceOf(Promise);
				await expect(closed).resolves.toBeUndefined();
			}
		},
		PORTABLE_SESSION_TEST_MS,
	);

	test("backend-only session capabilities are absent from the contract", () => {
		for (const member of BACKEND_ONLY_SESSION_MEMBERS) {
			expect(Object.keys(SESSION_CONTRACT)).not.toContain(member);
		}
	});
});

type _AssertPrivateNativeSendGroup = Assert<
	Not<
		Extends<
			typeof rootSurface.WebTransportSendGroup,
			abstract new (
				...args: never[]
			) => unknown
		>
	>
>;
type _AssertPrivateWasmSendGroup = Assert<
	Not<
		Extends<
			typeof wasmSurface.WasmWebTransportSendGroup,
			abstract new (
				...args: never[]
			) => unknown
		>
	>
>;

// Compile-time only, never called: WebTransportSendGroup and
// WasmWebTransportSendGroup have no public constructor (W3C); instances come
// from createSendGroup().
export function assertSendGroupNotConstructible(): void {
	// @ts-expect-error private constructor
	new rootSurface.WebTransportSendGroup();
	// @ts-expect-error private constructor
	new wasmSurface.WasmWebTransportSendGroup();
}

// Compile this contract under the project options so the normal mutation
// runner can exercise type-only regressions. A failure identifies its alias.
test("public declaration guards compile under the project options", async () => {
	const ts = await import("typescript");
	const path = fileURLToPath(
		new URL("../../../../tsconfig.json", import.meta.url),
	);
	const config = ts.readConfigFile(path, ts.sys.readFile);
	if (config.error)
		throw new Error(
			ts.flattenDiagnosticMessageText(config.error.messageText, " "),
		);
	const options = ts.convertCompilerOptionsFromJson(
		config.config.compilerOptions,
		fileURLToPath(
			new URL(".", new URL("../../../../tsconfig.json", import.meta.url)),
		),
	);
	if (options.errors.length) throw new Error("could not load compiler options");
	const program = ts.createProgram([import.meta.path], options.options);
	const source = program.getSourceFile(import.meta.path);
	if (!source) throw new Error("public declaration source missing");
	const failures = program.getSemanticDiagnostics(source).map((diagnostic) => {
		const offset = diagnostic.start ?? 0;
		const name = source.statements.find(
			(statement) => statement.pos <= offset && statement.end > offset,
		);
		return `${name && ts.isTypeAliasDeclaration(name) ? name.name.text : source.getLineAndCharacterOfPosition(offset).line + 1} TS${diagnostic.code}: ${ts.flattenDiagnosticMessageText(diagnostic.messageText, " ")}`;
	});
	expect(failures, "public declaration errors").toEqual([]);
}, 15000);

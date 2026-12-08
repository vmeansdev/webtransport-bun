// Portable WebTransport server entrypoint: `@webtransport-bun/webtransport/portable`.
//
// One async `createServer` that runs the same server code on the native addon
// (Bun/Node/Deno) and on wasm (Chromium Isolated Web App + Direct Sockets).
//
// WEB-SAFETY: this module must stay loadable inside an IWA, so it must never
// statically import `node:*`. The native branch — and only the native branch —
// pulls in `./portable-native.js` through a dynamic import.

import { type BackendKind, selectBackend } from "./backend.js";
import type { WasmModule } from "./backend-wasm.js";
import { E_INVALID_ARGUMENT, WebTransportError } from "./errors.js";
import {
	assertBooleanOption,
	assertFunctionOption,
	assertKnownKeys,
	assertRequiredContainer,
	optionKeys,
} from "./options.js";
import { assertNoServerCaPem, assertNoServerName } from "./server-tls-args.js";
import type { UdpTransport } from "./wasm-relay.js";
import type {
	WasmWebTransportOptions,
	WebTransportBidirectionalStream,
} from "./wasm-webtransport.js";

export type { BackendKind };

/**
 * An initialized wasm module, as `loadWasmModule()` or `loadWasmWebModule()`
 * from `@webtransport-bun/webtransport/wasm` returns it. Opaque on purpose:
 * its members are the engine's raw ABI, which is not part of this entry
 * point's contract, so `/portable` only passes the object through.
 */
export type PortableWasmModule = object;

/**
 * Stream-open options honoured by both backends. Wasm additionally supports
 * `sendOrder`/`sendGroup`; those are reachable through the wasm-specific API
 * rather than promised here, since the native server has no equivalent.
 */
export type PortableStreamOpenOptions = { waitUntilAvailable?: boolean };

/**
 * The server session surface both backends implement.
 *
 * Note the stream constructors return W3C `{ readable, writable }` pairs on
 * both backends. The native `ServerSession` hands back a Node `Duplex`, whose
 * `.readable`/`.writable` are *booleans*, so it does not satisfy this type
 * structurally — `createServer` adapts it explicitly.
 */
export interface PortableServerSession {
	readonly id: string;
	readonly peer: { ip: string; port: number };

	readonly ready: Promise<void>;
	readonly closed: Promise<{ code?: number; reason?: string }>;

	close(info?: { code?: number; reason?: string }): void;

	/**
	 * Tell the peer this session is going away soon, without ending it. Sends a
	 * `WT_DRAIN_SESSION` capsule; streams already open keep working and new ones
	 * can still be opened.
	 */
	drain(): void;

	/**
	 * Send one datagram. This is the portable sending contract, and the whole
	 * of it.
	 *
	 * Batched *sending* (`sendDatagramBatch`) is native-only, mirroring batched
	 * receiving: it exists to amortize the N-API crossing, which the wasm
	 * backend does not have, so promising it here would be a shape no backend
	 * but one could honor. An application that needs it must hold the native
	 * root session.
	 */
	sendDatagram(data: Uint8Array): Promise<void>;

	/**
	 * Received datagrams, in the order this backend surfaced them.
	 *
	 * The portable contract is what applications may depend on: one memoized
	 * single-consumer iterable, `Uint8Array` items, each backend's own receive
	 * order preserved, bounded termination, and tolerance of dropped datagrams
	 * (this is an unreliable transport).
	 *
	 * It deliberately does **not** promise equal hidden buffering. The native
	 * backend reads datagrams from the addon in batches of
	 * `WEBTRANSPORT_DATAGRAM_BATCH` (default 64, native-only, read once at
	 * module load), so relative to the wasm backend it may hold up to `max`
	 * already-materialized items after close, discards up to `max - 1` when the
	 * consumer abandons the iterator mid-batch, and at close time discards
	 * rather than drains whatever is still queued natively (drop-not-drain;
	 * effective buffering is `2048 + max` per server session and `256 + max`
	 * per client session). Wasm is not batched, but it is not a draining
	 * backend either: its `close()` releases its own pending datagram backlog
	 * before closing the stream controller, so only a chunk already handed to
	 * that controller can still surface. How much tail you see on a clean peer
	 * close therefore depends on the configured native batch size, and no
	 * count is guaranteed on either backend.
	 *
	 * See `docs/SPEC.md` ("Incoming datagram delivery") for the full contract
	 * and `docs/PARITY_MATRIX.md` for the per-backend bounds.
	 */
	incomingDatagrams(): AsyncIterable<Uint8Array>;

	readonly incomingBidirectionalStreams: ReadableStream<WebTransportBidirectionalStream>;
	readonly incomingUnidirectionalStreams: ReadableStream<
		ReadableStream<Uint8Array>
	>;

	createBidirectionalStream(
		options?: PortableStreamOpenOptions,
	): Promise<WebTransportBidirectionalStream>;
	createUnidirectionalStream(
		options?: PortableStreamOpenOptions,
	): Promise<WritableStream<Uint8Array>>;

	metricsSnapshot(): {
		datagramsIn: number;
		datagramsOut: number;
		streamsActive: number;
		queuedBytes: number;
	};
}

/** TLS inputs both backends accept. */
export type PortableTlsOptions = {
	certPem?: string | Uint8Array;
	keyPem?: string | Uint8Array;
	/**
	 * Generate a short-lived self-signed cert when no PEM is supplied.
	 * Wasm-only; the native backend rejects this rather than silently
	 * serving a certificate the caller did not choose.
	 */
	allowSelfSigned?: boolean;
};

/**
 * One structured log event, the same shape on both backends.
 *
 * - `type`: the event kind. The wasm backend names its events
 *   (`session_established`, `handshake_failed`, `limit_exceeded`, ...); the
 *   native addon logs free-text messages, so its events are all `"log"`.
 * - `level` and `msg`: the native fields. Wasm events get `level` from their
 *   kind (failures and refusals are `"warn"`, lifecycle events `"info"`) and
 *   `msg` from the kind plus its `detail`, when there is one.
 * - Anything else is backend-specific context: `sessionId`/`peerIp`/`peerPort`
 *   on native (redacted unless `debug`), the event's own fields on wasm.
 */
export type PortableLogEvent = {
	type: string;
	level: "debug" | "info" | "warn" | "error";
	msg: string;
	[key: string]: unknown;
};

const WASM_WARN_EVENTS = new Set([
	"handshake_failed",
	"limit_exceeded",
	"rate_limited",
	"ticket_persist_failed",
	"tls_update_failed",
]);

/** Give a wasm `{ type, ...fields }` event the portable `level` and `msg`. */
function wasmLogEventToPortable(event: {
	type: string;
	[key: string]: unknown;
}): PortableLogEvent {
	const detail = typeof event.detail === "string" ? event.detail : undefined;
	return {
		...event,
		type: event.type,
		level: WASM_WARN_EVENTS.has(event.type) ? "warn" : "info",
		msg: detail ? `${event.type}: ${detail}` : event.type,
	};
}

export type PortableLimits = {
	maxStreamsPerSessionBidi?: number;
	maxStreamsGlobal?: number;
	backpressureTimeoutMs?: number;
};

export type PortableCreateServerOptions = {
	/** Defaults to the current runtime: wasm under Direct Sockets, else native. */
	backend?: BackendKind;
	/**
	 * IP literal to bind. Defaults to `127.0.0.1` on both backends; pass
	 * `"0.0.0.0"` or `"::"` to listen on every interface. (The root native
	 * `createServer` defaults to `0.0.0.0`.)
	 */
	host?: string;
	/** Pass 0 for an OS-assigned ephemeral port; read it back from `address.port`. */
	port: number;
	tls: PortableTlsOptions;
	limits?: PortableLimits;
	onSession: (session: PortableServerSession) => void | Promise<void>;
	/** Structured events, one shape on both backends ({@link PortableLogEvent}). */
	log?: (event: PortableLogEvent) => void;
	debug?: boolean;
	/**
	 * Wasm-only: options for the W3C facade each wasm server session is built
	 * on (`strictW3CErrors`, `datagramsReadableType`). Validated when the
	 * server starts; ignored on the native backend.
	 */
	wasmOptions?: WasmWebTransportOptions;
	/**
	 * Wasm-only: pre-initialized wasm module. Defaults to loading
	 * `wasm-dist/web`. Ignored on the native backend.
	 */
	wasmModule?: PortableWasmModule;
	/**
	 * Wasm-only: UDP bind seam. Defaults to Direct Sockets. Supply this to run
	 * the wasm backend over another transport (Bun UDP, an in-memory relay).
	 * Ignored on the native backend.
	 */
	wasmBind?: (localAddress: string, localPort: number) => Promise<UdpTransport>;
};

const PORTABLE_OPTION_KEYS = optionKeys<PortableCreateServerOptions>()([
	"backend",
	"host",
	"port",
	"tls",
	"limits",
	"onSession",
	"log",
	"debug",
	"wasmOptions",
	"wasmModule",
	"wasmBind",
]);
const PORTABLE_TLS_KEYS = optionKeys<PortableTlsOptions>()([
	"certPem",
	"keyPem",
	"allowSelfSigned",
]);
const PORTABLE_LIMITS_KEYS = optionKeys<PortableLimits>()([
	"maxStreamsPerSessionBidi",
	"maxStreamsGlobal",
	"backpressureTimeoutMs",
]);
const WASM_FACADE_OPTION_KEYS = optionKeys<WasmWebTransportOptions>()([
	"strictW3CErrors",
	"datagramsReadableType",
]);

/**
 * The common server contract both backends implement.
 *
 * Fan-out sending (`sendDatagramMirror`) is native-only, exactly as batched
 * sending and batched receiving are: it exists to amortize the Node-API
 * crossing, which wasm does not have, and it fans out through a native session
 * registry wasm has no equivalent of. `/portable` therefore promises
 * per-session `sendDatagram()` as the whole sending contract on both backends.
 * See `docs/PARITY_MATRIX.md` section 3.
 */
export interface PortableServer {
	readonly backend: BackendKind;
	readonly address: { host: string; port: number };
	/**
	 * SHA-256(DER) pin for the current default certificate. Present on wasm,
	 * where clients pin rather than chain-validate; undefined on native.
	 */
	readonly certHashBase64?: string;
	close(): Promise<void>;
}

/**
 * Start a WebTransport server on whichever backend the runtime provides.
 *
 * @example
 * ```ts
 * import { createServer } from "@webtransport-bun/webtransport/portable";
 * const server = await createServer({
 *   port: 4433,
 *   // PEM works on both backends; `allowSelfSigned: true` is wasm-only.
 *   tls: { certPem, keyPem },
 *   onSession: async (session) => {
 *     for await (const d of session.incomingDatagrams()) {
 *       await session.sendDatagram(d);
 *     }
 *   },
 * });
 * ```
 */
export async function createServer(
	opts: PortableCreateServerOptions,
): Promise<PortableServer> {
	assertRequiredContainer(opts);
	assertRequiredContainer(opts.tls, "tls");
	assertKnownKeys(opts, PORTABLE_OPTION_KEYS);
	// Neither is a portable option, but both get the code the root and wasm
	// servers refuse them with rather than "unknown option".
	assertNoServerName(opts.tls, "tls.");
	assertNoServerCaPem(opts.tls, "tls.");
	assertKnownKeys(
		opts.tls,
		[...PORTABLE_TLS_KEYS, "caPem", "serverName"],
		"tls",
	);
	assertKnownKeys(opts.limits, PORTABLE_LIMITS_KEYS, "limits");
	assertKnownKeys(opts.wasmOptions, WASM_FACADE_OPTION_KEYS, "wasmOptions");
	assertBooleanOption(opts.tls?.allowSelfSigned, "tls.allowSelfSigned");
	assertBooleanOption(opts.debug, "debug");
	assertFunctionOption(opts.onSession, "onSession", true);
	assertFunctionOption(opts.log, "log", false);
	assertBooleanOption(
		opts.wasmOptions?.strictW3CErrors,
		"wasmOptions.strictW3CErrors",
	);
	// Generating a certificate and supplying one are opposite requests; neither
	// backend picks one silently.
	if (
		opts.tls?.allowSelfSigned === true &&
		(hasPemText(opts.tls.certPem) || hasPemText(opts.tls.keyPem))
	) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT,
			"E_INVALID_ARGUMENT: portable createServer: tls.allowSelfSigned cannot be combined with tls.certPem/tls.keyPem",
		);
	}
	if (
		opts.backend !== undefined &&
		opts.backend !== "native" &&
		opts.backend !== "wasm"
	) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT,
			`E_INVALID_ARGUMENT: backend must be "native" or "wasm", got ${JSON.stringify(opts.backend)}`,
		);
	}
	const backend = opts.backend ?? selectBackend();
	// One default for both backends; the root native createServer keeps 0.0.0.0.
	const resolved = { ...opts, host: opts.host ?? "127.0.0.1" };
	if (backend === "wasm") {
		return createWasmPortableServer(resolved);
	}
	// Dynamic so the native adapter's `node:stream` import never reaches an IWA.
	const { createNativePortableServer } = await import("./portable-native.js");
	return createNativePortableServer(resolved);
}

function hasPemText(value: string | Uint8Array | undefined): boolean {
	if (value == null) return false;
	return typeof value === "string"
		? value.trim().length > 0
		: value.byteLength > 0;
}

async function createWasmPortableServer(
	opts: PortableCreateServerOptions,
): Promise<PortableServer> {
	const [
		{ createServer: createWasmServer },
		{ validateW3CWrapOptions },
		{ toWasmServerSession },
	] = await Promise.all([
		import("./wasm-create-server.js"),
		import("./w3c-client-options.js"),
		import("./wasm-server-session.js"),
	]);
	const { wasmOptions } = opts;
	// Fail at startup, not on the first stream a session opens.
	validateW3CWrapOptions(wasmOptions);
	const server = await createWasmServer({
		host: opts.host,
		port: opts.port,
		tls: {
			certPem: opts.tls.certPem,
			keyPem: opts.tls.keyPem,
			allowSelfSigned: opts.tls.allowSelfSigned,
		},
		limits: opts.limits,
		log: opts.log && ((event) => opts.log?.(wasmLogEventToPortable(event))),
		debug: opts.debug,
		...(opts.wasmModule ? { wasm: opts.wasmModule as WasmModule } : {}),
		...(opts.wasmBind ? { bind: opts.wasmBind } : {}),
		// WasmServerSession already implements the portable surface. Its W3C
		// view is built lazily, so re-wrapping the session with the caller's
		// facade options leaves nothing behind on the discarded wrapper.
		onSession: (session) =>
			opts.onSession(
				wasmOptions
					? toWasmServerSession(session.unwrap(), wasmOptions)
					: session,
			),
	});

	return {
		backend: "wasm",
		address: server.address,
		certHashBase64: server.certHashBase64,
		close: () => server.close(),
	};
}

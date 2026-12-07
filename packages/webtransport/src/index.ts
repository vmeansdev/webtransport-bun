/**
 * @packageDocumentation
 * @module @webtransport-bun/webtransport
 *
 * Production-ready WebTransport for Bun, backed by napi-rs + wtransport (Rust).
 * Supports in-process server, client (Node API and W3C-style facade), datagrams, and streams.
 */

/**
 * @example Node client (connect)
 * ```ts
 * import { connect, createServer } from "@webtransport-bun/webtransport";
 * const session = await connect("https://127.0.0.1:4433", {
 *   tls: { insecureSkipVerify: true },
 *   limits: { handshakeTimeoutMs: 10_000 },
 * });
 * await session.sendDatagram(new Uint8Array([1, 2, 3]));
 * const stream = await session.createBidirectionalStream();
 * stream.write(Buffer.from("hello"));
 * stream.end();
 * session.close();
 * ```
 *
 * @example W3C-style client (new WebTransport)
 * ```ts
 * import { WebTransport, createServer } from "@webtransport-bun/webtransport";
 * const wt = new WebTransport("https://127.0.0.1:4433", {
 *   tls: { insecureSkipVerify: true },
 * });
 * await wt.ready;
 * const writer = wt.datagrams.writable.getWriter();
 * await writer.write(new Uint8Array([1, 2, 3]));
 * writer.releaseLock();
 * const { readable, writable } = await wt.createBidirectionalStream();
 * // ... use Web Streams ...
 * wt.close({ closeCode: 1000, reason: "done" });
 * ```
 *
 * @see docs/SPEC.md Authoritative API contract
 * @see docs/PARITY_MATRIX.md W3C spec alignment
 */

import type { Duplex, Readable, Writable } from "node:stream";

export type { QuicLbOptions } from "./quic-lb.js";
// The QUIC-LB decoders are the balancer's half of the `quicLb` server option
// and belong on the native surface with it. They are pure and load no addon, so
// an eBPF loader or a routing test can import them on their own.
// `quicLbCidLength` rides with them: the length is the one number a decoder
// cannot read off the wire, so a caller of the two decoders needs it to know
// how many octets a CID of this configuration should be before trusting what
// it decoded.
export {
	decodeQuicLbConfigRotation,
	decodeQuicLbServerId,
	quicLbCidLength,
} from "./quic-lb.js";
export type { Resettable, StopSendable } from "./streams.js";
// Re-export stream symbols and helpers
export { WT_RESET, WT_STOP_SENDING } from "./streams.js";

import {
	createNativeByteReadable,
	type NativeReadableOwner,
} from "./native-readable.js";
import {
	type QuicLbOptions,
	quicLbOptionsError,
	quicLbOptionsToJson,
} from "./quic-lb.js";
import {
	configureReadGroup,
	createIncomingReadable,
	type GroupFeedableHandle,
	type NativeReadGroup,
	ReadGroupPump,
	readGroupConfig,
	readGroupDiagnosticsSnapshot,
	readGroupStateSnapshot,
	resetReadGroupDiagnostics,
	setReadGroupMaxEntriesForTests,
} from "./read-group.js";
import {
	BidiStream,
	type DirectReadable,
	RecvStream,
	type Resettable,
	type SendAbortable,
	SendStream,
	type StopSendable,
	type WriteErrorSource,
	WT_ABORT_SEND,
	WT_DIRECT_READ_OWNER,
	WT_RESET,
	WT_STOP_SENDING,
	WT_WRITE_ERROR,
} from "./streams.js";

// Native stream sink (RFC_STREAM_SINK): latency-critical reads drained off
// the JS event loop into a SharedArrayBuffer ring. Native backend only; the
// worker-side SinkReader is also importable without native code via the
// "@webtransport-bun/webtransport/sink-reader" subpath.
export type {
	StreamSinkHandle,
	StreamSinkOptions,
	StreamSinkStats,
} from "./sink.js";
export type {
	SinkTaskStateName,
	StreamSinkDescriptor,
	StreamSinkFraming,
} from "./sink-layout.js";
export type { SinkRecord, SinkRecordType } from "./sink-reader.js";
export { SinkReader } from "./sink-reader.js";

import {
	openReadSinkOnNativeHandle,
	type SinkCapableNativeHandle,
	type StreamSinkHandle as StreamSinkHandleType,
	type StreamSinkOptions as StreamSinkOptionsType,
} from "./sink.js";

/**
 * Open a native read sink on a native-backend stream (RFC_STREAM_SINK):
 * accepts the Node facade classes (BidiStream / RecvStream) and the W3C
 * incoming-stream wrappers a server session yields, all of which carry an
 * `openReadSink` method with the same contract.
 *
 * @experimental Native stream sink (RFC_STREAM_SINK); may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export function openReadSink(
	stream:
		| BidiStream
		| RecvStream
		| { openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType },
	opts?: StreamSinkOptionsType,
): StreamSinkHandleType {
	if (
		typeof (stream as { openReadSink?: unknown }).openReadSink === "function"
	) {
		return (
			stream as {
				openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType;
			}
		).openReadSink(opts);
	}
	throw new Error(
		"E_SINK_BAD_OPTIONS: openReadSink requires a native readable stream",
	);
}

export type {
	WebTransportErrorOptions,
	WebTransportErrorSource,
} from "./errors.js";
/**
 * Stable error codes. Use with {@link WebTransportError.code} for programmatic handling.
 * @see WebTransportError
 */
export {
	E_BACKPRESSURE_TIMEOUT,
	E_HANDSHAKE_TIMEOUT,
	E_INTERNAL,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_RATE_LIMITED,
	E_SERVER_CLOSING,
	E_SESSION_CLOSED,
	E_SESSION_IDLE_TIMEOUT,
	E_STOP_SENDING,
	E_STREAM_RESET,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "./errors.js";
export type { ErrorCode, ExperimentalSinkErrorCode } from "./types.js";

import { normalizeBindHost } from "./bind-host.js";
import { toUint8Array } from "./buffer-source.js";
import { normalizeCloseInfo, validateCloseInfo } from "./close-info.js";
import {
	DATAGRAM_BATCH_MAX,
	type NativeDatagramBatchResult,
	sendDatagramBatchChunked,
} from "./datagram-batch.js";
import {
	type DatagramMirrorAdmission,
	type DatagramMirrorResult,
	decodeMirrorReports,
	type MirrorReport,
	type NativeDatagramMirrorAdmission,
	type NativeDatagramMirrorResult,
	type NativeMirrorReport,
	normalizeMirrorReportsMax,
	sendDatagramMirrorChecked,
	sendDatagramMirrorPacedChecked,
} from "./datagram-mirror.js";
import { datagramReflectorRuleChecked } from "./datagram-reflector.js";
import { createMonotonicDeadline, sleep, withDeadline } from "./deadline.js";
import {
	checkStreamErrorCode,
	E_BACKPRESSURE_TIMEOUT,
	E_HANDSHAKE_TIMEOUT,
	E_INTERNAL,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_RATE_LIMITED,
	E_SESSION_CLOSED,
	E_SESSION_IDLE_TIMEOUT,
	E_STOP_SENDING,
	E_STREAM_RESET,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	isIdleTimeoutReason,
	isPeerStreamReset,
	peerStreamErrorCode,
	teardownStreamErrorCode,
	unwrapNativeValue,
	unwrapNativeVoid,
	WebTransportError,
} from "./errors.js";
import { LIMIT_FLOORS, limitRangeError } from "./limit-ranges.js";
import {
	assertBooleanOption,
	assertKnownEntryKeys,
	assertKnownKeys,
	isPlainOptionsObject,
	optionKeys,
	unknownOptionError,
} from "./options.js";
import { type SendPolicy, SendScheduler } from "./send-scheduler.js";
import {
	createServerCloseContract,
	SERVER_CLOSING_CLOSE_CODE,
	SERVER_CLOSING_CLOSE_REASON,
} from "./server-close.js";
import {
	type InternalMetricsSnapshot,
	registerServerInternals,
	registerSessionWebStreams,
	type ServerInternals,
	serverInternals,
	withoutInternalMetrics,
} from "./server-internals.js";
import {
	parseStreamBatchBytes,
	readStreamChunk,
	resetStreamBatchDiagnostics,
	streamBatchConfig,
	streamBatchDiagnosticsSnapshot,
} from "./stream-chunk-batch.js";
import type {
	CloseInfo,
	ErrorCode,
	RateLimitOptions,
	WebTransportCloseInfo,
} from "./types.js";
import {
	createW3CMappedError as createMappedError,
	normalizeW3CBrowserName as normalizeToBrowserName,
	validateW3CClientOptions,
	validateW3CWrapOptions,
	type W3CClientOptionSurface,
	type W3CWrapOptions,
} from "./w3c-client-options.js";

/** Web IDL BufferSource (ArrayBuffer | ArrayBufferView) for spec alignment */
type BufferSource = ArrayBuffer | ArrayBufferView;
type StreamOpenOptions = { waitUntilAvailable?: boolean };

const E_CODE_RE = /^(E_[A-Z_]+)(?::|$)/;
/** Bun/Node often stringify napi errors as `GenericFailure, E_CODE: …`. */
const NAPI_STATUS_PREFIX_RE =
	/^(?:GenericFailure|Cancelled|InvalidArg|ObjectExpected|StringExpected|FunctionExpected|NumberExpected|BooleanExpected|ArrayExpected|Unknown|PendingException|EscapeCalledTwice|HandleScopeMismatch|CallbackScopeMismatch|QueueFull|Closing|BigintExpected|DateExpected|ArrayBufferExpected|DetachableArraybufferExpected|WouldDeadlock),\s*/u;
const E_CODE_TOKEN_RE = /\b(E_[A-Z_]+)\b/gu;
const KNOWN_ERROR_CODES = [
	E_TLS,
	E_HANDSHAKE_TIMEOUT,
	E_SESSION_CLOSED,
	E_SESSION_IDLE_TIMEOUT,
	E_STREAM_RESET,
	E_STOP_SENDING,
	E_QUEUE_FULL,
	E_BACKPRESSURE_TIMEOUT,
	E_LIMIT_EXCEEDED,
	E_RATE_LIMITED,
	E_INVALID_ARGUMENT,
	E_UNSUPPORTED_ARGUMENT,
	E_INTERNAL,
] as const satisfies readonly ErrorCode[];
const KNOWN_ERROR_CODE_SET = new Set<ErrorCode>(KNOWN_ERROR_CODES);
/** Wrapper codes that may nest a more specific causal E_* in the same message. */
const WRAPPER_ERROR_CODES = new Set<ErrorCode>([E_SESSION_CLOSED, E_INTERNAL]);
const SUPPRESS_LOG_CALLBACK_WARN =
	process.env.WEBTRANSPORT_SUPPRESS_LOG_CALLBACK_WARN === "1";
const SUPPRESS_READY_REJECTION_WARN =
	process.env.WEBTRANSPORT_SUPPRESS_READY_REJECTION_WARN === "1";

function knownCodeOrUndefined(
	value: string | undefined,
): ErrorCode | undefined {
	return value && KNOWN_ERROR_CODE_SET.has(value as ErrorCode)
		? (value as ErrorCode)
		: undefined;
}

/**
 * Extract a stable E_* from native/Bun error text. Prefers a causal code when a
 * wrapper like E_SESSION_CLOSED nests `connection closed by peer: E_LIMIT_EXCEEDED`.
 */
function extractMessageErrorCode(msg: string): ErrorCode | undefined {
	const withoutStatus = msg.replace(NAPI_STATUS_PREFIX_RE, "");
	const startCode = knownCodeOrUndefined(withoutStatus.match(E_CODE_RE)?.[1]);
	const tokens = [...withoutStatus.matchAll(E_CODE_TOKEN_RE)]
		.map((m) => knownCodeOrUndefined(m[1]))
		.filter((c): c is ErrorCode => c != null);
	const causal = [...tokens].reverse().find((c) => !WRAPPER_ERROR_CODES.has(c));
	if (startCode && WRAPPER_ERROR_CODES.has(startCode) && causal) {
		return causal;
	}
	return startCode ?? causal ?? tokens[0];
}

/** Message for a connect whose session closed before JavaScript took it. */
function connectRaceMessage(close: CloseInfo | undefined): string {
	const detail = close
		? `session closed during connect (code ${close.code ?? "none"}, reason ${JSON.stringify(close.reason ?? "")})`
		: "session closed during connect";
	const reasonCode = close?.reason
		? extractMessageErrorCode(close.reason)
		: undefined;
	return `${reasonCode ?? E_SESSION_CLOSED}: ${detail}`;
}

function toWebTransportError(
	err: unknown,
	strictW3CErrors?: boolean,
): WebTransportError {
	const explicitCode =
		err && typeof err === "object"
			? (err as { code?: unknown }).code
			: undefined;
	const knownExplicitCode =
		typeof explicitCode === "string" &&
		KNOWN_ERROR_CODE_SET.has(explicitCode as ErrorCode)
			? (explicitCode as ErrorCode)
			: undefined;
	const msg = err instanceof Error ? err.message : String(err);
	const streamErrorCode =
		err instanceof WebTransportError && err.streamErrorCode !== null
			? err.streamErrorCode
			: peerStreamErrorCode(msg);
	return createMappedError(
		knownExplicitCode ??
			extractMessageErrorCode(msg) ??
			(E_INTERNAL as ErrorCode),
		msg,
		strictW3CErrors,
		{ streamErrorCode },
	);
}

function isSessionCloseError(err: unknown): boolean {
	const mapped = toWebTransportError(err);
	if (
		mapped.code === E_SESSION_CLOSED ||
		mapped.code === E_SESSION_IDLE_TIMEOUT
	) {
		return true;
	}
	const msg = err instanceof Error ? err.message : String(err);
	const lower = msg.toLowerCase();
	// Native transports can report close without E_* code (e.g. "connection locally closed").
	return (
		lower.includes("connection locally closed") ||
		lower.includes("connection closed by peer")
	);
}

function shouldRetryStreamOpen(err: unknown): boolean {
	const mapped = toWebTransportError(err);
	return (
		mapped.code === E_LIMIT_EXCEEDED ||
		mapped.code === E_QUEUE_FULL ||
		mapped.code === E_BACKPRESSURE_TIMEOUT
	);
}

function parseWaitUntilAvailable(
	options?: StreamOpenOptions,
	strictW3CErrors?: boolean,
): boolean {
	const value = options?.waitUntilAvailable;
	if (value === undefined) return false;
	if (typeof value !== "boolean") {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: waitUntilAvailable must be a boolean",
			strictW3CErrors,
		);
	}
	return value;
}

function boundNativeCapacityWait(
	handle: {
		waitBidiCapacity?: (remainingMs: number) => Promise<void>;
		waitUniCapacity?: (remainingMs: number) => Promise<void>;
	},
	kind: "bidi" | "uni",
): ((remainingMs: number) => Promise<void>) | undefined {
	let fn: ((remainingMs: number) => Promise<void>) | undefined;
	switch (kind) {
		case "bidi":
			fn = handle.waitBidiCapacity;
			break;
		case "uni":
			fn = handle.waitUniCapacity;
			break;
		default: {
			const _exhaustive: never = kind;
			return _exhaustive;
		}
	}
	if (typeof fn !== "function") return undefined;
	return (remainingMs) => fn.call(handle, remainingMs);
}

async function openStreamWithWait<T>(
	openFn: () => Promise<T>,
	options: StreamOpenOptions | undefined,
	backpressureTimeoutMs: number,
	isClosed: () => boolean,
	waitForCapacity?: (remainingMs: number) => Promise<void>,
	strictW3CErrors?: boolean,
): Promise<T> {
	const waitUntilAvailable = parseWaitUntilAvailable(options, strictW3CErrors);
	if (!waitUntilAvailable) {
		return openFn();
	}
	const waitForCapacityWithFallback =
		waitForCapacity ?? createPollingCapacityWaiter(isClosed);
	const deadline = createMonotonicDeadline(backpressureTimeoutMs);
	const timeoutMs = deadline.timeoutMs;
	while (true) {
		if (isClosed()) {
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		}
		try {
			return await openFn();
		} catch (err) {
			if (!shouldRetryStreamOpen(err)) {
				throw toWebTransportError(err, strictW3CErrors);
			}
			if (deadline.expired()) {
				throw new WebTransportError(
					E_BACKPRESSURE_TIMEOUT as ErrorCode,
					`E_BACKPRESSURE_TIMEOUT: waitUntilAvailable timed out after ${timeoutMs}ms`,
				);
			}
			const remaining = deadline.remainingMs();
			await withDeadline(
				waitForCapacityWithFallback(Math.max(1, remaining)),
				Math.max(1, remaining),
				{
					timeoutMessage: `E_BACKPRESSURE_TIMEOUT: waitUntilAvailable timed out after ${timeoutMs}ms`,
				},
			);
		}
	}
}

function createPollingCapacityWaiter(
	isClosed: () => boolean,
): (remainingMs: number) => Promise<void> {
	let backoffMs = 2;
	return async (remainingMs: number): Promise<void> => {
		if (isClosed()) {
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		}
		const sleepMs = Math.max(1, Math.min(backoffMs, remainingMs));
		backoffMs = Math.min(backoffMs * 2, 64);
		await sleep(sleepMs);
	};
}

// ---------------------------------------------------------------------------
// TLS
// ---------------------------------------------------------------------------

/** TLS configuration for server (cert/key) or client (CA, SNI). */
export type ServerTlsSniEntry = {
	serverName: string;
	certPem: string | Uint8Array;
	keyPem: string | Uint8Array;
};

export type UnknownSniPolicy = "reject" | "default";

export type ServerTlsSnapshot = {
	sniServerNames: string[];
	unknownSniPolicy: UnknownSniPolicy;
};

/**
 * A partial server TLS update for `server.updateTls()`. Every field is
 * optional and an omitted field keeps its current value; the same shape and
 * semantics apply on the native and wasm servers. The update is validated as a
 * whole and applied atomically: a refused update changes nothing.
 */
export type ServerTlsUpdate = {
	/** New default certificate. Must be given together with `keyPem`. */
	certPem?: string | Uint8Array;
	/** New default private key. Must be given together with `certPem`. */
	keyPem?: string | Uint8Array;
	/** Replaces the whole SNI map; `[]` clears it. Applied before `sniRemove` and `sniUpsert`. */
	sni?: ServerTlsSniEntry[];
	/** Inserts or replaces individual SNI entries, leaving the rest of the map. */
	sniUpsert?: ServerTlsSniEntry[];
	/**
	 * Removes individual SNI entries by name (case-insensitive). Each name must
	 * exist in the map as it stands after any `sni` replacement, else the whole
	 * update is refused with `E_INVALID_ARGUMENT`.
	 */
	sniRemove?: string[];
	/** Unknown SNI handling. */
	unknownSniPolicy?: UnknownSniPolicy;
};

export type TlsOptions = {
	/** PEM-encoded certificate (server) or CA (client). */
	certPem: string | Uint8Array;
	/**
	 * PEM-encoded private key (server only). Unencrypted PKCS#8
	 * (`BEGIN PRIVATE KEY`), SEC1 ECDSA (`BEGIN EC PRIVATE KEY`), and PKCS#1 RSA
	 * (`BEGIN RSA PRIVATE KEY`) are accepted; encrypted keys are not.
	 */
	keyPem: string | Uint8Array;
	/**
	 * Client only: extra CA certificates (PEM) to trust when verifying the
	 * server. `createServer` rejects it with `E_UNSUPPORTED_ARGUMENT` (no
	 * client-certificate verification on the server).
	 */
	caPem?: string | Uint8Array;
	/**
	 * Not supported for server: `createServer` rejects it with
	 * `E_UNSUPPORTED_ARGUMENT`. The client's SNI override is
	 * `ClientOptions.tls.serverName`; a server picks certificates by SNI
	 * through {@link sni}.
	 */
	serverName?: string;
	/** Optional additional SNI certificates for server mode. */
	sni?: ServerTlsSniEntry[];
	/** Unknown SNI handling for server mode. Default "reject". No-SNI still uses default cert. */
	unknownSniPolicy?: UnknownSniPolicy;
	/** When true, allow empty cert/key fallback in production (dev only). */
	allowSelfSigned?: boolean;
};

// ---------------------------------------------------------------------------
// Rate-limit options
// ---------------------------------------------------------------------------

export type { RateLimitOptions } from "./types.js";

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

/**
 * Resource limits. Merge with {@link DEFAULT_LIMITS} for defaults.
 *
 * Every field is an integer. A value that is negative, fractional or below its
 * floor throws `E_INVALID_ARGUMENT` instead of being clamped: `maxSessions`,
 * `maxHandshakesInFlight` and `maxDatagramSize` >= 1, `backpressureTimeoutMs`
 * and `handshakeTimeoutMs` >= 100, `idleTimeoutMs` >= 1000, the QUIC windows
 * (when set) >= 1, everything else >= 0.
 * @see DEFAULT_LIMITS Default values (e.g. handshakeTimeoutMs: 10000, maxDatagramSize: 1200).
 */
export type LimitsOptions = {
	/** Max concurrent sessions. At limit, next handshake is rejected. */
	maxSessions: number;
	/** Max handshakes in progress. At limit, next is rejected (inclusive: limit is allowed). */
	maxHandshakesInFlight: number;
	/** Max bidi streams per session. At limit, createBidirectionalStream rejects with E_LIMIT_EXCEEDED. */
	maxStreamsPerSessionBidi: number;
	/** Max uni streams per session. At limit, createUnidirectionalStream rejects with E_LIMIT_EXCEEDED. */
	maxStreamsPerSessionUni: number;
	/** Max streams across all sessions. At limit, new streams (accept or create) are rejected. */
	maxStreamsGlobal: number;
	/** Hard cap in bytes (also must respect negotiated max). Default 1200. */
	maxDatagramSize: number;
	maxQueuedBytesGlobal: number;
	maxQueuedBytesPerSession: number;
	maxQueuedBytesPerStream: number;
	/**
	 * QUIC per-stream receive window in bytes — how much a peer may have
	 * outstanding on one incoming stream. Omitted (the default), it is derived
	 * from `maxQueuedBytesPerStream`, so raising the application byte governor
	 * also widens the transport window. Set it to move the window on its own
	 * and leave the governor (and with it backpressure and the datagram
	 * channel) where it is.
	 *
	 * Memory: windows are advertised limits, not allocations, but they are the
	 * ceiling a peer can drive you to. Worst case per session is
	 * `receiveWindow + sendWindow + datagramChannel × maxDatagramSize`, and
	 * `maxQueuedBytesGlobal` does **not** bound it — budget it against
	 * `maxSessions` yourself. See `docs/OPERATIONS.md` ("Flow-control windows").
	 *
	 * Native backend only; the wasm backend has no QUIC transport config.
	 */
	streamReceiveWindow?: number;
	/**
	 * QUIC connection receive window in bytes, across all incoming streams of
	 * one session. Omitted, it is derived from `maxQueuedBytesPerSession`
	 * (raised to cover one stream window). Native backend only.
	 */
	receiveWindow?: number;
	/**
	 * QUIC connection send window in bytes — outgoing stream bytes that may be
	 * unacknowledged at once. Omitted, it is derived from
	 * `maxQueuedBytesPerSession` (raised to cover one stream window). Native
	 * backend only.
	 */
	sendWindow?: number;
	backpressureTimeoutMs: number;
	/** Handshake timeout. Default 10000. Client: bounds `connect()`. Server
	 * (native): one budget per incoming connection, from its first Initial to
	 * the answer to its CONNECT request; a handshake that runs out is dropped
	 * and counted in `limitExceededCount`. */
	handshakeTimeoutMs: number;
	/**
	 * Max idle time before a connection is considered dead and closed. Applies
	 * to both the server and the client: on the client it guarantees `closed`
	 * resolves on a dead path (NAT rebind, network drop, server power loss)
	 * instead of hanging forever. Default 60000.
	 */
	idleTimeoutMs: number;
	/**
	 * Keep-alive ping interval in ms. Keeps a live-but-quiet connection from
	 * being idle-closed, and is always clamped to stay safely below
	 * `idleTimeoutMs`. On the client it defaults to `idleTimeoutMs / 3` when
	 * omitted; on the server keep-alive is off unless set, and the effective
	 * interval is `min(keepAliveIntervalMs, idleTimeoutMs / 3)`. Set 0 to
	 * disable.
	 */
	keepAliveIntervalMs?: number;
};

/**
 * Default limit values from AGENTS.md. Frozen: every createServer/connect
 * merges the caller's limits over this object, so writing to it would
 * silently change the defaults of every later server and client.
 */
export const DEFAULT_LIMITS: Readonly<LimitsOptions> = Object.freeze({
	maxSessions: 2000,
	maxHandshakesInFlight: 200,
	maxStreamsPerSessionBidi: 200,
	maxStreamsPerSessionUni: 200,
	maxStreamsGlobal: 50_000,
	maxDatagramSize: 1200,
	maxQueuedBytesGlobal: 512 * 1024 * 1024, // 512 MiB
	maxQueuedBytesPerSession: 2 * 1024 * 1024, // 2 MiB
	maxQueuedBytesPerStream: 256 * 1024, // 256 KiB
	backpressureTimeoutMs: 5000,
	handshakeTimeoutMs: 10_000,
	idleTimeoutMs: 60_000,
});

/** Default rate-limit values from AGENTS.md. Frozen for the same reason. */
export const DEFAULT_RATE_LIMITS: Readonly<RateLimitOptions> = Object.freeze({
	handshakesPerSec: 20,
	handshakesBurst: 40,
	handshakesBurstPerPrefix: 100,
	streamsPerSec: 200,
	streamsBurst: 400,
	datagramsPerSec: 2000,
	datagramsBurst: 5000,
});

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

/** Structured log event. Include sessionId, peerIp, peerPort, error code for incident diagnosis. */
export type LogEvent = {
	level: "debug" | "info" | "warn" | "error";
	msg: string;
	sessionId?: string;
	peerIp?: string;
	peerPort?: number;
};

/**
 * Call an application's log callback without letting it throw into the
 * library: a failing callback is reported once per call on the console
 * (unless `WEBTRANSPORT_SUPPRESS_LOG_CALLBACK_WARN=1`) and otherwise ignored.
 */
function callUserLog(log: (event: LogEvent) => void, event: LogEvent): void {
	try {
		log(event);
	} catch (err) {
		if (!SUPPRESS_LOG_CALLBACK_WARN) {
			const msg = err instanceof Error ? err.message : String(err);
			console.warn(`[webtransport] log callback failed: ${msg}`);
		}
	}
}

/** Native log batches to {@link LogEvent}s, each through {@link callUserLog}. */
function nativeLogForwarder(
	log: (event: LogEvent) => void,
): (events: NativeLogEvent[]) => void {
	return (events) => {
		for (const le of events) {
			callUserLog(log, {
				level: le.level ?? "info",
				msg: le.msg ?? "",
				sessionId: le.sessionId,
				peerIp: le.peerIp,
				peerPort: le.peerPort,
			});
		}
	};
}

// ---------------------------------------------------------------------------
// Server options & interface
// ---------------------------------------------------------------------------

/**
 * Configuration of the process-wide egress pacer ({@link ServerOptions.egressPacer}).
 *
 * @experimental Egress pacer surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export type EgressPacerOptions = {
	/** Datagrams per second, an integer 1–1,000,000. */
	pps: number;
	/** Datagrams per burst unit, 1–64. Default 32. */
	clump?: number;
	/**
	 * Admission bound in milliseconds of work at the configured rate, 1–5000.
	 * Default 250. Independently of it, everything queued (each job's payload
	 * once plus every target id) is capped at 64 MiB; targets past either bound
	 * are refused with `E_QUEUE_FULL` in the admission envelope.
	 */
	queueMs?: number;
};

/** Options for {@link createServer}. Limits/rateLimits merge with defaults. */
export type ServerOptions = {
	/**
	 * IP address to bind: an IPv4 or IPv6 literal (IPv6 brackets optional).
	 * `"::"` binds every interface for both IPv4 and IPv6, so a client dialing
	 * `localhost` reaches it whichever family the name resolves to first.
	 * Hostnames, `"localhost"` included, throw `E_INVALID_ARGUMENT`.
	 * @default "0.0.0.0"
	 */
	host?: string;
	port: number;
	tls: TlsOptions;
	limits?: Partial<LimitsOptions>;
	rateLimits?: Partial<RateLimitOptions>;

	/** Congestion controller for all server connections: cubic (default), BBR (throughput), or NewReno (low-latency). */
	congestionControl?: "default" | "throughput" | "low-latency";

	/**
	 * Accept QUIC 0-RTT session establishment from resuming clients.
	 * Off by default. When enabled, a returning client's CONNECT can arrive
	 * as replayable early data; such sessions report `has0Rtt` and resumption
	 * state is per-process (restarts/load balancing fall back to 1-RTT).
	 */
	enable0Rtt?: boolean;

	/**
	 * Deliver 0-RTT sessions to `onSession` before the handshake is confirmed.
	 * Off by default: session establishment is the replayable unit of 0-RTT,
	 * so by default `onSession` is deferred until the request is no longer
	 * replayable. Opt in only when the callback's pre-confirmation work is
	 * strictly idempotent; it can still gate side effects on
	 * `session.handshakeConfirmed`. No effect unless `enable0Rtt` is set.
	 */
	allowEarlySession?: boolean;

	/**
	 * Advertise a QPACK dynamic-table capacity (`SETTINGS_QPACK_MAX_TABLE_CAPACITY`)
	 * to peers, in bytes. `0` (the default) advertises no table and keeps header
	 * compression to the static table alone — unchanged wire behavior. A non-zero
	 * value both offers a table to the peer and bounds the table this endpoint will
	 * mirror; values above 65536 (64 KiB) are rejected. This is an interop/completeness
	 * setting, not a throughput one: WebTransport carries headers only on the
	 * CONNECT exchange. `SETTINGS_QPACK_BLOCKED_STREAMS` is always advertised as 0
	 * and is not configurable. Prefer {@link enableDynamicQpack} for the preset.
	 */
	qpackMaxTableCapacity?: number;

	/**
	 * Convenience preset for {@link qpackMaxTableCapacity}: `true` advertises a
	 * 4096-byte dynamic table (blocked-streams still 0). Off by default. An
	 * explicit `qpackMaxTableCapacity` takes precedence over this flag.
	 */
	enableDynamicQpack?: boolean;

	/**
	 * Set `SO_REUSEPORT` on the bind socket so several processes can listen on
	 * the same port. Off by default. Native backend only (the WASM backend has
	 * its own options type and no socket of its own), unix only — on a platform
	 * without `SO_REUSEPORT` this throws `E_UNSUPPORTED_ARGUMENT` rather than
	 * binding without it. Requires an explicit `port`; `port: 0` throws
	 * `E_INVALID_ARGUMENT` because each instance would get its own ephemeral
	 * port and share nothing.
	 *
	 * This is not a load-balancing answer on its own. Plain kernel steering
	 * hashes the 4-tuple, so a client's NAT rebind re-hashes to a different
	 * process and the session dies; and group membership changes re-hash the
	 * whole group, so restarting one instance re-steers flows that belonged to
	 * its siblings. Use it for eBPF-steered (`SK_REUSEPORT`) topologies, where
	 * steering follows the connection ID, and for benchmarks. See
	 * docs/OPERATIONS.md ("Multi-process binds (reusePort)").
	 *
	 * @experimental QUIC-LB / multi-process steering surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	reusePort?: boolean;

	/**
	 * Issue QUIC-LB connection IDs carrying this instance's server ID in the
	 * clear, so a CID-aware L4 or eBPF balancer can route by connection ID
	 * instead of by 4-tuple — which is what makes steering survive a client's
	 * NAT rebind. Absent (the default) leaves quinn's opaque 8-octet CIDs.
	 * Native backend only; the WASM backend has its own options type and issues
	 * no connection IDs of its own.
	 *
	 * The layout is the **keyless configuration** of
	 * draft-ietf-quic-load-balancers-21 (§5.3): a first octet of 3
	 * config-rotation bits plus 5 random bits, then `serverId`, then a
	 * cryptographically random nonce of `nonceLen` octets. Both lengths are part
	 * of the balancer's configuration and neither is encoded on the wire, which
	 * is why {@link QuicLbOptions.nonceLen} has no default.
	 *
	 * Two costs to weigh, both stated in docs/OPERATIONS.md ("QUIC-LB connection
	 * IDs (`quicLb`)"): the server ID is **cleartext**, so an observer can tell
	 * which backend serves a connection and link its migrations (§5.3 says so in
	 * those words); and the connection ID grows to `1 + serverId.length +
	 * nonceLen` octets — 11 for a typical configuration, 6 at minimum — against
	 * quinn's 8-octet default, on every short-header packet in both directions.
	 *
	 * Bounds, rejected here with `E_INVALID_ARGUMENT` before the addon is
	 * touched: `serverId.length >= 1`, `nonceLen >= 4`, their sum `<= 19`, and
	 * `configRotation` in 0–6 (7 is reserved for unroutable CIDs).
	 *
	 * @example
	 * ```ts
	 * createServer({
	 *   port: 4433,
	 *   quicLb: { serverId: new Uint8Array([0x00, 0x07]), nonceLen: 8 },
	 *   tls, onSession,
	 * });
	 * ```
	 *
	 * @experimental QUIC-LB / multi-process steering surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	quicLb?: QuicLbOptions;

	/**
	 * Wire this instance's bind socket into a CID-steered `SO_REUSEPORT` group:
	 * insert the socket at `key` in a pinned BPF `REUSEPORT_SOCKARRAY`
	 * (`sockArrayPinPath`), and — when `attachProgPinPath` is set — attach the
	 * pinned `sk_reuseport` steering program to the group (exactly one instance
	 * per group passes it; the program lives on the group afterwards and covers
	 * later joiners). `key` is this instance's slot index in the sockarray, not
	 * its QUIC-LB server id: it must equal the slot that the steering program's
	 * `slot_by_server_id` map assigns to this instance's `quicLb.serverId`
	 * (examples/quic-lb/attach.sh.example maps server ids 7, 8 and 9 to slots
	 * 0, 1 and 2). See examples/quic-lb for the program and the load recipe.
	 *
	 * Requires `reusePort: true` (there is no group to steer otherwise) and
	 * `quicLb` (without QUIC-LB CIDs every packet takes the hash fallback while
	 * the group looks steered) — both rejected with `E_INVALID_ARGUMENT`.
	 * Linux only (`E_UNSUPPORTED_ARGUMENT` elsewhere); typically needs
	 * `CAP_BPF` to open the pins. Fail-closed: any steering failure fails
	 * `createServer` rather than silently degrading to 4-tuple hashing. The
	 * kernel drops the sockarray entry when the socket closes; a fast
	 * close-and-rebind can transiently see the slot still occupied, which is
	 * retryable exactly like `AddrInUse`.
	 *
	 * @experimental QUIC-LB / multi-process steering surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	reusePortSteering?: {
		/** Absolute bpffs path of the pinned `REUSEPORT_SOCKARRAY`. */
		sockArrayPinPath: string;
		/** This instance's slot index in the sockarray (the value `slot_by_server_id` maps its server id to). */
		key: number;
		/** Absolute bpffs path of the pinned `sk_reuseport` program to attach. */
		attachProgPinPath?: string;
	};

	/**
	 * Turn on the native egress pacer that
	 * {@link WebTransportServer.sendDatagramMirrorPaced} schedules onto:
	 * `pps` datagrams per second, released in clumps of `clump` (1–64, default
	 * 32), admitting at most `queueMs` milliseconds of work at the configured
	 * rate (default 250). Absent (the default), the pacer stays off unless the
	 * `WEBTRANSPORT_PACER_PPS` environment variable (with
	 * `WEBTRANSPORT_PACER_CLUMP` / `WEBTRANSPORT_PACER_QUEUE_MS`) is set. That
	 * variable is kept as a documented fallback.
	 *
	 * The pacer is **process-wide**: one schedule and one thread per process.
	 * The first configuration a process resolves wins: this option on the
	 * first server that passes it, otherwise the environment on first use. A
	 * later server that asks for a different configuration fails with
	 * `E_INVALID_ARGUMENT`. Passing the identical configuration again is fine.
	 * Native backend only.
	 *
	 * @experimental Egress pacer surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	egressPacer?: EgressPacerOptions;

	/** Called on each accepted session (must not block; long work should be async) */
	onSession: (session: ServerSession) => void | Promise<void>;

	/** Optional logging hook */
	log?: (event: LogEvent) => void;

	/** Debug mode: enables detailed native diagnostics/log payloads (redaction off). */
	debug?: boolean;
};

/** Returned by {@link createServer}. Use address, close(), and metricsSnapshot(). */
export interface WebTransportServer {
	readonly address: { host: string; port: number };
	/** Effective congestion-control mode applied to all server connections. */
	readonly congestionControl: "default" | "throughput" | "low-latency";
	/** Rotate only the default server TLS certificate/key at runtime. Existing sessions stay alive. */
	updateCert(tls: {
		certPem: string | Uint8Array;
		keyPem: string | Uint8Array;
	}): Promise<void>;
	/**
	 * Patch the server TLS configuration atomically. Every field is optional and
	 * an omitted field keeps its current value (`sni: []` clears the SNI map).
	 * The same semantics apply on the wasm server. A refused update changes
	 * nothing. Existing sessions stay alive.
	 */
	updateTls(tls: ServerTlsUpdate): Promise<void>;
	/** Replace only the full SNI cert map, preserving the default cert/key and unknown-SNI policy. */
	replaceSniCerts(sni: ServerTlsSniEntry[]): Promise<void>;
	/** Add or replace one hostname-specific SNI certificate. */
	upsertSniCert(entry: ServerTlsSniEntry): Promise<void>;
	/** Remove one hostname-specific SNI certificate. */
	removeSniCert(serverName: string): Promise<void>;
	/** Update only the unknown-SNI policy. */
	setUnknownSniPolicy(policy: UnknownSniPolicy): Promise<void>;
	/** Introspect the active server TLS SNI state without exposing key material. */
	tlsSnapshot(): ServerTlsSnapshot;
	/**
	 * Send one payload to many of this server's sessions across a single native
	 * crossing.
	 *
	 * Synchronous and non-parking — the fan-out of the promise-free fast path
	 * `session.sendDatagram()` tries first, not of its parking fallback. Every target is attempted independently:
	 * a subscriber that left between the caller's snapshot and this call lands
	 * in `failures` and the rest still receive. Duplicated ids are delivered to
	 * twice, and ids belonging to another server in this process are reported as
	 * `E_SESSION_CLOSED` and receive nothing.
	 *
	 * `failures` is the actionable half: `E_SESSION_CLOSED` entries are the reap
	 * list, `E_QUEUE_FULL` entries are the ones to retry on the parking path
	 * (`session.sendDatagram()`), which is the only path allowed to wait.
	 *
	 * Throws `TypeError` for a malformed argument and `RangeError` for more than
	 * 10,000 targets — programming errors, checked before anything is sent.
	 * Never throws for a transport condition. Native-only; see
	 * `docs/PARITY_MATRIX.md` section 3.
	 */
	sendDatagramMirror(
		targets: readonly string[],
		payload: Uint8Array,
	): DatagramMirrorResult;
	/**
	 * Hand one payload and many targets to the native egress pacer's schedule.
	 *
	 * The sibling of {@link sendDatagramMirror}, and a separate method rather
	 * than a mode of it because the envelope means something else. `admitted`
	 * counts targets the schedule accepted: nothing has been resolved,
	 * owner-checked or budget-checked when this returns, so this envelope
	 * carries no delivery count and deliberately offers nothing that could be
	 * read as one — delivery is `admitted` minus the failures that later arrive
	 * through {@link readMirrorReports}.
	 *
	 * Synchronous and promise-free, exactly as the mirror is. Throws `TypeError`
	 * for a malformed argument and `RangeError` past 10,000 targets — the same
	 * programming errors, checked before anything crosses — and never throws for
	 * a transport condition.
	 *
	 * Throws a `WebTransportError` with code `E_UNSUPPORTED_ARGUMENT` when the
	 * pacer is unavailable, with two distinguishable messages: the addon was
	 * built without the pacer, or the pacer is off (no
	 * {@link ServerOptions.egressPacer} and no `WEBTRANSPORT_PACER_PPS`).
	 * Native-only.
	 *
	 * @experimental Egress pacer surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	sendDatagramMirrorPaced(
		targets: readonly string[],
		payload: Uint8Array,
	): DatagramMirrorAdmission;
	/**
	 * Drain up to `max` deferred failures from paced broadcasts, oldest first.
	 *
	 * **Failures only.** Targets that took the payload are never reported, so a
	 * healthy paced broadcast to 10,000 subscribers drains nothing; the caller
	 * counts deliveries as `admitted` minus the failures it sees here.
	 *
	 * Synchronous, promise-free and never throwing — `[]` means nothing is
	 * pending, including on an addon with no pacer at all. (Whether the pacer
	 * exists is told by `sendDatagramMirrorPaced` throwing, and by
	 * `mirrorReportsDropped` being present in `metricsSnapshot()`.)
	 *
	 * The backing ring is fixed at 4,096 entries and drops oldest on overflow,
	 * counting every drop in `metricsSnapshot().mirrorReportsDropped`. So
	 * polling too slowly loses reports *visibly*, and a caller that never polls
	 * costs a constant rather than a growth path. `drained + mirrorReportsDropped`
	 * reconciles against the pacer's own `deferredFailures`.
	 *
	 * Omitting `max` (or passing `Infinity`) drains everything pending. Any
	 * other `max` is normalized, never rejected: fractions floor, `NaN` and
	 * values at or below zero read nothing, and values above the ring's 4,096
	 * entries are clamped. Native-only.
	 *
	 * @experimental Egress pacer surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	readMirrorReports(max?: number): readonly MirrorReport[];
	close(): Promise<void>;
	metricsSnapshot(): MetricsSnapshot;
}

export type {
	DatagramMirrorAdmission,
	DatagramMirrorFailure,
	DatagramMirrorResult,
	MirrorReport,
} from "./datagram-mirror.js";

// ---------------------------------------------------------------------------
// Browser-style facade types (RFC_CLIENT_FACADE, PARITY_MATRIX)
// ---------------------------------------------------------------------------

/** Browser-style close info (W3C alignment). Used by {@link WebTransport.close} and {@link WebTransport.closed}. */
export type { WebTransportCloseInfo } from "./types.js";

/**
 * Options for `new WebTransport(url, options)`.
 * `allowPooling` and `requireUnreliable` are accepted with deterministic facade semantics:
 * - `allowPooling`: when true, reuses pooled endpoints for compatible connects; when false, dedicated sessions.
 * - `requireUnreliable`: accepted; current runtime uses QUIC/WebTransport and always supports unreliable delivery.
 */
export type WebTransportClientOptions = {
	/** When true, errors use browser-style DOMException names (NotSupportedError, etc.). Default false for backward compat. */
	strictW3CErrors?: boolean;
	serverCertificateHashes?: Array<{
		algorithm: "sha-256";
		value: BufferSource;
	}>;
	allowPooling?: boolean;
	requireUnreliable?: boolean;
	/** Preference hint for congestion control. */
	congestionControl?: "default" | "throughput" | "low-latency";
	/** When "bytes", datagrams.readable is a ReadableByteStream with BYOB support; default uses normal ReadableStream. */
	datagramsReadableType?: "bytes" | "default";
	/** Bun backend extension */
	tls?: {
		insecureSkipVerify?: boolean;
		caPem?: string | Uint8Array;
		serverName?: string;
	};
	limits?: Partial<LimitsOptions>;
};

/**
 * Options of `new WebTransport(session, options)`: only what applies to a
 * facade over a session that is already connected. Connect-time options
 * (`congestionControl`, `allowPooling`, `requireUnreliable`,
 * `serverCertificateHashes`, `tls`, `limits`) are refused with
 * `E_INVALID_ARGUMENT`; pass them to {@link connect}.
 */
export type WebTransportWrapOptions = W3CWrapOptions;

// ---------------------------------------------------------------------------
// Client options (Node API)
// ---------------------------------------------------------------------------

/** Options for {@link connect} (Node client API). */
export type ClientOptions = {
	tls?: {
		caPem?: string | Uint8Array;
		serverName?: string;
		/** Dev only: skips server cert verification. Requires explicit `true`. Emits warning. Never use in production. */
		insecureSkipVerify?: boolean;
	};
	limits?: Partial<LimitsOptions>;
	/**
	 * Called with this connect's log events: a failed connect, a session the
	 * server refused or that idled out, a local stream-cap refusal, a
	 * backpressure timeout and the first stream released by garbage
	 * collection — each at most once per session (docs/SPEC.md, "Client log
	 * events"). Events are batched; a callback that throws is ignored. Without
	 * a callback no native log task exists.
	 */
	log?: (event: LogEvent) => void;
	/**
	 * Detailed log events: the full connect error and the server's
	 * `host:port`, and `sessionId`/`peerIp`/`peerPort` on session events.
	 * Default false: static text with a stable `E_*` code only.
	 */
	debug?: boolean;
	/** Cert pinning list; values are raw SHA-256 digests (BufferSource). */
	serverCertificateHashes?: Array<{
		algorithm: "sha-256";
		value: BufferSource;
	}>;
	/** Internal/advanced: congestion hint passed to native runtime. */
	congestionControl?: "default" | "throughput" | "low-latency";
	/** Enable connection pooling for compatible connects. */
	allowPooling?: boolean;
	/** Require unreliable (datagram) delivery; participates in pool compatibility. */
	requireUnreliable?: boolean;
	/** When true, errors use browser-style DOMException names. Default false. */
	strictW3CErrors?: boolean;
	/**
	 * Offer QUIC 0-RTT on reconnects to servers seen before by this process.
	 * Off by default. Requires the server to enable 0-RTT too; incompatible
	 * with `allowPooling`. Sessions report `has0Rtt`/`accepted0Rtt`.
	 */
	enable0Rtt?: boolean;
	/**
	 * Advertise a QPACK dynamic-table capacity (`SETTINGS_QPACK_MAX_TABLE_CAPACITY`)
	 * to the server, in bytes. `0` (the default) keeps header compression to the
	 * static table alone. Values above 65536 are rejected.
	 * `SETTINGS_QPACK_BLOCKED_STREAMS` is
	 * always 0 and not configurable. Interop/completeness, not throughput —
	 * WebTransport carries headers only on the CONNECT exchange. Prefer
	 * {@link enableDynamicQpack} for the preset.
	 */
	qpackMaxTableCapacity?: number;
	/**
	 * Convenience preset for {@link qpackMaxTableCapacity}: `true` advertises a
	 * 4096-byte dynamic table (blocked-streams still 0). Off by default. An
	 * explicit `qpackMaxTableCapacity` takes precedence.
	 */
	enableDynamicQpack?: boolean;
};

const SERVER_OPTION_KEYS = optionKeys<ServerOptions>()([
	"host",
	"port",
	"tls",
	"limits",
	"rateLimits",
	"congestionControl",
	"enable0Rtt",
	"allowEarlySession",
	"qpackMaxTableCapacity",
	"enableDynamicQpack",
	"reusePort",
	"quicLb",
	"reusePortSteering",
	"egressPacer",
	"onSession",
	"log",
	"debug",
]);
const SERVER_TLS_OPTION_KEYS = optionKeys<TlsOptions>()([
	"certPem",
	"keyPem",
	"caPem",
	"serverName",
	"sni",
	"unknownSniPolicy",
	"allowSelfSigned",
]);
const SNI_ENTRY_KEYS = optionKeys<ServerTlsSniEntry>()([
	"serverName",
	"certPem",
	"keyPem",
]);
// `caPem` and `serverName` are not part of the update type, but they stay
// known keys so that passing one gets the specific E_UNSUPPORTED_ARGUMENT, as
// on createServer (native's for `caPem`, assertNoServerName's for `serverName`).
const SERVER_TLS_UPDATE_KEYS = [
	...optionKeys<ServerTlsUpdate>()([
		"certPem",
		"keyPem",
		"sni",
		"sniUpsert",
		"sniRemove",
		"unknownSniPolicy",
	]),
	"caPem",
	"serverName",
];
const CERT_UPDATE_KEYS = optionKeys<
	Parameters<WebTransportServer["updateCert"]>[0]
>()(["certPem", "keyPem"]);
const LIMITS_OPTION_KEYS = optionKeys<LimitsOptions>()([
	"maxSessions",
	"maxHandshakesInFlight",
	"maxStreamsPerSessionBidi",
	"maxStreamsPerSessionUni",
	"maxStreamsGlobal",
	"maxDatagramSize",
	"maxQueuedBytesGlobal",
	"maxQueuedBytesPerSession",
	"maxQueuedBytesPerStream",
	"streamReceiveWindow",
	"receiveWindow",
	"sendWindow",
	"backpressureTimeoutMs",
	"handshakeTimeoutMs",
	"idleTimeoutMs",
	"keepAliveIntervalMs",
]);
const RATE_LIMIT_OPTION_KEYS = optionKeys<RateLimitOptions>()([
	"handshakesPerSec",
	"handshakesBurst",
	"handshakesBurstPerPrefix",
	"streamsPerSec",
	"streamsBurst",
	"datagramsPerSec",
	"datagramsBurst",
]);
const EGRESS_PACER_OPTION_KEYS = optionKeys<EgressPacerOptions>()([
	"pps",
	"clump",
	"queueMs",
]);
const REUSE_PORT_STEERING_OPTION_KEYS = optionKeys<
	NonNullable<ServerOptions["reusePortSteering"]>
>()(["sockArrayPinPath", "key", "attachProgPinPath"]);
const CLIENT_OPTION_KEYS = optionKeys<ClientOptions>()([
	"tls",
	"limits",
	"log",
	"debug",
	"serverCertificateHashes",
	"congestionControl",
	"allowPooling",
	"requireUnreliable",
	"strictW3CErrors",
	"enable0Rtt",
	"qpackMaxTableCapacity",
	"enableDynamicQpack",
]);
const CLIENT_TLS_OPTION_KEYS = optionKeys<NonNullable<ClientOptions["tls"]>>()([
	"caPem",
	"serverName",
	"insecureSkipVerify",
]);

// ---------------------------------------------------------------------------
// Session types
// ---------------------------------------------------------------------------

export type { CloseInfo } from "./types.js";

export type WebTransportBidirectionalStream = {
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
} & Partial<Resettable & StopSendable>;

/** W3C WebTransportDatagramDuplexStream: readable, writable (compat), createWritable(), maxDatagramSize. */
export type WebTransportDatagramDuplexStream = {
	readonly readable: ReadableStream<Uint8Array>;
	/** Backward compat: default writable. Prefer createWritable() for multiple writers. */
	readonly writable: WritableStream<Uint8Array>;
	createWritable(options?: {
		sendGroup?: WebTransportSendGroup | null;
		sendOrder?: number;
	}): WritableStream<Uint8Array>;
	readonly maxDatagramSize: number;
};

/** W3C-style send group object used by sendOrder/sendGroup options. */
export class WebTransportSendGroup {
	readonly #transport: WebTransport;
	readonly #id: number;
	constructor(transport: WebTransport, id: number) {
		this.#transport = transport;
		this.#id = id;
	}
	/** @internal */
	_getTransport(): WebTransport {
		return this.#transport;
	}
	/** @internal */
	_getId(): number {
		return this.#id;
	}
	async getStats(): Promise<{
		bytesSent?: number;
		bytesAcknowledged?: number;
	}> {
		return this.#transport._getSendGroupStats(this.#id);
	}
}

export type WebTransportReceiveStream = ReadableStream<Uint8Array> &
	Partial<StopSendable>;

interface CommonSession {
	readonly id: string;
	readonly peer: { ip: string; port: number };

	/**
	 * Whether this session involved 0-RTT early data. Client side: this
	 * connect offered early data; server side: the CONNECT arrived as
	 * replayable early data. Always false unless 0-RTT was enabled.
	 */
	readonly has0Rtt: boolean;
	/** Whether the peer accepted the early data (false until known / when refused). */
	readonly accepted0Rtt: boolean;
	/** Whether the TLS handshake has completed (always true for non-0-RTT sessions). */
	readonly handshakeConfirmed: boolean;

	readonly ready: Promise<void>;
	readonly closed: Promise<CloseInfo>;

	/**
	 * Resolves when the peer says this session is going away — a received
	 * `WT_DRAIN_SESSION` capsule or `GOAWAY`. The session stays usable: streams
	 * already open keep working and new ones can still be opened. This is a
	 * warning, not an ending; await `closed` for the ending.
	 */
	readonly draining: Promise<void>;

	close(info?: CloseInfo): void;

	/**
	 * Tell the peer this session is going away soon, without ending it. Sends a
	 * `WT_DRAIN_SESSION` capsule and returns immediately.
	 */
	drain(): void;

	// Datagrams
	sendDatagram(data: BufferSource): Promise<void>;

	/**
	 * Send many datagrams across one native crossing.
	 *
	 * Native-only, like batched receiving: the wasm backend has no crossing to
	 * amortize, so `/portable` keeps `sendDatagram` as the portable contract.
	 *
	 * Resolves rather than rejects for transport conditions, because a partial
	 * send is normal on an unreliable transport and throwing would discard the
	 * `sent` count that makes the result actionable. The result has **prefix**
	 * semantics: `sent = k` means elements `0..k` went out, in order; `error`
	 * (when present) is why element `k` failed; elements after `k` were not
	 * attempted. So the caller drops `datagrams[sent]`, or retries it, and
	 * re-calls with the remainder.
	 *
	 * There is no length limit — arrays longer than the native cap are chunked
	 * — but it does throw synchronously: a `TypeError` for a non-array argument
	 * or a non-`Uint8Array` element, and a `WebTransportError` with
	 * `E_SESSION_CLOSED` on an already-closed session.
	 *
	 * A single datagram should still go through {@link sendDatagram}: array
	 * marshalling has a fixed cost that a batch of one has nothing to amortize
	 * it over.
	 */
	sendDatagramBatch(
		datagrams: readonly Uint8Array[],
	): Promise<{ sent: number; error?: WebTransportError }>;

	incomingDatagrams(): AsyncIterable<Uint8Array>;
}

/** Server session surface used by createServer(onSession). */
export interface ServerSession extends CommonSession {
	readonly incomingBidirectionalStreams: ReadableStream<WebTransportBidirectionalStream>;
	readonly incomingUnidirectionalStreams: ReadableStream<WebTransportReceiveStream>;

	createBidirectionalStream(options?: StreamOpenOptions): Promise<Duplex>;
	createUnidirectionalStream(options?: StreamOpenOptions): Promise<Writable>;
	metricsSnapshot(): SessionMetricsSnapshot;

	/**
	 * Tell the peer not to open any further session on this connection. Sends an
	 * H3 `GOAWAY` and returns immediately.
	 *
	 * `GOAWAY` is connection-scoped, so this is a server-initiated
	 * graceful-shutdown signal ("I'm going away, don't start new sessions"). The
	 * peer observes it as its `draining` settling, and the current session stays
	 * usable. Native is single-session-per-connection, so the "refuse a second
	 * session" enforcement is not reachable through this API — the observable
	 * effect is the drain signal on the peer.
	 */
	goAway(): void;
}

/** Node client API session surface returned by connect(). */
export interface ClientSession extends CommonSession {
	// Streams
	createBidirectionalStream(options?: StreamOpenOptions): Promise<Duplex>;
	incomingBidirectionalStreams(): AsyncIterable<Duplex>;

	createUnidirectionalStream(options?: StreamOpenOptions): Promise<Writable>;
	incomingUnidirectionalStreams(): AsyncIterable<Readable>;

	// Metrics (per session)
	metricsSnapshot(): SessionMetricsSnapshot;
}

// ---------------------------------------------------------------------------
// Metrics
// ---------------------------------------------------------------------------

/** Latency histogram snapshot (Prometheus histogram format). */
export type HistogramSnapshot = {
	le: number[];
	cumulativeCount: number[];
	count: number;
	sumSecs: number;
};

export type MetricsSnapshot = {
	nowMs: number;

	sessionsActive: number;
	sessionTasksActive: number;
	streamTasksActive: number;
	handshakesInFlight: number;
	streamsActive: number;

	datagramsIn: number;
	datagramsOut: number;
	datagramsDropped: number;
	/** Native ingest only. Present when the snapshot includes reason counters. */
	datagramsDroppedRateLimited?: number;
	datagramsDroppedTooLarge?: number;
	datagramsDroppedQueueGlobal?: number;
	datagramsDroppedQueueSession?: number;
	/** Native ingest only. Park events when session slack cannot fit maxDatagramSize. */
	datagramsSkippedQueueFull?: number;

	queuedBytesGlobal: number;
	backpressureWaitCount: number;
	backpressureTimeoutCount: number;
	/**
	 * Native only. Datagram sends that had to fall back to the parking N-API
	 * call. Each one hands JavaScript a promise backed by a ThreadsafeFunction,
	 * which is a reference on the host event loop, so this is the exposure
	 * meter for that class — not a latency signal.
	 */
	datagramSendsAsync?: number;
	/**
	 * Native only. `sendDatagramMirror()` calls served. Deliberately separate
	 * from {@link datagramSendsAsync}: the mirror hands JavaScript no promise,
	 * so folding it in would misreport host-loop exposure.
	 */
	datagramMirrorCalls?: number;
	/**
	 * Native only. Targets those mirror calls attempted. Delivery is counted per
	 * session in `datagramsOut`, exactly as for every other send path, so a
	 * mirrored datagram is indistinguishable from a looped one there.
	 */
	datagramMirrorTargets?: number;
	/**
	 * Native only. `sendDatagramMirrorPaced()` calls served. Its own meter
	 * rather than a share of {@link datagramMirrorCalls}: the two envelopes
	 * report different things — delivery and admission — and a counter that
	 * summed them would name neither.
	 *
	 * @experimental Egress pacer surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	datagramMirrorPacedCalls?: number;
	/**
	 * Native only. Targets those paced calls offered to the schedule.
	 *
	 * @experimental Egress pacer surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	datagramMirrorPacedTargets?: number;
	/**
	 * Native only. Deferred mirror reports lost to ring overflow — the visible
	 * cost of polling `readMirrorReports()` too slowly. Process-wide, like the
	 * pacer's schedule, so a second server in this process reads the same
	 * number. Absent entirely on an addon built without the pacer.
	 *
	 * @experimental Egress pacer surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	mirrorReportsDropped?: number;

	rateLimitedCount: number;
	limitExceededCount: number;
	sniCertSelections: number;
	defaultCertSelections: number;
	unknownSniRejectedCount: number;
	nativeSessionRegistryEntries?: number;
	nativeTrackedTasks?: number;
	nativeRateLimitEntries?: number;
	nativeBidiHandlesLive?: number;
	nativeUniSendHandlesLive?: number;
	nativeUniRecvHandlesLive?: number;
	/**
	 * Native only. Unsettled N-API async operations this server still owns.
	 * Non-zero after `close()` resolves means the addon is still holding the
	 * host event loop open.
	 */
	nativeAsyncOpsPending?: number;
	/**
	 * Native only, process-wide. Stream sinks (`openReadSink`) currently
	 * running in this process, client and server streams alike; returns to 0
	 * once every sink has ended.
	 *
	 * @experimental Native stream sink (RFC_STREAM_SINK); may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	sinksActive?: number;
	/**
	 * Native only, process-wide and cumulative. Records sinks dropped in
	 * `overflow: "drop-newest"` mode (each sink also discloses its own drops
	 * in-band as `drops` records).
	 *
	 * @experimental Native stream sink (RFC_STREAM_SINK); may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	sinkDroppedRecords?: number;
	/**
	 * Native only, cumulative. Streams whose slot was released only when the
	 * garbage collector finalised them, because the application never read
	 * them to the end, stopped them or destroyed them. Anything above zero is
	 * a stream leak in the application (docs/OPERATIONS.md, "Abandoned streams").
	 */
	streamsAbandoned?: number;
	/** Native only. Sessions the QUIC idle timeout ended (peer went away). */
	sessionsClosedByIdle?: number;
	/** Native only. Sessions this server ended itself while shutting down. */
	sessionsClosedByReap?: number;
	/** Native only. Every other way a session ended (peer close, transport error). */
	sessionsClosedOther?: number;
	/** Handshake latency, first Initial to CONNECT accepted (native). P99 target &lt;300ms. */
	handshakeLatency?: HistogramSnapshot | null;
	/** Datagram send enqueue latency. P99 target &lt;10ms. */
	datagramEnqueueLatency?: HistogramSnapshot | null;
	/** Stream open latency (createBidi/createUni). P99 target &lt;20ms. */
	streamOpenLatency?: HistogramSnapshot | null;
};

export type SessionMetricsSnapshot = {
	datagramsIn: number;
	datagramsOut: number;
	streamsActive: number;
	queuedBytes: number;
	/**
	 * Native only, cumulative. This session's streams whose slot was released
	 * only when the garbage collector finalised them, because the application
	 * never read them to the end, stopped them or destroyed them
	 * (docs/OPERATIONS.md, "Abandoned streams").
	 */
	streamsAbandoned?: number;
};

/** W3C WebTransportConnectionStats shape. Unavailable stats are omitted. */
export type WebTransportConnectionStats = {
	datagrams: {
		droppedIncoming: number;
		expiredIncoming: number;
		expiredOutgoing: number;
		lostOutgoing: number;
	};
	bytesSent?: number;
	bytesSentOverhead?: number;
	bytesAcknowledged?: number;
	packetsSent?: number;
	bytesLost?: number;
	packetsLost?: number;
	bytesReceived?: number;
	packetsReceived?: number;
	smoothedRtt?: number;
	rttVariation?: number;
	minRtt?: number;
	estimatedSendRate?: number | null;
	atSendCapacity?: boolean;
};

/** Prometheus metric name prefix. Override via env WEBTRANSPORT_METRICS_PREFIX. */
export const METRICS_PREFIX =
	process.env.WEBTRANSPORT_METRICS_PREFIX ?? "webtransport_";

function shouldSuppressInsecureSkipVerifyWarning(): boolean {
	const v = process.env.WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN;
	return v === "1" || v === "true" || v === "yes";
}

// Bun <=1.3.13 permanently retains one WritableStream + one rejection Error
// for every stream whose close() rejects — e.g. any peer that drops its
// receive half, which quinn surfaces as STOP_SENDING racing the close. A
// long-running server on such a runtime leaks until the OOM-killer fires.
// engines.bun is advisory (npm does not enforce the "bun" key), so the only
// reliable disclosure is at runtime.
const LEAKY_BUN_CEILING = "1.3.14";
let warnedLeakyBunRuntime = false;
function warnIfLeakyBunRuntime(): void {
	if (warnedLeakyBunRuntime) return;
	warnedLeakyBunRuntime = true;
	const v = process.env.WEBTRANSPORT_SUPPRESS_RUNTIME_VERSION_WARN;
	if (v === "1" || v === "true" || v === "yes") return;
	if (typeof Bun === "undefined" || typeof Bun.version !== "string") return;
	const parse = (s: string): number[] | null => {
		const parts = s.split(".").slice(0, 3);
		if (parts.length < 3 || parts.some((p) => !/^\d+$/.test(p))) return null;
		return parts.map(Number);
	};
	const actual = parse(Bun.version);
	const floor = parse(LEAKY_BUN_CEILING);
	if (!actual || !floor) return;
	const cmp =
		(actual[0] ?? 0) - (floor[0] ?? 0) ||
		(actual[1] ?? 0) - (floor[1] ?? 0) ||
		(actual[2] ?? 0) - (floor[2] ?? 0);
	if (cmp >= 0) return;
	console.warn(
		`[webtransport] warn: Bun ${Bun.version} leaks one WritableStream per stream whose close is rejected (fixed in Bun ${LEAKY_BUN_CEILING}); long-running servers will exhaust memory — upgrade the runtime`,
	);
}

function escapePromLabelValue(v: unknown): string {
	return String(v)
		.replace(/\\/g, "\\\\")
		.replace(/\n/g, "\\n")
		.replace(/"/g, '\\"');
}

function sanitizePromLabelName(k: string): string {
	const safe = k.replace(/[^a-zA-Z0-9_]/g, "_");
	return /^[a-zA-Z_]/.test(safe) ? safe : `_${safe}`;
}

/**
 * Convert MetricsSnapshot to Prometheus exposition format (text).
 * Gauges: sessions_active, handshakes_in_flight, streams_active, session_tasks_active, stream_tasks_active, queued_bytes_global.
 * Counters: datagrams_in, datagrams_out, datagrams_dropped, backpressure_wait_total, backpressure_timeout_total, rate_limited_total, limit_exceeded_total.
 *
 * @example
 * ```ts
 * const snapshot = server.metricsSnapshot();
 * const text = metricsToPrometheus(snapshot, { server_id: "main" });
 * response.end(text); // Content-Type: text/plain; version=0.0.4
 * ```
 */
export function metricsToPrometheus(
	m: MetricsSnapshot,
	labels?: Record<string, string>,
): string {
	const baseLabels = labels
		? Object.entries(labels)
				.map(
					([k, v]) =>
						`${sanitizePromLabelName(k)}="${escapePromLabelValue(v)}"`,
				)
				.join(",")
		: "";
	const metricLabels = baseLabels ? `{${baseLabels}}` : "";
	const p = METRICS_PREFIX;
	const lines: string[] = [
		`# HELP ${p}sessions_active Current open sessions`,
		`# TYPE ${p}sessions_active gauge`,
		`${p}sessions_active${metricLabels} ${m.sessionsActive}`,
		`# HELP ${p}handshakes_in_flight Handshakes in progress`,
		`# TYPE ${p}handshakes_in_flight gauge`,
		`${p}handshakes_in_flight${metricLabels} ${m.handshakesInFlight}`,
		`# HELP ${p}streams_active Active streams`,
		`# TYPE ${p}streams_active gauge`,
		`${p}streams_active${metricLabels} ${m.streamsActive}`,
		`# HELP ${p}session_tasks_active Internal session tasks`,
		`# TYPE ${p}session_tasks_active gauge`,
		`${p}session_tasks_active${metricLabels} ${m.sessionTasksActive}`,
		`# HELP ${p}stream_tasks_active Internal stream tasks`,
		`# TYPE ${p}stream_tasks_active gauge`,
		`${p}stream_tasks_active${metricLabels} ${m.streamTasksActive}`,
		`# HELP ${p}queued_bytes_global Queued receive bytes plus queued stream-send bytes`,
		`# TYPE ${p}queued_bytes_global gauge`,
		`${p}queued_bytes_global${metricLabels} ${m.queuedBytesGlobal}`,
		`# HELP ${p}datagrams_in Datagrams received`,
		`# TYPE ${p}datagrams_in counter`,
		`${p}datagrams_in${metricLabels} ${m.datagramsIn}`,
		`# HELP ${p}datagrams_out Datagrams sent`,
		`# TYPE ${p}datagrams_out counter`,
		`${p}datagrams_out${metricLabels} ${m.datagramsOut}`,
		`# HELP ${p}datagrams_dropped Datagrams dropped`,
		`# TYPE ${p}datagrams_dropped counter`,
		`${p}datagrams_dropped${metricLabels} ${m.datagramsDropped}`,
		`# HELP ${p}backpressure_wait_total Failed datagram send budget reservation attempts`,
		`# TYPE ${p}backpressure_wait_total counter`,
		`${p}backpressure_wait_total${metricLabels} ${m.backpressureWaitCount}`,
		`# HELP ${p}backpressure_timeout_total Times backpressure timeout fired`,
		`# TYPE ${p}backpressure_timeout_total counter`,
		`${p}backpressure_timeout_total${metricLabels} ${m.backpressureTimeoutCount}`,
		`# HELP ${p}rate_limited_total Handshakes, stream opens and datagrams refused by a rate limit`,
		`# TYPE ${p}rate_limited_total counter`,
		`${p}rate_limited_total${metricLabels} ${m.rateLimitedCount}`,
		`# HELP ${p}limit_exceeded_total Sessions rejected (limits)`,
		`# TYPE ${p}limit_exceeded_total counter`,
		`${p}limit_exceeded_total${metricLabels} ${m.limitExceededCount}`,
		`# HELP ${p}tls_sni_cert_selections_total Handshakes served by hostname-specific SNI certs`,
		`# TYPE ${p}tls_sni_cert_selections_total counter`,
		`${p}tls_sni_cert_selections_total${metricLabels} ${m.sniCertSelections}`,
		`# HELP ${p}tls_default_cert_selections_total Handshakes served by the default certificate`,
		`# TYPE ${p}tls_default_cert_selections_total counter`,
		`${p}tls_default_cert_selections_total${metricLabels} ${m.defaultCertSelections}`,
		`# HELP ${p}tls_unknown_sni_rejected_total Handshakes rejected because SNI did not match a configured hostname`,
		`# TYPE ${p}tls_unknown_sni_rejected_total counter`,
		`${p}tls_unknown_sni_rejected_total${metricLabels} ${m.unknownSniRejectedCount}`,
	];

	if (m.streamsAbandoned !== undefined) {
		lines.push(
			`# HELP ${p}streams_abandoned_total Streams released by garbage collection (application stream leak)`,
			`# TYPE ${p}streams_abandoned_total counter`,
			`${p}streams_abandoned_total${metricLabels} ${m.streamsAbandoned}`,
		);
	}

	function emitHistogram(
		name: string,
		h: HistogramSnapshot | null | undefined,
	): void {
		if (!h) return;
		const raw = h as Record<string, unknown>;
		const le = (raw.le ?? []) as number[];
		const cumulativeCount = (raw.cumulativeCount ??
			raw.cumulative_count ??
			[]) as number[];
		const count = (raw.count ?? 0) as number;
		const sumSecs = (raw.sumSecs ?? raw.sum_secs ?? 0) as number;
		const bn = `${p}${name}`;
		lines.push(`# HELP ${bn}_seconds Latency histogram (seconds)`);
		lines.push(`# TYPE ${bn}_seconds histogram`);
		for (let i = 0; i < le.length; i++) {
			const v = le[i];
			const leVal =
				v === Infinity || v === undefined || v >= 1e308 ? "+Inf" : String(v);
			const bucketLabels = baseLabels
				? `{le="${leVal}",${baseLabels}}`
				: `{le="${leVal}"}`;
			lines.push(
				`${bn}_seconds_bucket${bucketLabels} ${Math.round(cumulativeCount[i] ?? 0)}`,
			);
		}
		const infBucketLabels = baseLabels
			? `{le="+Inf",${baseLabels}}`
			: `{le="+Inf"}`;
		lines.push(`${bn}_seconds_bucket${infBucketLabels} ${Math.round(count)}`);
		lines.push(`${bn}_seconds_count${metricLabels} ${Math.round(count)}`);
		lines.push(`${bn}_seconds_sum${metricLabels} ${sumSecs}`);
	}
	const mAny = m as Record<string, unknown>;
	emitHistogram(
		"handshake_latency",
		(mAny.handshakeLatency ?? mAny.handshake_latency) as
			| HistogramSnapshot
			| null
			| undefined,
	);
	emitHistogram(
		"datagram_enqueue_latency",
		(mAny.datagramEnqueueLatency ?? mAny.datagram_enqueue_latency) as
			| HistogramSnapshot
			| null
			| undefined,
	);
	emitHistogram(
		"stream_open_latency",
		(mAny.streamOpenLatency ?? mAny.stream_open_latency) as
			| HistogramSnapshot
			| null
			| undefined,
	);

	return lines.join("\n") + "\n";
}

// ---------------------------------------------------------------------------
// Native addon loader
// ---------------------------------------------------------------------------

import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import {
	candidateAddonPaths,
	detectLibc,
	devAddonDir,
	legacyDevBinaries,
	moduleDirOf,
	NATIVE_ADDON_OVERRIDE_ENV,
	resolveNativeTarget,
	unsupportedPlatformMessage,
} from "./native-loader.js";

const _require = createRequire(import.meta.url);
const PLATFORM = process.platform;
const ARCH = process.arch;
const NATIVE_LIBC = detectLibc(
	PLATFORM,
	(process as unknown as { report?: Parameters<typeof detectLibc>[1] }).report,
	existsSync,
	ARCH,
);
const NATIVE_TARGET = resolveNativeTarget(PLATFORM, ARCH, NATIVE_LIBC);
const NATIVE_MODULE_DIR = moduleDirOf(fileURLToPath(import.meta.url));
// Only the test helper's default search uses this; the real load goes through
// NATIVE_CANDIDATES, which gates the development directory on the workspace.
const NATIVE_DEV_DIR = devAddonDir(NATIVE_MODULE_DIR);
const NATIVE_CANDIDATES = candidateAddonPaths({
	moduleDir: NATIVE_MODULE_DIR,
	platform: PLATFORM,
	arch: ARCH,
	libc: NATIVE_LIBC,
	env: process.env,
	exists: existsSync,
});
type RequireLike = (id: string) => unknown;
type NativeLoadFailure = { request: string; message: string };
type NativeLoadResult = {
	addon: NativeAddon | undefined;
	failures: NativeLoadFailure[];
};
type NativeLogEvent = {
	level?: "debug" | "info" | "warn" | "error";
	msg?: string;
	sessionId?: string;
	peerIp?: string;
	peerPort?: number;
};
type NativeServerSessionEvent =
	| {
			name: "session";
			id: string;
			peerIp: string;
			peerPort: number;
	  }
	| {
			name: "session_closed";
			id: string;
			code: number;
			reason: string;
	  };
type NativeClientSessionEvent = {
	name: "session_closed";
	id: string;
	code: number;
	reason: string;
};
type NativeBidiStreamHandle = {
	readonly id: number;
	// Never-reject sentinels: string results are error codes (see
	// unwrapNativeValue) — rejected async napi calls leak handle refs.
	read(): Promise<Uint8Array | string | null>;
	/** Coalescing read (see stream-chunk-batch.ts). Optional so an override
	 * addon without it degrades to `read` instead of throwing. */
	readBatch?: (maxBytes: number) => Promise<Uint8Array | string | null>;
	/** Cross-stream delivery feeder (read-group.ts); optional like readBatch. */
	feedReadGroup?: GroupFeedableHandle["feedReadGroup"];
	write(chunk: Buffer | Uint8Array): Promise<string | null>;
	finish(): Promise<string | null> | void;
	finishWait?: () => Promise<string | null> | void;
	reset?: (code?: number) => void;
	stopSending?: (code?: number) => void;
	dispose?: () => void;
};
type NativeSendStreamHandle = {
	readonly id: number;
	write(chunk: Buffer | Uint8Array): Promise<string | null>;
	finish?: () => Promise<string | null> | void;
	finishWait?: () => Promise<string | null> | void;
	reset?: (code?: number) => void;
	stopSending?: (code?: number) => void;
	dispose?: () => void;
};
type NativeRecvStreamHandle = {
	readonly id: number;
	read(): Promise<Uint8Array | string | null>;
	readBatch?: (maxBytes: number) => Promise<Uint8Array | string | null>;
	feedReadGroup?: GroupFeedableHandle["feedReadGroup"];
	reset?: (code?: number) => void;
	stopSending?: (code?: number) => void;
	dispose?: () => void;
};
interface NativeSessionHandle {
	id: string;
	peerIp: string;
	peerPort: number;
	close(code: number | null, reason: string | null): void;
	sendDatagram(data: Buffer | Uint8Array): Promise<string | null>;
	/** Non-parking send. Returns null when queued, `E_WOULD_BLOCK` when the
	 * caller must fall back to {@link sendDatagram}, or an error code. Optional
	 * so an older override addon still works — it just keeps paying a promise
	 * (and a host event-loop reference) per datagram. */
	trySendDatagram?: (data: Buffer | Uint8Array) => string | null;
	/** Batched datagram send. Resolves `{sent, code?}` with prefix semantics —
	 * it never rejects, for the same reason `readDatagramBatch` does not.
	 * Required rather than optional-with-fallback: it is version-bound with the
	 * bundled prebuild, so a caller that drops it must fail to compile rather
	 * than silently degrade. */
	sendDatagramBatch: (
		datagrams: Uint8Array[],
		/** Milliseconds the caller-visible call has already spent, so a chunked
		 * array shares one backpressure deadline instead of one per crossing. */
		elapsedMs?: number,
	) => Promise<NativeDatagramBatchResult>;
	readDatagram(): Promise<Uint8Array | null>;
	/** Batched datagram read. Resolves a non-empty array, or `null` at
	 * EOF/close — it never rejects. Required, not optional-with-fallback: it is
	 * version-bound with the bundled prebuild, so a caller that drops it must
	 * fail to compile rather than silently degrade to the legacy path. A
	 * mismatched *override* addon is still caught at runtime by the first-pull
	 * guard in {@link iterateIncomingDatagrams}. */
	readDatagramBatch: (max: number) => Promise<Uint8Array[] | null>;
	discardDatagram?: (timeoutMs?: number) => Promise<boolean | null>;
	discardDatagrams?: (timeoutMs?: number) => Promise<number | null>;
	discardBidiStreams?: (timeoutMs?: number) => Promise<number | null>;
	discardUniStreams?: (timeoutMs?: number) => Promise<number | null>;
	enableBidiDiscard?: () => void;
	enableUniDiscard?: () => void;
	createBidiStream(): Promise<NativeBidiStreamHandle | string>;
	createUniStream(): Promise<NativeSendStreamHandle | string>;
	waitBidiCapacity?: (remainingMs: number) => Promise<void>;
	waitUniCapacity?: (remainingMs: number) => Promise<void>;
	acceptBidiStream(): Promise<NativeBidiStreamHandle | null>;
	acceptUniStream(): Promise<NativeRecvStreamHandle | null>;
	handleBidiProbe?: () => Promise<boolean>;
	handleUniProbe?: () => Promise<number>;
	metricsSnapshot(): SessionMetricsSnapshot;
	connectionStats?(): QuicConnectionStats | null;
	pathMaxDatagramSize?: () => number | null;
	/** min(configured limits.maxDatagramSize, path maximum). Client handles only. */
	maxDatagramSize?: () => number;
	/** 0-RTT getters (absent on older prebuilt addons). */
	has0Rtt?: boolean;
	accepted0Rtt?: boolean;
	handshakeConfirmed?: boolean;
	/** Session drain (absent on older prebuilt addons). */
	drain?: () => void;
	waitDraining?: () => Promise<void>;
	/** Connection-scoped H3 GOAWAY send (absent on older prebuilt addons). */
	goAway?: () => void;
}
type NativeConnectSessionHandle = {
	id: string;
	close(code: number | null, reason: string | null): void;
	peerIp?: string;
	peerPort?: number;
} & Partial<NativeSessionHandle>;
interface NativeServerHandle {
	port: number;
	/** Diagnostic, unstable (egress pacer); may be absent on older addons. */
	__pacerStatsSnapshot?(): number;
	__pacerStatsJson?(token?: number): string;
	close(): Promise<void>;
	updateCert(certPem: string, keyPem: string): Promise<void>;
	updateTls(configJson: string): Promise<void>;
	replaceSniCerts(json: string): Promise<void>;
	upsertSniCert(
		serverName: string,
		certPem: string,
		keyPem: string,
	): Promise<void>;
	removeSniCert(serverName: string): Promise<void>;
	setUnknownSniPolicy(policy: string): Promise<void>;
	tlsSnapshot(): ServerTlsSnapshot;
	/** Synchronous one-payload-to-many-sessions send. Returns the failures-only
	 * envelope; never rejects and never throws for a transport condition.
	 * Required rather than optional-with-fallback: it is version-bound with the
	 * bundled prebuild, so a caller that drops it must fail to compile rather
	 * than silently degrade to a per-target loop. */
	sendDatagramMirror(
		targets: string[],
		payload: Uint8Array,
	): NativeDatagramMirrorResult;
	/** Paced sibling of the above. Optional-with-fallback rather than required:
	 * unlike `sendDatagramMirror` this one has a meaningful "not on this addon"
	 * answer, and conflating it with "the knob is off" is the defect `5443704`
	 * fixed for the stats accessors. The facade turns absence into its own
	 * message. */
	sendDatagramMirrorPaced?(
		targets: string[],
		payload: Uint8Array,
	): NativeDatagramMirrorAdmission;
	/** Drain-on-poll reader for deferred paced failures. Absent on addons
	 * without the pacer, where the facade answers with an empty batch. */
	readMirrorReports?(max?: number): NativeMirrorReport[];
	/** Absent on addons built without the reflector; feature detection is
	 * method presence (spec §3), as for `sendDatagramMirrorPaced`. */
	setDatagramReflector?(rule: unknown): void;
	/** Effective server-runtime worker count; version-bound with the prebuild. */
	serverWorkerThreads(): number;
	/** Endpoint-driver placement ("shared" | "dedicated"); version-bound with the prebuild. */
	serverRecvRuntime(): string;
	/** ACK cadence requested of the client ("default" | "relaxed"); version-bound with the prebuild. */
	serverAckCadence(): string;
	/** UDP server send buffer bytes (0 = upstream default bind path); version-bound with the prebuild. */
	serverUdpSendBufferBytes(): number;
	/** UDP send batch size (0 = off); version-bound with the prebuild. */
	serverUdpSendBatch(): number;
	/** Datagram driver read path; version-bound with the prebuild. */
	serverDatagramDriver(): string;
	/** Linux sendmmsg EAGAIN policy; version-bound with the prebuild. */
	serverUdpSendEagainMode(): string;
	serverReflectRingBypass(): string;
	metricsSnapshot(): InternalMetricsSnapshot;
	__sendPathDiagnostics?(phase?: string): string;
}
interface NativeAddon {
	ServerHandle: new (
		port: number,
		host: string,
		debug: boolean,
		tlsConfigJson: string,
		limitsJson: string,
		rateLimitsJson: string,
		serverOptsJson: string,
		onSessionEvents: (events: NativeServerSessionEvent[]) => void,
		onLog?: (events: NativeLogEvent[]) => void,
	) => NativeServerHandle;
	SessionHandle: new (
		id: string,
		peerIp: string,
		peerPort: number,
	) => NativeSessionHandle;
	ClientSessionHandle: new (
		id: string,
		peerIp: string,
		peerPort: number,
	) => NativeSessionHandle;
	connect(
		url: string,
		optsJson: string,
		onClosed: (events: NativeClientSessionEvent[]) => void,
		cb: (err: unknown, handleId?: string) => void,
		onLog?: (events: NativeLogEvent[]) => void,
	): void;
	takeClientSession(handleId: string): NativeSessionHandle | undefined;
	/** Blocks until locally closed client sessions finish closing; returns how many did not. */
	flushClientCloses?: (timeoutMs: number) => number;
	clientPoolMetricsSnapshot(): {
		hits: number;
		misses: number;
		evictIdle?: number;
		evictBroken?: number;
	};
	nativeStreamHandlesSnapshot?: () => {
		bidiHandlesLive: number;
		uniSendHandlesLive: number;
		uniRecvHandlesLive: number;
	};
	/** Leak-forensics: futures currently parked per instrumented await
	 * (absent on older prebuilt addons). Diagnostic only. */
	nativeAwaitProbeSnapshot?: () => Record<string, number>;
	/** Event batcher tasks still running, server and client (absent on older
	 * prebuilt addons). Diagnostic only. */
	nativeEventBatchersLive?: () => number;
	/** Which payload delivery path this process resolved: exactly
	 * `"arraybuffer"` or `"buffer-copy"` (absent on older prebuilt addons). */
	nativePayloadDeliveryMode?: () => string;
	/** Inclusive payload size at or below which delivery stays engine-owned
	 * (absent on older prebuilt addons). Diagnostic only. */
	nativePayloadEngineOwnedMaxBytes?: () => number;
	/** The QUIC flow-control config a limits JSON resolves to (absent on older
	 * prebuilt addons). Pure function of its argument; diagnostic only. */
	nativeTransportWindows?: (limitsJson: string) => {
		streamReceiveWindow: number;
		receiveWindow: number;
		sendWindow: number;
		datagramChannelCapacity: number;
	};
	/** Test seam: runs payloads through napi-rs's real per-element array
	 * conversion (absent on older prebuilt addons). Never used in production. */
	materializePayloadBatchForTests?: (
		payloads: (Buffer | Uint8Array)[],
	) => Uint8Array[];
	/** Force-return freed native allocator memory to the OS (absent on older prebuilt addons). */
	releaseNativeMemory?: () => boolean;
	/** 0-RTT vault (absent on older prebuilt addons). */
	exportZeroRttVault?(
		optsJson: string,
		serverName?: string | null,
	): string | null;
	importZeroRttVault?(optsJson: string, token: string): boolean;
}
interface NativeConnectOnlyAddon {
	connect(
		url: string,
		optsJson: string,
		onClosed: (events: NativeClientSessionEvent[]) => void,
		cb: (err: unknown, handleId?: string) => void,
		onLog?: (events: NativeLogEvent[]) => void,
	): void;
	takeClientSession(handleId: string): NativeConnectSessionHandle | undefined;
}

function tryLoadNativeAddon(
	requireFn: RequireLike,
	bases: string[] = [NATIVE_DEV_DIR],
	candidates: string[] = legacyDevBinaries(PLATFORM, ARCH),
	explicitRequests: string[] = [],
): NativeLoadResult {
	const failures: NativeLoadFailure[] = [];
	for (const request of explicitRequests) {
		try {
			return { addon: requireFn(request) as NativeAddon, failures };
		} catch (err) {
			failures.push({
				request,
				message: err instanceof Error ? err.message : String(err),
			});
		}
	}
	if (explicitRequests.length > 0) {
		return { addon: undefined, failures };
	}
	for (const base of bases) {
		for (const candidate of candidates) {
			const request = `${base}/${candidate}`;
			try {
				return { addon: requireFn(request) as NativeAddon, failures };
			} catch (err) {
				failures.push({
					request,
					message: err instanceof Error ? err.message : String(err),
				});
			}
		}
	}
	return { addon: undefined, failures };
}

function nativeAddonOverrideRequestsFromEnv(
	envValue = process.env[NATIVE_ADDON_OVERRIDE_ENV],
): string[] {
	const trimmed = envValue?.trim();
	return trimmed ? [trimmed] : [];
}

function buildNativeAddonLoadErrorMessage(
	failures: NativeLoadFailure[],
	maxEntries = 6,
): string {
	if (failures.length === 0) {
		return "Native addon not loaded; no load attempts were recorded.";
	}
	const shown = failures.slice(0, maxEntries);
	const details = shown.map((f) => `- ${f.request}: ${f.message}`).join("\n");
	const omitted = failures.length - shown.length;
	const suffix = omitted > 0 ? `\n- ... and ${omitted} more attempt(s)` : "";
	return `Native addon not loaded. Candidate load errors:\n${details}${suffix}`;
}

const nativeLoad = tryLoadNativeAddon(
	_require,
	[],
	[],
	NATIVE_CANDIDATES.paths,
);
const native = nativeLoad.addon as NativeAddon | undefined;
const nativeLoadFailures = nativeLoad.failures;
{
	// Cross-stream delivery (read-group.ts), on unless
	// WEBTRANSPORT_STREAM_READ_GROUP=0; an addon without the
	// class leaves every readable on the direct pull.
	const ReadGroup = (
		native as { StreamReadGroup?: new () => NativeReadGroup } | undefined
	)?.StreamReadGroup;
	configureReadGroup(ReadGroup ? () => new ReadGroup() : null);
}

function getNativeOrThrow(): NativeAddon {
	if (native) return native;
	if (!NATIVE_TARGET.supported && !NATIVE_CANDIDATES.overridden) {
		throw new WebTransportError(
			E_INTERNAL,
			unsupportedPlatformMessage(
				PLATFORM,
				ARCH,
				NATIVE_LIBC,
				NATIVE_TARGET.reason,
			),
		);
	}
	throw new Error(buildNativeAddonLoadErrorMessage(nativeLoadFailures));
}

// ---------------------------------------------------------------------------
// Incoming-datagram delivery
// ---------------------------------------------------------------------------

const DATAGRAM_BATCH_ENV = "WEBTRANSPORT_DATAGRAM_BATCH";
/**
 * Unsupported internal knob, not public API (docs/OPERATIONS.md,
 * "Unsupported tuning knobs"): it only arms the counters, and the counters are
 * readable through `__TESTING__.datagramBatchDiagnosticsSnapshotForTests()`
 * alone — the same unstable seam every excluded surface uses.
 */
const DATAGRAM_BATCH_DIAGNOSTICS_ENV =
	"WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS";
const DEFAULT_DATAGRAM_BATCH = 64;
const MAX_DATAGRAM_BATCH = DATAGRAM_BATCH_MAX;
const DATAGRAM_BATCH_MISMATCH_MESSAGE =
	"E_INTERNAL: native addon/JavaScript version mismatch; rebuild the matching prebuild";

/**
 * Resolve the datagram batch size from its raw environment value.
 *
 * Anything that is not a plain decimal integer — empty, non-numeric,
 * fractional, exponential, hex, Infinity — is "invalid" and falls back to the
 * default. Values that *are* decimal integers are clamped into `0..256`, so a
 * negative request means 0 (the legacy one-at-a-time path) rather than the
 * default.
 */
function parseDatagramBatchSize(raw: string | undefined): number {
	if (raw === undefined) return DEFAULT_DATAGRAM_BATCH;
	const trimmed = raw.trim();
	if (!/^[+-]?\d+$/.test(trimmed)) return DEFAULT_DATAGRAM_BATCH;
	const value = Number(trimmed);
	// Not redundant with the regex: a decimal-integer string long enough to
	// overflow a double (309+ digits) matches it and still converts to
	// Infinity, which the spec classifies as invalid rather than as a clamp.
	if (!Number.isFinite(value)) return DEFAULT_DATAGRAM_BATCH;
	if (value <= 0) return 0;
	return value > MAX_DATAGRAM_BATCH ? MAX_DATAGRAM_BATCH : value;
}

// Both knobs are read exactly once, here, so a process cannot change delivery
// shape halfway through a session's lifetime.
const datagramBatchSize = parseDatagramBatchSize(
	process.env[DATAGRAM_BATCH_ENV],
);
const datagramBatchDiagnosticsEnabled =
	process.env[DATAGRAM_BATCH_DIAGNOSTICS_ENV] === "1";

type DatagramBatchDiagnostics = {
	legacyReadCalls: number;
	batchReadCalls: number;
	materializedItems: number;
	yieldedItems: number;
	maxBatchSize: number;
	meanBatchSize: number;
	abandonedItems: number;
};

const datagramBatchCounters = {
	legacyReadCalls: 0,
	batchReadCalls: 0,
	materializedItems: 0,
	yieldedItems: 0,
	maxBatchSize: 0,
	abandonedItems: 0,
};

function datagramBatchDiagnosticsSnapshot(): DatagramBatchDiagnostics {
	const c = datagramBatchCounters;
	return {
		legacyReadCalls: c.legacyReadCalls,
		batchReadCalls: c.batchReadCalls,
		materializedItems: c.materializedItems,
		yieldedItems: c.yieldedItems,
		maxBatchSize: c.maxBatchSize,
		meanBatchSize:
			c.batchReadCalls > 0 ? c.materializedItems / c.batchReadCalls : 0,
		abandonedItems: c.abandonedItems,
	};
}

/** What the native non-parking send returns when the byte budget is full. */
const DATAGRAM_SEND_WOULD_BLOCK = "E_WOULD_BLOCK";

/**
 * Escape hatch back to a native promise per datagram
 * (`WEBTRANSPORT_DATAGRAM_SEND_SYNC=0`), read once at module load like the
 * other native-path knobs. It exists to make the host-loop reference class
 * reproducible on demand: with the promise-free send off, an echo server under
 * overload can again outlive its own `close()`.
 */
const datagramSyncSendEnabled =
	process.env.WEBTRANSPORT_DATAGRAM_SEND_SYNC !== "0";

/**
 * Send without handing JavaScript a native promise.
 *
 * An async N-API call is not free on the host side: napi-rs backs every promise
 * it returns with a ThreadsafeFunction, and a live TSFN is a reference on the
 * event loop that the addon cannot see or count — the Rust future finishing and
 * that reference being released are two different events. A datagram that has
 * queue budget does not need any of it, so it takes the synchronous call and
 * never creates the reference; only a send that must wait falls back.
 *
 * Returns true when the datagram is queued and the caller is done, false when
 * the caller must fall back to the parking send. A real failure throws, exactly
 * as the parking path's error envelope does.
 */
function sendDatagramWithoutPromise(
	handle: Pick<NativeSessionHandle, "trySendDatagram">,
	payload: Buffer | Uint8Array,
): boolean {
	if (!datagramSyncSendEnabled) return false;
	const trySend = handle.trySendDatagram;
	if (typeof trySend !== "function") return false;
	const code = trySend.call(handle, payload);
	if (code === DATAGRAM_SEND_WOULD_BLOCK) return false;
	unwrapNativeVoid(code);
	return true;
}

type DatagramSource = Pick<NativeSessionHandle, "readDatagram"> & {
	readDatagramBatch?: (max: number) => Promise<Uint8Array[] | null>;
};

type DatagramIterator = (
	handle: DatagramSource,
	isClosed: () => boolean,
	batchSize: number,
	mapError: (err: unknown) => unknown,
) => AsyncGenerator<Uint8Array, void, undefined>;

function datagramBatchMismatchError(): WebTransportError {
	return new WebTransportError(
		E_INTERNAL as ErrorCode,
		DATAGRAM_BATCH_MISMATCH_MESSAGE,
	);
}

/**
 * The production incoming-datagram loop for both native session classes.
 *
 * `batchSize === 0` keeps the legacy one-call-per-datagram path; anything else
 * uses the batched N-API call and drains the returned array fully before asking
 * for the next one. Session-close failures end the iteration like an EOF, which
 * is what both callers did before batching existed.
 */
const iterateIncomingDatagrams: DatagramIterator = async function* (
	handle,
	isClosed,
	batchSize,
	mapError,
) {
	if (batchSize === 0) {
		while (!isClosed()) {
			let datagram: Uint8Array | null;
			try {
				datagram = await handle.readDatagram();
			} catch (err) {
				if (isSessionCloseError(err)) return;
				throw mapError(err);
			}
			if (!datagram) return;
			yield datagram;
		}
		return;
	}
	const readBatch = handle.readDatagramBatch;
	if (typeof readBatch !== "function") throw datagramBatchMismatchError();
	while (!isClosed()) {
		let batch: Uint8Array[] | null;
		try {
			batch = await readBatch.call(handle, batchSize);
		} catch (err) {
			if (isSessionCloseError(err)) return;
			throw mapError(err);
		}
		if (!batch || batch.length === 0) return;
		for (const datagram of batch) yield datagram;
	}
};

/**
 * Counter-carrying twin of {@link iterateIncomingDatagrams}. It is a separate
 * generator rather than a flag inside the production one so that the disabled
 * case has no diagnostic branch at all in its per-item path.
 */
const iterateIncomingDatagramsInstrumented: DatagramIterator = async function* (
	handle,
	isClosed,
	batchSize,
	mapError,
) {
	const counters = datagramBatchCounters;
	if (batchSize === 0) {
		while (!isClosed()) {
			let datagram: Uint8Array | null;
			try {
				counters.legacyReadCalls++;
				datagram = await handle.readDatagram();
			} catch (err) {
				if (isSessionCloseError(err)) return;
				throw mapError(err);
			}
			if (!datagram) return;
			counters.materializedItems++;
			counters.yieldedItems++;
			yield datagram;
		}
		return;
	}
	const readBatch = handle.readDatagramBatch;
	if (typeof readBatch !== "function") throw datagramBatchMismatchError();
	while (!isClosed()) {
		let batch: Uint8Array[] | null;
		try {
			counters.batchReadCalls++;
			batch = await readBatch.call(handle, batchSize);
		} catch (err) {
			if (isSessionCloseError(err)) return;
			throw mapError(err);
		}
		if (!batch || batch.length === 0) return;
		counters.materializedItems += batch.length;
		if (batch.length > counters.maxBatchSize)
			counters.maxBatchSize = batch.length;
		let delivered = 0;
		try {
			for (const datagram of batch) {
				delivered++;
				counters.yieldedItems++;
				yield datagram;
			}
		} finally {
			counters.abandonedItems += batch.length - delivered;
		}
	}
};

// Selected once, at module initialization — never per generator and never per
// item. Task 7's floor benchmark imports this same binding.
const createIncomingDatagramIterator: DatagramIterator =
	datagramBatchDiagnosticsEnabled
		? iterateIncomingDatagramsInstrumented
		: iterateIncomingDatagrams;

// ---------------------------------------------------------------------------
// Server session implementation
// ---------------------------------------------------------------------------

class NativeServerSession implements ServerSession {
	#nativeHandle: NativeSessionHandle;
	#closedPromise: Promise<CloseInfo>;
	#closed = false;
	#requestedCloseInfo: CloseInfo | null = null;
	#streamOpenWaitTimeoutMs: number;
	#incomingDatagramsCache: AsyncIterable<Uint8Array> | null = null;
	#drainingPromise: Promise<void> | null = null;
	#incomingBidiCache: ReadableStream<WebTransportBidirectionalStream> | null =
		null;
	#incomingUniCache: ReadableStream<WebTransportReceiveStream> | null = null;
	/**
	 * Streams opened as W3C pairs (`/portable`), held until they finish or the
	 * session ends, like the accepted ones.
	 */
	#webStreams = new Set<ServerStreamResource>();

	#has0Rtt: boolean;
	#handshakeConfirmedLatch = false;

	constructor(
		nativeHandle: NativeSessionHandle,
		closedPromise: Promise<CloseInfo>,
		streamOpenWaitTimeoutMs: number,
	) {
		this.#nativeHandle = nativeHandle;
		this.#streamOpenWaitTimeoutMs = streamOpenWaitTimeoutMs;
		// Snapshot: fixed for the session's lifetime, and must survive the
		// native registry entry being removed at close.
		this.#has0Rtt = nativeHandle.has0Rtt ?? false;
		// A session this side closed reports what it asked for: the native
		// event carries the transport's own code (H3_NO_ERROR, 256) for a
		// locally initiated close, not the application code.
		this.#closedPromise = closedPromise.then(
			(info) => this.#requestedCloseInfo ?? normalizeCloseInfo(info, undefined),
		);
		this.#closedPromise.then(() => {
			this.#closed = true;
			for (const stream of this.#webStreams) stream.endWithSession();
			this.#webStreams.clear();
		});
		registerSessionWebStreams(this, {
			createBidirectionalStream: async (options) => {
				const handle = await this.#openNativeStream("bidi", options);
				return this.#trackWebStream((onDisposed) => {
					const { resource, stream } = createServerBidiWebStreams(
						handle as NativeBidiStreamHandle,
						onDisposed,
					);
					return { resource, value: stream };
				});
			},
			createUnidirectionalStream: async (options) => {
				const handle = await this.#openNativeStream("uni", options);
				return this.#trackWebStream((onDisposed) => {
					const { resource, writable } = createServerSendWebStream(
						handle as NativeSendStreamHandle,
						onDisposed,
					);
					return { resource, value: writable };
				});
			},
		});
	}

	/** Open a native stream, waiting for a slot under `waitUntilAvailable`. */
	async #openNativeStream(
		kind: "bidi" | "uni",
		options?: StreamOpenOptions,
	): Promise<unknown> {
		if (this.#closed)
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		const open =
			kind === "bidi"
				? () => this.#nativeHandle.createBidiStream()
				: () => this.#nativeHandle.createUniStream();
		try {
			return await openStreamWithWait(
				() => open().then(unwrapNativeValue),
				options,
				this.#streamOpenWaitTimeoutMs,
				() => this.#closed,
				boundNativeCapacityWait(this.#nativeHandle, kind),
			);
		} catch (err) {
			throw toWebTransportError(err);
		}
	}

	#trackWebStream<T>(
		wrap: (onDisposed: (resource: ServerStreamResource) => void) => {
			resource: ServerStreamResource;
			value: T;
		},
	): T {
		const { resource, value } = wrap((r) => this.#webStreams.delete(r));
		if (this.#closed) resource.endWithSession();
		else this.#webStreams.add(resource);
		return value;
	}

	get id(): string {
		return this.#nativeHandle.id;
	}

	get peer(): { ip: string; port: number } {
		return {
			ip: this.#nativeHandle.peerIp,
			port: this.#nativeHandle.peerPort,
		};
	}

	get has0Rtt(): boolean {
		return this.#has0Rtt;
	}

	get accepted0Rtt(): boolean {
		// Server side: a request readable from early data was accepted.
		return this.#has0Rtt;
	}

	get handshakeConfirmed(): boolean {
		if (!this.#handshakeConfirmedLatch) {
			this.#handshakeConfirmedLatch =
				this.#nativeHandle.handshakeConfirmed ?? true;
		}
		return this.#handshakeConfirmedLatch;
	}

	get ready(): Promise<void> {
		// Server sessions are already handshake-complete when onSession fires
		return Promise.resolve();
	}

	get closed(): Promise<CloseInfo> {
		return this.#closedPromise;
	}

	get draining(): Promise<void> {
		// Raced against `closed` so a session that ends without the peer ever
		// draining does not leave this pending forever. An older prebuilt addon
		// has no waitDraining, in which case close is the only signal available.
		this.#drainingPromise ??= Promise.race(
			[
				this.#nativeHandle.waitDraining?.(),
				this.#closedPromise.then(
					() => undefined,
					() => undefined,
				),
			].filter((p): p is Promise<void> => p !== undefined),
		);
		return this.#drainingPromise;
	}

	close(info?: CloseInfo): void {
		validateCloseInfo(info);
		if (!this.#closed) {
			this.#requestedCloseInfo = normalizeCloseInfo(info);
			try {
				this.#nativeHandle.close(info?.code ?? null, info?.reason ?? null);
			} catch (err) {
				this.#requestedCloseInfo = null;
				throw err;
			}
			this.#closed = true;
		}
	}

	drain(): void {
		if (!this.#closed) this.#nativeHandle.drain?.();
	}

	goAway(): void {
		if (!this.#closed) this.#nativeHandle.goAway?.();
	}

	async sendDatagram(data: BufferSource): Promise<void> {
		if (this.#closed)
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		const bytes = toUint8Array(data);
		try {
			const buf = Buffer.isBuffer(data) ? data : Buffer.from(bytes);
			if (sendDatagramWithoutPromise(this.#nativeHandle, buf)) return;
			unwrapNativeVoid(await this.#nativeHandle.sendDatagram(buf));
		} catch (err) {
			throw toWebTransportError(err);
		}
	}

	sendDatagramBatch(
		datagrams: readonly Uint8Array[],
	): Promise<{ sent: number; error?: WebTransportError }> {
		if (this.#closed)
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		const handle = this.#nativeHandle;
		return sendDatagramBatchChunked(
			(chunk, elapsedMs) => handle.sendDatagramBatch(chunk, elapsedMs),
			datagrams,
		).then(({ sent, code }) =>
			code === undefined
				? { sent }
				: { sent, error: toWebTransportError(new Error(code)) },
		);
	}

	incomingDatagrams(): AsyncIterable<Uint8Array> {
		if (!this.#incomingDatagramsCache) {
			this.#incomingDatagramsCache = createIncomingDatagramIterator(
				this.#nativeHandle,
				() => this.#closed,
				datagramBatchSize,
				(err) => toWebTransportError(err),
			);
		}
		return this.#incomingDatagramsCache;
	}

	/** @internal Consume one queued datagram without materializing its payload. */
	async discardIncomingDatagram(
		timeoutMs?: number,
	): Promise<boolean | null | undefined> {
		if (!this.#nativeHandle.discardDatagram) return undefined;
		if (this.#closed) return null;
		try {
			return await this.#nativeHandle.discardDatagram(timeoutMs);
		} catch (err) {
			if (isSessionCloseError(err)) return null;
			throw toWebTransportError(err);
		}
	}

	/** @internal Consume queued datagrams without materializing payloads. */
	async discardIncomingDatagrams(
		timeoutMs?: number,
	): Promise<number | null | undefined> {
		if (!this.#nativeHandle.discardDatagrams) return undefined;
		if (this.#closed) return null;
		try {
			return await this.#nativeHandle.discardDatagrams(timeoutMs);
		} catch (err) {
			if (isSessionCloseError(err)) return null;
			throw toWebTransportError(err);
		}
	}

	/** @internal Consume accepted bidi streams without materializing wrappers. */
	async discardIncomingBidiStreams(
		timeoutMs?: number,
	): Promise<number | null | undefined> {
		if (!this.#nativeHandle.discardBidiStreams) return undefined;
		if (this.#closed) return null;
		try {
			return await this.#nativeHandle.discardBidiStreams(timeoutMs);
		} catch (err) {
			if (isSessionCloseError(err)) return null;
			throw toWebTransportError(err);
		}
	}

	/** @internal Consume accepted uni streams without materializing wrappers. */
	async discardIncomingUniStreams(
		timeoutMs?: number,
	): Promise<number | null | undefined> {
		if (!this.#nativeHandle.discardUniStreams) return undefined;
		if (this.#closed) return null;
		try {
			return await this.#nativeHandle.discardUniStreams(timeoutMs);
		} catch (err) {
			if (isSessionCloseError(err)) return null;
			throw toWebTransportError(err);
		}
	}

	/** @internal Load/evidence path: handle one ordered bidi probe in Rust. */
	async __handleIncomingBidiProbe(): Promise<boolean> {
		if (this.#closed) return false;
		try {
			return (await this.#nativeHandle.handleBidiProbe?.()) ?? false;
		} catch (err) {
			if (isSessionCloseError(err)) return false;
			throw toWebTransportError(err);
		}
	}

	/** @internal Load/evidence path: handle one ordered uni probe in Rust. */
	async __handleIncomingUniProbe(): Promise<number> {
		if (this.#closed) return 0;
		try {
			return (await this.#nativeHandle.handleUniProbe?.()) ?? 0;
		} catch (err) {
			if (isSessionCloseError(err)) return 0;
			throw toWebTransportError(err);
		}
	}

	/** @internal Switch subsequent load streams to the native discard path. */
	__enableIncomingBidiDiscard(): void {
		this.#nativeHandle.enableBidiDiscard?.();
	}

	/** @internal Switch subsequent load streams to the native discard path. */
	__enableIncomingUniDiscard(): void {
		this.#nativeHandle.enableUniDiscard?.();
	}

	async createBidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<Duplex> {
		const nativeStream = (await this.#openNativeStream("bidi", options)) as any;
		return new BidiStream({
			handleId: nativeStream?.id ?? 0,
			nativeHandle: nativeStream,
		});
	}

	get incomingBidirectionalStreams(): ReadableStream<WebTransportBidirectionalStream> {
		if (!this.#incomingBidiCache) {
			this.#incomingBidiCache = createServerIncomingBidiStreams(
				this.#nativeHandle,
				() => this.#closed,
				this.#closedPromise,
			);
		}
		return this.#incomingBidiCache;
	}

	async createUnidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<Writable> {
		const nativeStream = (await this.#openNativeStream("uni", options)) as any;
		return new SendStream({
			handleId: nativeStream?.id ?? 0,
			nativeHandle: nativeStream,
		});
	}

	get incomingUnidirectionalStreams(): ReadableStream<WebTransportReceiveStream> {
		if (!this.#incomingUniCache) {
			this.#incomingUniCache = createServerIncomingUniStreams(
				this.#nativeHandle,
				() => this.#closed,
				this.#closedPromise,
			);
		}
		return this.#incomingUniCache;
	}

	metricsSnapshot(): SessionMetricsSnapshot {
		return this.#nativeHandle.metricsSnapshot();
	}

	/** Wire-level QUIC stats from the native layer, or null when unavailable. */
	/** @internal */
	_connectionStats(): QuicConnectionStats | null {
		return typeof this.#nativeHandle.connectionStats === "function"
			? (this.#nativeHandle.connectionStats() ?? null)
			: null;
	}
}

// ---------------------------------------------------------------------------
// createServer
// ---------------------------------------------------------------------------

/** Registered maxima, mirrored from egress_pacer.rs (`PPS_MAX`, `QUEUE_MS_MAX`). */
const EGRESS_PACER_PPS_MAX = 1_000_000;
const EGRESS_PACER_QUEUE_MS_MAX = 5_000;

/** Why an `egressPacer` option is malformed, or `null` when it is not. */
function egressPacerOptionsError(value: unknown): string | null {
	if (!isPlainOptionsObject(value)) return "egressPacer must be an object";
	const unknownKey = unknownOptionError(
		value,
		EGRESS_PACER_OPTION_KEYS,
		"egressPacer",
	);
	if (unknownKey !== null) return unknownKey;
	const { pps, clump, queueMs } = value as Record<string, unknown>;
	if (
		typeof pps !== "number" ||
		!Number.isInteger(pps) ||
		pps < 1 ||
		pps > EGRESS_PACER_PPS_MAX
	)
		return `egressPacer.pps must be an integer 1..${EGRESS_PACER_PPS_MAX}`;
	if (
		clump !== undefined &&
		(typeof clump !== "number" ||
			!Number.isInteger(clump) ||
			clump < 1 ||
			clump > 64)
	)
		return "egressPacer.clump must be an integer 1..64";
	if (
		queueMs !== undefined &&
		(typeof queueMs !== "number" ||
			!Number.isInteger(queueMs) ||
			queueMs < 1 ||
			queueMs > EGRESS_PACER_QUEUE_MS_MAX)
	)
		return `egressPacer.queueMs must be an integer 1..${EGRESS_PACER_QUEUE_MS_MAX}`;
	return null;
}

/**
 * Forward the pacer's diagnostic accessors, or forward nothing.
 *
 * The facade closes over the native handle, so without these the pacer's own
 * counters are unreachable from bench code. Pure accessors — they cannot
 * influence pacing or any measured path.
 *
 * The absence is the point. A current addon answers `"{}"` when the pacer knob
 * is off, so a forward that substituted `"{}"` for a method the addon does not
 * have would make a stale addon read as a deliberate unpaced run: a paced bench
 * cell would then produce an artifact with no pacer stats and nothing saying
 * why. Callers that need the pacer must check `typeof
 * __TESTING__.serverInternals(server).__pacerStatsJson === "function"` and
 * refuse when it is not.
 */
function pacerStatsForwards(handle: {
	__pacerStatsSnapshot?(): number;
	__pacerStatsJson?(token?: number): string;
}): Pick<ServerInternals, "__pacerStatsSnapshot" | "__pacerStatsJson"> {
	const snapshot = handle.__pacerStatsSnapshot;
	const json = handle.__pacerStatsJson;
	return {
		...(typeof snapshot === "function"
			? { __pacerStatsSnapshot: () => snapshot.call(handle) }
			: {}),
		...(typeof json === "function"
			? { __pacerStatsJson: (token?: number) => json.call(handle, token) }
			: {}),
	};
}

/**
 * Create an in-process WebTransport server.
 *
 * @param opts - Server configuration. Requires `port`, `tls` (certPem, keyPem), and `onSession` callback.
 * A `certPem` without a `keyPem` (or the reverse) is `E_INVALID_ARGUMENT`; the SNI map holds at most 1024 entries (`E_LIMIT_EXCEEDED`).
 * @returns WebTransportServer with address, live TLS management methods, `close()`, and `metricsSnapshot()`.
 * @throws Error if native addon is not loaded.
 * @throws WebTransportError with a stable `code` for every other failure:
 *   `E_INVALID_ARGUMENT` (malformed options, including a missing or
 *   out-of-range `port`, an invalid or duplicate SNI `serverName`, a bad
 *   `unknownSniPolicy`, SNI management without an explicit default
 *   certificate), `E_UNSUPPORTED_ARGUMENT` (e.g. server `tls.caPem`), `E_TLS`
 *   (the certificate/key material itself is missing, unparseable or
 *   mismatched) or `E_INTERNAL` (the server could not start, e.g. the port is
 *   in use). The TLS methods reject the same way.
 *
 * @example
 * ```ts
 * const server = createServer({
 *   port: 4433,
 *   tls: { certPem: "...", keyPem: "..." },
 *   onSession: async (session) => {
 *     for await (const d of session.incomingDatagrams()) {
 *       await session.sendDatagram(d);
 *     }
 *   },
 * });
 * // server.address.port
 * await server.close();
 * ```
 */
export function createServer(opts: ServerOptions): WebTransportServer {
	warnIfLeakyBunRuntime();
	const native = getNativeOrThrow();
	assertServerOptionKeys(opts);
	assertServerBooleanOptions(opts);

	if (
		typeof opts.port !== "number" ||
		!Number.isInteger(opts.port) ||
		opts.port < 0 ||
		opts.port > 65535
	) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: port must be an integer in 0..65535 (0 selects an ephemeral port), got ${String(opts.port)}`,
		);
	}
	validateUnknownSniPolicy(opts.tls.unknownSniPolicy);

	const decodePem = (value: string | Uint8Array | undefined): string =>
		typeof value === "string"
			? value
			: value != null
				? new TextDecoder().decode(value)
				: "";
	const certPem = decodePem(opts.tls.certPem);
	const keyPem = decodePem(opts.tls.keyPem);
	if ((certPem.trim().length === 0) !== (keyPem.trim().length === 0)) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: certPem and keyPem must both be set or both omitted",
		);
	}
	if (
		process.env.NODE_ENV === "production" &&
		opts.tls.allowSelfSigned !== true &&
		(certPem.trim().length === 0 || keyPem.trim().length === 0)
	) {
		throw new WebTransportError(
			E_TLS as ErrorCode,
			"E_TLS: empty certPem/keyPem is not allowed in production (set tls.allowSelfSigned=true to override)",
		);
	}
	const caPem = decodePem(opts.tls.caPem);
	const decodeSniEntries = (entries: ServerTlsSniEntry[]) =>
		entries.map((entry) => ({
			serverName: entry.serverName,
			certPem: decodePem(entry.certPem),
			keyPem: decodePem(entry.keyPem),
		}));
	// An omitted field stays out of the JSON, which is how native tells "keep"
	// from "clear".
	const tlsUpdateToJson = (tls: ServerTlsUpdate): string => {
		const given = tls as ServerTlsUpdate & {
			caPem?: string | Uint8Array;
		};
		return JSON.stringify({
			certPem: tls.certPem == null ? undefined : decodePem(tls.certPem),
			keyPem: tls.keyPem == null ? undefined : decodePem(tls.keyPem),
			caPem: given.caPem == null ? undefined : decodePem(given.caPem),
			unknownSniPolicy: tls.unknownSniPolicy,
			sni: tls.sni && decodeSniEntries(tls.sni),
			sniUpsert: tls.sniUpsert && decodeSniEntries(tls.sniUpsert),
			sniRemove: tls.sniRemove,
		});
	};
	const tlsConfigToJson = (tls: TlsOptions): string =>
		JSON.stringify({
			certPem: decodePem(tls.certPem),
			keyPem: decodePem(tls.keyPem),
			caPem: decodePem(tls.caPem),
			unknownSniPolicy: tls.unknownSniPolicy,
			sni:
				tls.sni?.map((entry) => ({
					serverName: entry.serverName,
					certPem: decodePem(entry.certPem),
					keyPem: decodePem(entry.keyPem),
				})) ?? [],
		});

	if (
		opts.congestionControl !== undefined &&
		!VALID_CONGESTION.has(opts.congestionControl)
	) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: congestionControl must be "default", "throughput", or "low-latency", got "${opts.congestionControl}"`,
		);
	}

	validateQpackOptions(opts);

	const bindHost = normalizeBindHost(opts.host ?? "0.0.0.0");
	if ("error" in bindHost) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: ${bindHost.error}`,
		);
	}

	if (opts.reusePort === true && opts.port === 0) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: reusePort requires an explicit port; port 0 asks the OS for a fresh ephemeral port per instance, so nothing shares a port",
		);
	}

	// Only an absent option means "default": an explicit `null` (or any other
	// wrong type) is rejected by the validators below, never read as omitted.
	if (opts.quicLb !== undefined) {
		const quicLbError = quicLbOptionsError(opts.quicLb);
		if (quicLbError !== null) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: ${quicLbError}`,
			);
		}
	}

	if (opts.reusePortSteering !== undefined) {
		const steering = opts.reusePortSteering;
		const steeringError = (() => {
			if (!isPlainOptionsObject(steering)) {
				return "reusePortSteering must be an object";
			}
			const unknownKey = unknownOptionError(
				steering,
				REUSE_PORT_STEERING_OPTION_KEYS,
				"reusePortSteering",
			);
			if (unknownKey !== null) return unknownKey;
			if (
				typeof steering.sockArrayPinPath !== "string" ||
				!steering.sockArrayPinPath.startsWith("/")
			) {
				return "reusePortSteering.sockArrayPinPath must be an absolute bpffs path";
			}
			if (
				!Number.isInteger(steering.key) ||
				steering.key < 0 ||
				steering.key > 0xffffffff
			) {
				return "reusePortSteering.key must be a non-negative 32-bit integer";
			}
			if (
				steering.attachProgPinPath !== undefined &&
				(typeof steering.attachProgPinPath !== "string" ||
					!steering.attachProgPinPath.startsWith("/"))
			) {
				return "reusePortSteering.attachProgPinPath must be an absolute bpffs path";
			}
			if (opts.reusePort !== true) {
				return "reusePortSteering requires reusePort: true";
			}
			if (opts.quicLb === undefined) {
				return (
					"reusePortSteering requires quicLb — without QUIC-LB CIDs every " +
					"packet falls back to the kernel hash and the steering program " +
					"steers nothing"
				);
			}
			return null;
		})();
		if (steeringError !== null) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: ${steeringError}`,
			);
		}
	}

	if (opts.egressPacer !== undefined) {
		const pacerError = egressPacerOptionsError(opts.egressPacer);
		if (pacerError !== null) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: ${pacerError}`,
			);
		}
	}

	validateLimitsShape(opts.limits);
	validateLimitsShape(opts.rateLimits, undefined, "rateLimits");
	const mergedLimits = { ...DEFAULT_LIMITS, ...opts.limits };
	const limitsJson = JSON.stringify(mergedLimits);
	const serverOptsJson = JSON.stringify({
		congestionControl: opts.congestionControl ?? "default",
		enable0Rtt: opts.enable0Rtt === true,
		allowEarlySession: opts.allowEarlySession === true,
		reusePort: opts.reusePort === true,
		...(opts.quicLb === undefined
			? {}
			: { quicLb: quicLbOptionsToJson(opts.quicLb) }),
		...(opts.reusePortSteering === undefined
			? {}
			: { reusePortSteering: opts.reusePortSteering }),
		...(opts.egressPacer === undefined
			? {}
			: {
					egressPacer: {
						pps: opts.egressPacer.pps,
						...(opts.egressPacer.clump === undefined
							? {}
							: { clump: opts.egressPacer.clump }),
						...(opts.egressPacer.queueMs === undefined
							? {}
							: { queueMs: opts.egressPacer.queueMs }),
					},
				}),
		...(opts.qpackMaxTableCapacity === undefined
			? {}
			: { qpackMaxTableCapacity: opts.qpackMaxTableCapacity }),
		...(opts.enableDynamicQpack === undefined
			? {}
			: { enableDynamicQpack: opts.enableDynamicQpack }),
	});
	const rateLimitsJson = JSON.stringify({
		...DEFAULT_RATE_LIMITS,
		...opts.rateLimits,
	});

	const closedResolvers = new Map<string, (info: CloseInfo) => void>();
	let activeOnSessionCallbacks = 0;
	let onSessionDrainResolve: (() => void) | null = null;

	const emitUserLog = (event: LogEvent): void => {
		if (opts.log) callUserLog(opts.log, event);
	};

	const logCallback = nativeLogForwarder(emitUserLog);

	// Set the moment close() starts (before the native close), so a session
	// event that is already queued in the TSFN batcher cannot reach user code.
	let closing = false;
	const closeLateAcceptedSession = (
		id: string,
		peerIp: string,
		peerPort: number,
	): void => {
		try {
			new native.SessionHandle(id, peerIp, peerPort).close(
				SERVER_CLOSING_CLOSE_CODE,
				SERVER_CLOSING_CLOSE_REASON,
			);
		} catch {
			// The native close already tore this session down; nothing is
			// owed to anyone.
		}
	};
	const onSessionEvents = (events: NativeServerSessionEvent[]): void => {
		for (const evt of events) {
			if (
				evt.name === "session" &&
				evt.id != null &&
				evt.peerIp != null &&
				evt.peerPort != null
			) {
				if (closing) {
					// Accepted natively but delivered after close() began: the
					// TSFN batcher can flush an accept queued before the close.
					// It must not reach onSession (no callback after close) and
					// must not register a `closed` resolver the close sweep has
					// already run past. Close it on the wire with the same pair
					// every other session of a closing server gets.
					closeLateAcceptedSession(evt.id, evt.peerIp, evt.peerPort);
					continue;
				}
				let closedResolve!: (info: CloseInfo) => void;
				const closedPromise = new Promise<CloseInfo>((resolve) => {
					closedResolve = resolve;
				});
				closedResolvers.set(evt.id, closedResolve);
				const nativeSession = new native.SessionHandle(
					evt.id,
					evt.peerIp,
					evt.peerPort,
				);
				const session = new NativeServerSession(
					nativeSession,
					closedPromise,
					mergedLimits.backpressureTimeoutMs,
				);
				activeOnSessionCallbacks++;
				let maybePromise: void | Promise<void>;
				try {
					maybePromise = opts.onSession(session);
				} catch (err) {
					const msg = err instanceof Error ? err.message : String(err);
					session.close({
						code: 0,
						reason: `onSession callback threw: ${msg}`,
					});
					emitUserLog({
						level: "error",
						msg: `E_INVALID_ARGUMENT: onSession callback threw: ${msg}`,
						sessionId: evt.id,
						peerIp: evt.peerIp,
						peerPort: evt.peerPort,
					});
					onSessionCallbackDone();
					continue;
				}
				if (maybePromise && typeof maybePromise.then === "function") {
					maybePromise.then(onSessionCallbackDone, (err) => {
						const msg = err instanceof Error ? err.message : String(err);
						session.close({
							code: 0,
							reason: `onSession callback rejected: ${msg}`,
						});
						emitUserLog({
							level: "error",
							msg: `E_INVALID_ARGUMENT: onSession callback rejected: ${msg}`,
							sessionId: evt.id,
							peerIp: evt.peerIp,
							peerPort: evt.peerPort,
						});
						onSessionCallbackDone();
					});
				} else {
					onSessionCallbackDone();
				}
			} else if (evt.name === "session_closed" && evt.id != null) {
				const resolve = closedResolvers.get(evt.id);
				closedResolvers.delete(evt.id);
				if (resolve) resolve({ code: evt.code, reason: evt.reason });
			}
		}
	};

	let handle: InstanceType<typeof native.ServerHandle>;
	try {
		handle = new native.ServerHandle(
			opts.port,
			bindHost.host,
			opts.debug === true,
			tlsConfigToJson(opts.tls),
			limitsJson,
			rateLimitsJson,
			serverOptsJson,
			onSessionEvents,
			logCallback,
		);
	} catch (err) {
		throw toWebTransportError(err);
	}
	// Native rejects with a plain Error whose message carries the code; the
	// public contract is a WebTransportError with `code` set.
	const mapNative = async <T>(op: () => Promise<T>): Promise<T> => {
		try {
			return await op();
		} catch (err) {
			throw toWebTransportError(err);
		}
	};

	function onSessionCallbackDone() {
		activeOnSessionCallbacks--;
		if (activeOnSessionCallbacks <= 0 && onSessionDrainResolve) {
			onSessionDrainResolve();
			onSessionDrainResolve = null;
		}
	}

	const server: WebTransportServer = {
		address: { host: bindHost.host, port: handle.port },
		congestionControl: opts.congestionControl ?? "default",
		updateCert: (tls) =>
			mapNative(async () => {
				assertKnownKeys(tls, CERT_UPDATE_KEYS);
				await handle.updateCert(decodePem(tls.certPem), decodePem(tls.keyPem));
			}),
		updateTls: (tls) =>
			mapNative(async () => {
				assertServerTlsUpdateKeys(tls);
				validateUnknownSniPolicy(tls.unknownSniPolicy);
				await handle.updateTls(tlsUpdateToJson(tls));
			}),
		replaceSniCerts: (sni) =>
			mapNative(async () => {
				assertKnownEntryKeys(sni, SNI_ENTRY_KEYS, "sni");
				await handle.replaceSniCerts(JSON.stringify(decodeSniEntries(sni)));
			}),
		upsertSniCert: (entry) =>
			mapNative(async () => {
				assertKnownKeys(entry, SNI_ENTRY_KEYS);
				await handle.upsertSniCert(
					entry.serverName,
					decodePem(entry.certPem),
					decodePem(entry.keyPem),
				);
			}),
		removeSniCert: (serverName) =>
			mapNative(() => handle.removeSniCert(serverName)),
		setUnknownSniPolicy: (policy) =>
			mapNative(async () => {
				validateUnknownSniPolicy(policy, true);
				await handle.setUnknownSniPolicy(policy);
			}),
		tlsSnapshot: () => {
			try {
				return handle.tlsSnapshot();
			} catch (err) {
				throw toWebTransportError(err);
			}
		},
		sendDatagramMirror: (targets, payload) =>
			sendDatagramMirrorChecked(
				(ids, bytes) => handle.sendDatagramMirror(ids, bytes),
				targets,
				payload,
			),
		sendDatagramMirrorPaced: (targets, payload) =>
			sendDatagramMirrorPacedChecked(
				(ids, bytes) => {
					const paced = handle.sendDatagramMirrorPaced;
					if (typeof paced !== "function") {
						// Distinct from the knob-off message native raises, for the
						// reason 5443704 recorded: a composition whose addon predates
						// the pacer must not read as a deliberately unpaced run.
						throw new WebTransportError(
							E_UNSUPPORTED_ARGUMENT,
							"E_UNSUPPORTED_ARGUMENT: this addon was built without the egress pacer, so sendDatagramMirrorPaced has nothing to schedule onto",
						);
					}
					const admission = paced.call(handle, ids, bytes);
					if (!admission.paced) {
						// The knob is off. Raised here rather than in native because
						// Bun hands a synchronous N-API `Err` back as the return
						// value instead of throwing it, so a native throw would be
						// decoded as an envelope by the very caller it is meant to
						// stop.
						throw new WebTransportError(
							E_UNSUPPORTED_ARGUMENT,
							"E_UNSUPPORTED_ARGUMENT: sendDatagramMirrorPaced needs the egress pacer; pass createServer({ egressPacer: { pps } }) or set WEBTRANSPORT_PACER_PPS before creating the server",
						);
					}
					return admission;
				},
				targets,
				payload,
			),
		readMirrorReports: (max) => {
			const bounded = normalizeMirrorReportsMax(max);
			if (bounded === 0) return decodeMirrorReports([]);
			return decodeMirrorReports(handle.readMirrorReports?.(bounded) ?? []);
		},
		close: createServerCloseContract({
			closeNative: () => {
				closing = true;
				return handle.close();
			},
			resolveOwnedSessions: (info) => {
				for (const [id, resolve] of closedResolvers) {
					closedResolvers.delete(id);
					resolve(info);
				}
			},
			pendingOnSessionCallbacks: () => activeOnSessionCallbacks,
			awaitOnSessionDrain: () =>
				new Promise<void>((resolve) => {
					onSessionDrainResolve = resolve;
				}),
		}),
		metricsSnapshot: () => withoutInternalMetrics(handle.metricsSnapshot()),
	};
	// Surfaces excluded from the 1.0 contract stay reachable for tests and
	// tools/ harnesses through `__TESTING__.serverInternals(server)` only; see
	// server-internals.ts for the one mechanism every excluded surface uses.
	registerServerInternals(server, {
		setDatagramReflector: (rule) =>
			datagramReflectorRuleChecked((native) => {
				const install = handle.setDatagramReflector;
				if (typeof install !== "function") {
					throw new WebTransportError(
						E_UNSUPPORTED_ARGUMENT,
						"E_UNSUPPORTED_ARGUMENT: this addon was built without the datagram reflector, so setDatagramReflector has nothing to install",
					);
				}
				install.call(handle, native as never);
			}, rule),
		serverReflectRingBypass: () => handle.serverReflectRingBypass(),
		serverWorkerThreads: () => handle.serverWorkerThreads(),
		serverRecvRuntime: () => handle.serverRecvRuntime(),
		serverAckCadence: () => handle.serverAckCadence(),
		serverUdpSendBufferBytes: () => handle.serverUdpSendBufferBytes(),
		serverUdpSendBatch: () => handle.serverUdpSendBatch(),
		serverDatagramDriver: () => handle.serverDatagramDriver(),
		serverUdpSendEagainMode: () => handle.serverUdpSendEagainMode(),
		...pacerStatsForwards(handle),
		...(typeof handle.__sendPathDiagnostics === "function"
			? {
					__sendPathDiagnostics: (phase?: string) =>
						handle.__sendPathDiagnostics!(phase),
				}
			: {}),
		metricsSnapshot: () => handle.metricsSnapshot(),
		deliverSessionEventsForTests: (events) =>
			onSessionEvents(events as NativeServerSessionEvent[]),
		ownedSessionCountForTests: () => closedResolvers.size,
	});
	return server;
}

// ---------------------------------------------------------------------------
// Client session implementation
// ---------------------------------------------------------------------------

/**
 * Upper bound on how long a process exit waits for client closes to be sent.
 * The close goes out on the addon's client thread; `process.exit()` right
 * after `session.close()` would otherwise kill that thread first and leave the
 * session open on the server until its idle timeout.
 */
const CLIENT_CLOSE_FLUSH_ON_EXIT_MS = 250;
let clientCloseFlushOnExitInstalled = false;

function flushClientClosesOnExit(): void {
	if (clientCloseFlushOnExitInstalled) return;
	clientCloseFlushOnExitInstalled = true;
	process.on("exit", () => {
		native?.flushClientCloses?.(CLIENT_CLOSE_FLUSH_ON_EXIT_MS);
	});
}

class NativeClientSession implements ClientSession {
	#nativeHandle: NativeSessionHandle;
	#readyPromise: Promise<void>;
	#closedPromise: Promise<CloseInfo>;
	#closed = false;
	#requestedCloseInfo: CloseInfo | null = null;
	#strictW3CErrors: boolean;
	#streamOpenWaitTimeoutMs: number;
	#incomingDatagramsCache: AsyncIterable<Uint8Array> | null = null;
	#drainingPromise: Promise<void> | null = null;

	constructor(
		nativeHandle: NativeSessionHandle,
		readyPromise: Promise<void>,
		closedPromise: Promise<CloseInfo>,
		strictW3CErrors = false,
		streamOpenWaitTimeoutMs = DEFAULT_LIMITS.backpressureTimeoutMs,
	) {
		this.#nativeHandle = nativeHandle;
		this.#readyPromise = readyPromise;
		this.#closedPromise = closedPromise.then((info) =>
			normalizeCloseInfo(info, this.#requestedCloseInfo ?? undefined),
		);
		this.#strictW3CErrors = strictW3CErrors;
		this.#streamOpenWaitTimeoutMs = streamOpenWaitTimeoutMs;
		this.#closedPromise.then(() => {
			this.#closed = true;
		});
	}

	get id(): string {
		return this.#nativeHandle.id;
	}

	get peer(): { ip: string; port: number } {
		return {
			ip: this.#nativeHandle.peerIp,
			port: this.#nativeHandle.peerPort,
		};
	}

	get has0Rtt(): boolean {
		return this.#nativeHandle.has0Rtt ?? false;
	}

	get accepted0Rtt(): boolean {
		return this.#nativeHandle.accepted0Rtt ?? false;
	}

	get handshakeConfirmed(): boolean {
		return this.#nativeHandle.handshakeConfirmed ?? true;
	}

	get ready(): Promise<void> {
		return this.#readyPromise;
	}

	get closed(): Promise<CloseInfo> {
		return this.#closedPromise;
	}

	get draining(): Promise<void> {
		// Raced against `closed` so a session that ends without the peer ever
		// draining does not leave this pending forever. An older prebuilt addon
		// has no waitDraining, in which case close is the only signal available.
		this.#drainingPromise ??= Promise.race(
			[
				this.#nativeHandle.waitDraining?.(),
				this.#closedPromise.then(
					() => undefined,
					() => undefined,
				),
			].filter((p): p is Promise<void> => p !== undefined),
		);
		return this.#drainingPromise;
	}

	close(info?: CloseInfo): void {
		validateCloseInfo(info, this.#strictW3CErrors);
		if (!this.#closed) {
			this.#requestedCloseInfo = normalizeCloseInfo(info);
			flushClientClosesOnExit();
			try {
				this.#nativeHandle.close(info?.code ?? null, info?.reason ?? null);
			} catch (err) {
				this.#requestedCloseInfo = null;
				throw err;
			}
			this.#closed = true;
		}
	}

	drain(): void {
		if (!this.#closed) this.#nativeHandle.drain?.();
	}

	async sendDatagram(data: BufferSource): Promise<void> {
		if (this.#closed)
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		const bytes = toUint8Array(data);
		try {
			const buf = Buffer.isBuffer(data) ? data : Buffer.from(bytes);
			if (sendDatagramWithoutPromise(this.#nativeHandle, buf)) return;
			unwrapNativeVoid(await this.#nativeHandle.sendDatagram(buf));
		} catch (err) {
			throw toWebTransportError(err, this.#strictW3CErrors);
		}
	}

	sendDatagramBatch(
		datagrams: readonly Uint8Array[],
	): Promise<{ sent: number; error?: WebTransportError }> {
		if (this.#closed)
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		const handle = this.#nativeHandle;
		const strict = this.#strictW3CErrors;
		return sendDatagramBatchChunked(
			(chunk, elapsedMs) => handle.sendDatagramBatch(chunk, elapsedMs),
			datagrams,
		).then(({ sent, code }) =>
			code === undefined
				? { sent }
				: { sent, error: toWebTransportError(new Error(code), strict) },
		);
	}

	incomingDatagrams(): AsyncIterable<Uint8Array> {
		if (!this.#incomingDatagramsCache) {
			this.#incomingDatagramsCache = createIncomingDatagramIterator(
				this.#nativeHandle,
				() => this.#closed,
				datagramBatchSize,
				(err) => toWebTransportError(err, this.#strictW3CErrors),
			);
		}
		return this.#incomingDatagramsCache;
	}

	async createBidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<Duplex> {
		if (this.#closed)
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		try {
			const nativeStream = (await openStreamWithWait(
				() => this.#nativeHandle.createBidiStream().then(unwrapNativeValue),
				options,
				this.#streamOpenWaitTimeoutMs,
				() => this.#closed,
				boundNativeCapacityWait(this.#nativeHandle, "bidi") ??
					createPollingCapacityWaiter(() => this.#closed),
				this.#strictW3CErrors,
			)) as any;
			return new BidiStream({
				handleId: nativeStream?.id ?? 0,
				nativeHandle: nativeStream,
			});
		} catch (err) {
			throw toWebTransportError(err, this.#strictW3CErrors);
		}
	}

	async *incomingBidirectionalStreams(): AsyncIterable<Duplex> {
		while (!this.#closed) {
			try {
				const nativeStream = await this.#nativeHandle.acceptBidiStream();
				if (!nativeStream) break;
				yield new BidiStream({
					handleId: nativeStream?.id ?? 0,
					nativeHandle: nativeStream,
				});
			} catch (err) {
				if (isSessionCloseError(err)) break;
				throw toWebTransportError(err, this.#strictW3CErrors);
			}
		}
	}

	async createUnidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<Writable> {
		if (this.#closed)
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		try {
			const nativeStream = (await openStreamWithWait(
				() => this.#nativeHandle.createUniStream().then(unwrapNativeValue),
				options,
				this.#streamOpenWaitTimeoutMs,
				() => this.#closed,
				boundNativeCapacityWait(this.#nativeHandle, "uni") ??
					createPollingCapacityWaiter(() => this.#closed),
				this.#strictW3CErrors,
			)) as any;
			return new SendStream({
				handleId: nativeStream?.id ?? 0,
				nativeHandle: nativeStream,
			});
		} catch (err) {
			throw toWebTransportError(err, this.#strictW3CErrors);
		}
	}

	async *incomingUnidirectionalStreams(): AsyncIterable<Readable> {
		while (!this.#closed) {
			try {
				const nativeStream = await this.#nativeHandle.acceptUniStream();
				if (!nativeStream) break;
				yield new RecvStream({
					handleId: nativeStream?.id ?? 0,
					nativeHandle: nativeStream,
				});
			} catch (err) {
				if (isSessionCloseError(err)) break;
				throw toWebTransportError(err, this.#strictW3CErrors);
			}
		}
	}

	metricsSnapshot(): SessionMetricsSnapshot {
		return this.#nativeHandle.metricsSnapshot();
	}

	/** Wire-level QUIC stats from the native layer, or null when unavailable. */
	/** @internal */
	_connectionStats(): QuicConnectionStats | null {
		return typeof this.#nativeHandle.connectionStats === "function"
			? (this.#nativeHandle.connectionStats() ?? null)
			: null;
	}

	/**
	 * Largest datagram this session sends: the configured
	 * `limits.maxDatagramSize`, lowered to the path maximum once known.
	 * Null when the addon predates the getter.
	 * @internal
	 */
	_maxDatagramSize(): number | null {
		return typeof this.#nativeHandle.maxDatagramSize === "function"
			? this.#nativeHandle.maxDatagramSize()
			: null;
	}
}

/**
 * Wire-level QUIC connection stats reported by the native layer.
 *
 * @internal Unstable diagnostic surface for source-bound evidence. It is not
 * part of the supported W3C or Node client contract. `packetsReceived` is a
 * legacy alias of `udpDatagramsReceived` because the pinned Quinn version does
 * not expose a distinct received QUIC-packet total.
 */
export interface QuicConnectionStats {
	rttMs: number;
	bytesSent: number;
	bytesReceived: number;
	packetsSent: number;
	packetsReceived: number;
	packetsLost: number;
	/** @internal Application DATAGRAM frames emitted/consumed by QUIC. */
	datagramFramesSent?: number | null;
	/** @internal Application DATAGRAM frames emitted/consumed by QUIC. */
	datagramFramesReceived?: number | null;
	/** @internal UDP datagrams emitted/consumed by QUIC. */
	udpDatagramsSent?: number | null;
	/** @internal UDP datagrams emitted/consumed by QUIC. */
	udpDatagramsReceived?: number | null;
	maxDatagramSize?: number | null;
}

// ---------------------------------------------------------------------------
// connect
// ---------------------------------------------------------------------------

function validateConnectUrl(url: string, strictW3CErrors?: boolean): void {
	let parsed: URL;
	try {
		parsed = new URL(url);
	} catch (err) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: connect URL is invalid: ${
				err instanceof Error ? err.message : String(err)
			}`,
			strictW3CErrors,
		);
	}
	if (parsed.protocol !== "https:") {
		throw createMappedError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			`E_UNSUPPORTED_ARGUMENT: connect only supports https URLs, got ${parsed.protocol}`,
			strictW3CErrors,
		);
	}
	if (!parsed.hostname) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: connect URL must include a host",
			strictW3CErrors,
		);
	}
}

/**
 * `new WebTransport(url)` URL rules (W3C 6.2): an unparsable URL, a non-https
 * scheme and a fragment all throw synchronously. The stable `E_*` code is kept;
 * with `strictW3CErrors` the error is named `SyntaxError`, as the draft says.
 * `connect()` keeps using {@link validateConnectUrl} alone (async, no fragment
 * rule), so its behaviour is unchanged.
 */
function validateW3CConstructorUrl(
	url: string,
	strictW3CErrors?: boolean,
): void {
	const asSyntaxError = (err: WebTransportError): WebTransportError =>
		strictW3CErrors === true
			? new WebTransportError(err.code, err.message, {
					browserName: "SyntaxError",
				})
			: err;
	try {
		validateConnectUrl(url);
	} catch (err) {
		throw err instanceof WebTransportError ? asSyntaxError(err) : err;
	}
	if (url.includes("#")) {
		throw asSyntaxError(
			createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				"E_INVALID_ARGUMENT: WebTransport URL must not contain a fragment",
			),
		);
	}
}

function connectWithNative(
	native: NativeConnectOnlyAddon,
	url: string,
	optsJson: string,
	handshakeTimeout: number,
	strictW3CErrors?: boolean,
	streamOpenWaitTimeoutMs = DEFAULT_LIMITS.backpressureTimeoutMs,
	setTimer: (cb: () => void, ms: number) => any = (cb, ms) =>
		setTimeout(cb, ms),
	clearTimer: (handle: any) => void = (handle) => clearTimeout(handle),
	onLog?: (events: NativeLogEvent[]) => void,
): Promise<ClientSession> {
	return new Promise<ClientSession>((resolve, reject) => {
		const closedResolvers = new Map<string, (info: CloseInfo) => void>();
		// Closes that arrive before the session is handed to JavaScript, so a
		// connect that loses that race can still report why it closed.
		const earlyCloses = new Map<string, CloseInfo>();
		let settled = false;
		let timeoutHandle: any;

		const settleResolve = (session: ClientSession): void => {
			if (settled) return;
			settled = true;
			clearTimer(timeoutHandle);
			resolve(session);
		};

		const settleReject = (err: unknown): void => {
			if (settled) return;
			settled = true;
			clearTimer(timeoutHandle);
			reject(err);
		};

		const onClosed = (events: NativeClientSessionEvent[]) => {
			for (const evt of events) {
				if (evt.name === "session_closed" && evt.id != null) {
					const resolveClosed = closedResolvers.get(evt.id);
					closedResolvers.delete(evt.id);
					if (resolveClosed)
						resolveClosed({ code: evt.code, reason: evt.reason });
					else earlyCloses.set(evt.id, { code: evt.code, reason: evt.reason });
				}
			}
		};

		timeoutHandle = setTimer(() => {
			const msg = `E_HANDSHAKE_TIMEOUT: connect timed out after ${handshakeTimeout}ms`;
			const browserName =
				strictW3CErrors === true
					? (normalizeToBrowserName(E_HANDSHAKE_TIMEOUT as ErrorCode) ??
						undefined)
					: undefined;
			settleReject(
				new WebTransportError(
					E_HANDSHAKE_TIMEOUT as ErrorCode,
					msg,
					browserName ? { browserName } : undefined,
				),
			);
		}, handshakeTimeout);

		native.connect(
			url,
			optsJson,
			onClosed,
			(err: unknown, handleId?: string) => {
				if (err) {
					settleReject(toWebTransportError(err, strictW3CErrors));
					return;
				}
				if (handleId == null) {
					settleReject(
						toWebTransportError(
							new Error("E_INTERNAL: connect succeeded but no handle id"),
							strictW3CErrors,
						),
					);
					return;
				}
				const handle = native.takeClientSession(handleId);
				if (!handle) {
					// The session closed before JavaScript could take it, e.g. a
					// server at maxSessions closing it with E_LIMIT_EXCEEDED.
					settleReject(
						toWebTransportError(
							new Error(connectRaceMessage(earlyCloses.get(handleId))),
							strictW3CErrors,
						),
					);
					return;
				}
				if (settled) {
					try {
						handle.close?.(0, "late connect completion after timeout");
					} catch (closeErr) {
						const msg =
							closeErr instanceof Error ? closeErr.message : String(closeErr);
						console.warn(
							`[webtransport] late connect orphan cleanup failed: ${msg}`,
						);
					}
					return;
				}
				let closedResolve!: (info: CloseInfo) => void;
				const closedPromise = new Promise<CloseInfo>((r) => {
					closedResolve = r;
				});
				closedResolvers.set(handle.id, closedResolve);
				settleResolve(
					new NativeClientSession(
						handle as NativeSessionHandle,
						Promise.resolve(),
						closedPromise,
						strictW3CErrors,
						streamOpenWaitTimeoutMs,
					),
				);
			},
			onLog,
		);
	});
}

/**
 * Connect to a WebTransport server (Node API).
 *
 * @param url - WebTransport URL (e.g. `https://host:port/path`).
 * @param opts - Optional TLS, limits, and logging. Limits default per {@link DEFAULT_LIMITS}.
 *   Use `tls.insecureSkipVerify: true` only for dev; emits a warning.
 * @returns Promise that resolves to ClientSession when handshake completes.
 * @throws WebTransportError with code `E_HANDSHAKE_TIMEOUT` if handshake exceeds `limits.handshakeTimeoutMs` (default 10s).
 * @throws WebTransportError with code `E_TLS` on TLS failure.
 *
 * @example
 * ```ts
 * const session = await connect("https://127.0.0.1:4433", {
 *   tls: { insecureSkipVerify: true },
 *   limits: { handshakeTimeoutMs: 5000 },
 * });
 * await session.ready;
 * await session.sendDatagram(new Uint8Array([1, 2, 3]));
 * session.close({ code: 1000, reason: "done" });
 * ```
 */
function mapClientTlsOptions(tls: ClientOptions["tls"]):
	| {
			insecureSkipVerify: boolean;
			caPem: string | undefined;
			serverName: string | undefined;
	  }
	| undefined {
	if (!tls) return undefined;
	return {
		insecureSkipVerify: tls.insecureSkipVerify ?? false,
		caPem: tls.caPem
			? typeof tls.caPem === "string"
				? tls.caPem
				: new TextDecoder().decode(tls.caPem)
			: undefined,
		serverName: tls.serverName,
	};
}

/** JSON identity payload the native 0-RTT vault keys client state by. */
function clientIdentityOptsJson(opts?: ClientOptions): string {
	return JSON.stringify({
		tls: mapClientTlsOptions(opts?.tls),
		serverCertificateHashes: mapServerCertificateHashes(
			opts?.serverCertificateHashes,
		),
	});
}

/**
 * Drain this process's in-memory 0-RTT tickets for a client identity
 * (optionally scoped to one server name) into an opaque vault. Returns a
 * token to pass to {@link importTicketVault}, or null when there is nothing
 * to export. Tokens reference live in-process state only — they are NOT
 * durable and mean nothing after a process restart.
 *
 * Only the identity fields of `opts` (`tls`, `serverCertificateHashes`) are
 * read. The other {@link ClientOptions} keys, `log` and `debug` included, are
 * accepted so the object passed to {@link connect} can be passed here too; they
 * do nothing here, and nothing is logged.
 */
export function exportTicketVault(
	opts?: ClientOptions,
	serverName?: string,
): string | null {
	const native = getNativeOrThrow();
	assertClientOptionKeys(opts);
	assertClientBooleanOptions(opts);
	if (typeof native.exportZeroRttVault !== "function") return null;
	return native.exportZeroRttVault(
		clientIdentityOptsJson(opts),
		serverName ?? null,
	);
}

/**
 * Import a vault previously produced by {@link exportTicketVault} into a
 * client identity's ticket store. Consumes the token; returns false when the
 * token is unknown or already used. Reads `opts` as {@link exportTicketVault}
 * does: identity fields only, nothing logged.
 */
export function importTicketVault(
	token: string,
	opts?: ClientOptions,
): boolean {
	const native = getNativeOrThrow();
	assertClientOptionKeys(opts);
	assertClientBooleanOptions(opts);
	if (typeof native.importZeroRttVault !== "function") return false;
	return native.importZeroRttVault(clientIdentityOptsJson(opts), token);
}

export async function connect(
	url: string,
	opts?: ClientOptions,
): Promise<ClientSession> {
	return connectNativeClient(url, opts, true);
}

async function connectNativeClient(
	url: string,
	opts: ClientOptions | undefined,
	rejectUnknownKeys: boolean,
): Promise<ClientSession> {
	warnIfLeakyBunRuntime();
	const native = getNativeOrThrow();
	if (rejectUnknownKeys) {
		assertClientOptionKeys(opts);
		assertClientBooleanOptions(opts);
	}
	validateConnectUrl(url, opts?.strictW3CErrors);
	validateClientOptions(opts, opts?.strictW3CErrors);
	const serverCertificateHashes = mapServerCertificateHashes(
		opts?.serverCertificateHashes,
	);
	const userLog = opts?.log;
	if (
		opts?.tls?.insecureSkipVerify === true &&
		(userLog !== undefined || !shouldSuppressInsecureSkipVerifyWarning())
	) {
		const warning: LogEvent = {
			level: "warn",
			msg: "tls.insecureSkipVerify is enabled — dev only, never use in production",
		};
		if (userLog) callUserLog(userLog, warning);
		else console.warn(`[webtransport] ${warning.level}: ${warning.msg}`);
	}

	if (opts !== undefined) {
		validateQpackOptions(opts, opts.strictW3CErrors);
	}
	validateLimitsShape(opts?.limits, opts?.strictW3CErrors);
	const mergedLimits = { ...DEFAULT_LIMITS, ...opts?.limits };
	const tlsOpts = mapClientTlsOptions(opts?.tls);
	const optsJson = JSON.stringify({
		limits: mergedLimits,
		tls: tlsOpts,
		congestionControl: opts?.congestionControl,
		serverCertificateHashes: serverCertificateHashes,
		allowPooling: opts?.allowPooling,
		requireUnreliable: opts?.requireUnreliable,
		enable0Rtt: opts?.enable0Rtt,
		qpackMaxTableCapacity: opts?.qpackMaxTableCapacity,
		enableDynamicQpack: opts?.enableDynamicQpack,
		debug: opts?.debug === true,
	});

	const handshakeTimeout = mergedLimits.handshakeTimeoutMs;
	const session = await connectWithNative(
		native,
		url,
		optsJson,
		handshakeTimeout,
		opts?.strictW3CErrors,
		mergedLimits.backpressureTimeoutMs,
		undefined,
		undefined,
		userLog ? nativeLogForwarder(userLog) : undefined,
	);
	sessionCongestionControl.set(session, opts?.congestionControl ?? "default");
	return session;
}

/** The congestion control each connected session was opened with. */
const sessionCongestionControl = new WeakMap<
	ClientSession,
	"default" | "throughput" | "low-latency"
>();

/** Client pool metrics (hits, misses, evictions). For tests when allowPooling is used. */
export function clientPoolMetricsSnapshot(): {
	hits: number;
	misses: number;
	evictIdle: number;
	evictBroken: number;
} {
	const native = getNativeOrThrow();
	const s = native.clientPoolMetricsSnapshot();
	return {
		hits: s.hits,
		misses: s.misses,
		evictIdle: (s as any).evictIdle ?? (s as any).evict_idle ?? 0,
		evictBroken: (s as any).evictBroken ?? (s as any).evict_broken ?? 0,
	};
}

/**
 * Force-return freed native allocator memory to the OS.
 *
 * Never required for correctness. Useful for long-lived servers after load
 * spikes and for memory evidence: the native allocator (mimalloc) retains
 * freed pages briefly for reuse, and this purges them immediately across the
 * native runtime threads. Returns false when the loaded addon predates the
 * capability.
 */
export function releaseNativeMemory(): boolean {
	const native = getNativeOrThrow();
	return native.releaseNativeMemory?.() ?? false;
}

// ---------------------------------------------------------------------------
// Browser-style WebTransport facade (Phase P1)
// ---------------------------------------------------------------------------

/**
 * The entries of a `serverCertificateHashes` array the shared W3C validator has
 * already accepted as a non-empty array: only the native pin path reads them.
 */
function validateServerCertificateHashEntries(
	arr: ReadonlyArray<{ algorithm: string; value: unknown }>,
	strictW3CErrors?: boolean,
): void {
	for (const entry of arr) {
		if (entry.algorithm !== "sha-256") {
			throw createMappedError(
				E_UNSUPPORTED_ARGUMENT as ErrorCode,
				`E_UNSUPPORTED_ARGUMENT: serverCertificateHashes only supports algorithm "sha-256", got "${entry.algorithm}"`,
				strictW3CErrors,
			);
		}
		if (
			!(entry.value instanceof ArrayBuffer) &&
			!ArrayBuffer.isView(entry.value)
		) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				"E_INVALID_ARGUMENT: serverCertificateHashes entry value must be BufferSource",
				strictW3CErrors,
			);
		}
		// A SHA-256 digest is exactly 32 bytes. The previous check inspected
		// `entry` (the wrapper) for a `byteLength` it never has, so empty or
		// malformed hashes passed straight through to the native pin path.
		if (entry.value.byteLength !== 32) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: serverCertificateHashes sha-256 value must be exactly 32 bytes, got ${entry.value.byteLength}`,
				strictW3CErrors,
			);
		}
	}
}

function bufferSourceToUint8(value: BufferSource): Uint8Array {
	if (value instanceof ArrayBuffer) return new Uint8Array(value);
	if (ArrayBuffer.isView(value)) {
		return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
	}
	throw new WebTransportError(
		E_INVALID_ARGUMENT as ErrorCode,
		"E_INVALID_ARGUMENT: serverCertificateHashes entry value must be BufferSource",
	);
}

function mapServerCertificateHashes(
	hashes?: Array<{ algorithm: "sha-256"; value: BufferSource }>,
): Array<{ algorithm: "sha-256"; value: number[] }> | undefined {
	if (hashes === undefined) return;
	return hashes.map((entry) => ({
		algorithm: entry.algorithm,
		value: Array.from(bufferSourceToUint8(entry.value)),
	}));
}

/** `tls.unknownSniPolicy`: absent means default unless the caller requires it. */
function validateUnknownSniPolicy(policy: unknown, required = false): void {
	if (policy === undefined && !required) return;
	if (policy !== "reject" && policy !== "default") {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: unknownSniPolicy must be "reject" or "default", got ${JSON.stringify(policy) ?? String(policy)}`,
		);
	}
}

const VALID_CONGESTION = new Set(["default", "throughput", "low-latency"]);
/** Hard cap on advertised QPACK dynamic-table capacity (mirrors the native `MAX_QPACK_TABLE_CAPACITY`, 64 KiB). */
const MAX_QPACK_TABLE_CAPACITY = 65536;

/** Every numeric `limits` field native reads (the windows are checked below). */
const NUMERIC_LIMIT_KEYS = Object.keys(LIMIT_FLOORS);

/**
 * Reject a malformed `limits` object instead of letting native silently fall
 * back to defaults: native reads `null`, a non-number or (for the explicit
 * QUIC windows) anything but a positive integer as "unset". Only an absent
 * field means default; `limits: null` itself is rejected too.
 */
function validateLimitsShape(
	limits: unknown,
	strictW3CErrors?: boolean,
	field = "limits",
): void {
	if (limits === undefined) return;
	const fail = (msg: string): never => {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: ${msg}`,
			strictW3CErrors,
		);
	};
	if (!isPlainOptionsObject(limits)) fail(`${field} must be an object`);
	const record = limits as Record<string, unknown>;
	const numericKeys =
		field === "limits" ? NUMERIC_LIMIT_KEYS : NUMERIC_RATE_LIMIT_KEYS;
	for (const key of numericKeys) {
		const value = record[key];
		if (value === undefined) continue;
		if (typeof value !== "number" || !Number.isFinite(value))
			fail(`${field}.${key} must be a finite number, got ${String(value)}`);
		const n = value as number;
		if (field === "limits") {
			const error = limitRangeError(key, n, field);
			if (error !== null) fail(error);
		} else if (key.endsWith("PerSec")) {
			if (n < 0) fail(`${field}.${key} must be >= 0, got ${n}`);
		} else if (!Number.isSafeInteger(n) || n < 0) {
			fail(`${field}.${key} must be an integer >= 0, got ${n}`);
		}
	}
	if (field === "limits") validateQuicWindows(record, strictW3CErrors);
}

/**
 * Refuse unknown keys in `createServer` options and the nested objects whose
 * key lists live here; `quicLb`, `egressPacer` and `reusePortSteering` check
 * theirs in their own validators.
 */
function assertServerOptionKeys(opts: ServerOptions): void {
	assertKnownKeys(opts, SERVER_OPTION_KEYS);
	assertKnownKeys(opts.tls, SERVER_TLS_OPTION_KEYS, "tls");
	assertNoServerName(opts.tls, "tls.");
	assertKnownEntryKeys(opts.tls?.sni, SNI_ENTRY_KEYS, "tls.sni");
	assertKnownKeys(opts.limits, LIMITS_OPTION_KEYS, "limits");
	assertKnownKeys(opts.rateLimits, RATE_LIMIT_OPTION_KEYS, "rateLimits");
}

function assertServerBooleanOptions(opts: ServerOptions): void {
	assertBooleanOption(opts.tls?.allowSelfSigned, "tls.allowSelfSigned");
	assertBooleanOption(opts.enable0Rtt, "enable0Rtt");
	assertBooleanOption(opts.allowEarlySession, "allowEarlySession");
	assertBooleanOption(opts.enableDynamicQpack, "enableDynamicQpack");
	assertBooleanOption(opts.reusePort, "reusePort");
	assertBooleanOption(opts.debug, "debug");
}

/**
 * The boolean options `connect()` and the ticket-vault functions read that the
 * shared client validator does not check. Not applied on the
 * `new WebTransport()` path, which keeps its own option rules
 * (docs/PARITY_MATRIX.md).
 */
function assertClientBooleanOptions(opts: ClientOptions | undefined): void {
	const strict = opts?.strictW3CErrors === true;
	assertBooleanOption(opts?.strictW3CErrors, "strictW3CErrors");
	assertBooleanOption(
		opts?.tls?.insecureSkipVerify,
		"tls.insecureSkipVerify",
		strict,
	);
	assertBooleanOption(opts?.allowPooling, "allowPooling", strict);
	assertBooleanOption(opts?.requireUnreliable, "requireUnreliable", strict);
	assertBooleanOption(opts?.enable0Rtt, "enable0Rtt", strict);
	assertBooleanOption(opts?.enableDynamicQpack, "enableDynamicQpack", strict);
	assertBooleanOption(opts?.debug, "debug", strict);
	if (opts?.log !== undefined && typeof opts.log !== "function") {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: log must be a function",
			strict,
		);
	}
}

/**
 * `serverName` is the SNI a client sends; a server has never read it (it
 * selects certificates by SNI through `sni`), so accepting it would declare a
 * field with no effect.
 */
function assertNoServerName(tls: unknown, path: string): void {
	if (
		isPlainOptionsObject(tls) &&
		Object.hasOwn(tls, "serverName") &&
		tls.serverName !== undefined
	) {
		throw createMappedError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			`E_UNSUPPORTED_ARGUMENT: ${path}serverName is client-only (the SNI a client sends); a server selects certificates by SNI through ${path}sni`,
		);
	}
}

function assertServerTlsUpdateKeys(tls: ServerTlsUpdate): void {
	assertKnownKeys(tls, SERVER_TLS_UPDATE_KEYS);
	assertNoServerName(tls, "");
	assertKnownEntryKeys(tls.sni, SNI_ENTRY_KEYS, "sni");
	assertKnownEntryKeys(tls.sniUpsert, SNI_ENTRY_KEYS, "sniUpsert");
}

/**
 * Refuse unknown keys in `connect()` options. Not applied on the
 * `new WebTransport()` path, which ignores unknown keys as a W3C dictionary
 * does (docs/PARITY_MATRIX.md).
 */
function assertClientOptionKeys(opts: ClientOptions | undefined): void {
	const strict = opts?.strictW3CErrors;
	assertKnownKeys(opts, CLIENT_OPTION_KEYS, undefined, strict);
	assertKnownKeys(opts?.tls, CLIENT_TLS_OPTION_KEYS, "tls", strict);
	assertKnownKeys(opts?.limits, LIMITS_OPTION_KEYS, "limits", strict);
}

/**
 * Every numeric `rateLimits` field native reads: `*PerSec` rates are
 * non-negative numbers (fractional rates are fine), bursts are non-negative
 * token counts.
 */
const NUMERIC_RATE_LIMIT_KEYS = Object.keys(DEFAULT_RATE_LIMITS);

/**
 * Reject a malformed explicit QUIC window instead of letting native silently
 * fall back to the governor-derived one (it reads anything but a positive
 * integer as "unset"). Omitted stays omitted; set means a positive safe
 * integer.
 */
function validateQuicWindows(
	limits: Record<string, unknown>,
	strictW3CErrors?: boolean,
): void {
	for (const key of [
		"streamReceiveWindow",
		"receiveWindow",
		"sendWindow",
	] as const) {
		const value = (limits as Record<string, unknown>)[key];
		if (value === undefined) continue;
		if (
			typeof value !== "number" ||
			!Number.isSafeInteger(value) ||
			value < 1
		) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: limits.${key} must be a positive integer (bytes), got ${String(value)}`,
				strictW3CErrors,
			);
		}
	}
}

/**
 * The QPACK capacity, validated the same way on the server and the client.
 * A capacity above the cap is rejected rather than clamped: silently
 * advertising something other than what was asked for would be a worse answer
 * than saying no.
 */
function validateQpackOptions(
	opts: { qpackMaxTableCapacity?: number },
	strictW3CErrors?: boolean,
): void {
	const cap = opts.qpackMaxTableCapacity;
	if (
		cap !== undefined &&
		(!Number.isInteger(cap) || cap < 0 || cap > MAX_QPACK_TABLE_CAPACITY)
	) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: qpackMaxTableCapacity must be an integer between 0 and ${MAX_QPACK_TABLE_CAPACITY}, got ${cap}`,
			strictW3CErrors,
		);
	}
}

/**
 * The one client-option validator behind both `connect()` and
 * `new WebTransport()`: the W3C surface shared with the wasm facade, then the
 * options only the native client reads.
 */
function validateClientOptions(
	opts:
		| (W3CClientOptionSurface & {
				enable0Rtt?: unknown;
				tls?: { caPem?: string | Uint8Array; insecureSkipVerify?: boolean };
		  })
		| undefined,
	strictW3CErrors?: boolean,
): void {
	if (!opts) return;
	validateW3CClientOptions(opts, strictW3CErrors);
	if (opts.serverCertificateHashes !== undefined) {
		validateServerCertificateHashEntries(
			opts.serverCertificateHashes,
			strictW3CErrors,
		);
		// Trust is either a pin or a CA chain, never both (the wasm engine
		// refuses the same pair).
		if (opts.serverCertificateHashes.length > 0 && opts.tls?.caPem?.length) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				"E_INVALID_ARGUMENT: serverCertificateHashes and tls.caPem are mutually exclusive",
				strictW3CErrors,
			);
		}
		// Skipping verification would silently drop the pin, so a wrong
		// certificate would connect.
		if (
			opts.serverCertificateHashes.length > 0 &&
			opts.tls?.insecureSkipVerify === true
		) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				"E_INVALID_ARGUMENT: serverCertificateHashes and tls.insecureSkipVerify are mutually exclusive",
				strictW3CErrors,
			);
		}
	}
	if (opts.enable0Rtt !== undefined && typeof opts.enable0Rtt !== "boolean") {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: enable0Rtt must be a boolean",
			strictW3CErrors,
		);
	}
	if (opts.enable0Rtt === true && opts.allowPooling === true) {
		// Pooling reuses live connections, while 0-RTT and its
		// has0Rtt/accepted0Rtt reporting are per handshake.
		throw createMappedError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: enable0Rtt cannot be used with allowPooling=true",
			strictW3CErrors,
		);
	}
}

function mapToClientOptions(opts?: WebTransportClientOptions): ClientOptions {
	if (!opts) return {};
	validateClientOptions(opts, opts.strictW3CErrors);
	return {
		tls: opts.tls,
		limits: opts.limits,
		congestionControl: opts.congestionControl,
		strictW3CErrors: opts.strictW3CErrors,
		serverCertificateHashes: opts.serverCertificateHashes,
		allowPooling: opts.allowPooling,
		requireUnreliable: opts.requireUnreliable,
	};
}

function toCloseInfo(info: CloseInfo): WebTransportCloseInfo {
	const normalized = normalizeCloseInfo(info);
	return {
		closeCode: normalized.code,
		reason: normalized.reason,
	};
}

/** Internal transport state for facade method guards */
type WebTransportState =
	| "connecting"
	| "connected"
	| "draining"
	| "closed"
	| "failed";

/**
 * Browser-style WebTransport client (W3C facade).
 *
 * Use `new WebTransport(url, options)` to connect, or `toWebTransport(session)` to wrap an existing
 * {@link ClientSession}. Await {@link WebTransport.ready} before using datagrams/streams.
 *
 * Option semantics:
 * - `allowPooling`: when true, endpoint-level pooling; when false, dedicated sessions.
 * - `requireUnreliable` is accepted; runtime transport always supports unreliable delivery.
 *
 * @example
 * ```ts
 * const wt = new WebTransport("https://127.0.0.1:4433", { tls: { insecureSkipVerify: true } });
 * await wt.ready;
 * const { readable, writable } = await wt.createBidirectionalStream();
 * writable.getWriter().write(new Uint8Array([1, 2, 3]));
 * wt.close({ closeCode: 1000, reason: "done" });
 * await wt.closed;
 * ```
 */
export class WebTransport {
	/** Static: true if runtime supports sessions over exclusively reliable (TCP) connections. Ours uses QUIC (supports unreliable). */
	static readonly supportsReliableOnly = false;

	readonly #sessionPromise: Promise<ClientSession>;
	readonly #ready: Promise<void>;
	readonly #closed: Promise<WebTransportCloseInfo>;
	readonly #draining: Promise<void>;
	#drainingResolve!: () => void;
	#session: ClientSession | null = null;
	#state: WebTransportState;
	/** Close info captured when close() races an in-flight connect. */
	#pendingCloseInfo: WebTransportCloseInfo | null = null;
	/** Settles `ready` and `closed` with an error; set only while connecting. */
	#failConnecting: ((err: WebTransportError) => void) | null = null;
	#rejectClosed: ((err: unknown) => void) | null = null;
	#closedWhileConnecting = false;
	#datagramsCache: WebTransportDatagramDuplexStream | null = null;
	readonly #datagramsReadableType: "bytes" | "default";
	#incomingBidiCache: ReadableStream<{
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	}> | null = null;
	#incomingUniCache: ReadableStream<ReadableStream<Uint8Array>> | null = null;
	readonly #sendScheduler = new SendScheduler();
	#nextSendGroupId = 1;
	readonly #sendGroupBytesSent = new Map<number, number>();
	readonly #connStats = {
		bytesSent: 0,
		bytesReceived: 0,
		datagramsOut: 0,
		datagramsIn: 0,
	};
	readonly #congestionControl: "default" | "throughput" | "low-latency";
	#strictW3CErrors = false;
	readonly #configuredMaxDatagramSize: number;

	constructor(session: ClientSession, options?: WebTransportWrapOptions);
	// Last, so ConstructorParameters<typeof WebTransport> is the W3C one.
	constructor(url: string, options?: WebTransportClientOptions);
	constructor(
		urlOrSession: string | ClientSession,
		options?: WebTransportClientOptions | WebTransportWrapOptions,
	) {
		if (typeof urlOrSession === "string") {
			const urlOptions = options as WebTransportClientOptions | undefined;
			this.#configuredMaxDatagramSize =
				urlOptions?.limits?.maxDatagramSize ?? DEFAULT_LIMITS.maxDatagramSize;
			this.#datagramsReadableType =
				urlOptions?.datagramsReadableType ?? "default";
			this.#congestionControl = urlOptions?.congestionControl ?? "default";
			this.#strictW3CErrors = urlOptions?.strictW3CErrors ?? false;
			validateW3CConstructorUrl(urlOrSession, this.#strictW3CErrors);
			const clientOpts = mapToClientOptions(urlOptions);
			this.#sessionPromise = connectNativeClient(
				urlOrSession,
				clientOpts,
				false,
			);
			this.#state = "connecting";
			this.#ready = new Promise<void>((resolve, reject) => {
				this.#failConnecting = (err) => {
					this.#state = "failed";
					reject(err);
					this.#rejectClosed?.(err);
				};
				this.#sessionPromise.then(
					(s) => {
						this.#session = s;
						if (this.#state === "failed") {
							// close() ran while connecting and already rejected
							// `ready`/`closed`; the session that raced in must not
							// outlive the transport, so release the QUIC connection
							// now instead of leaving it until idle timeout.
							s.close({
								code: this.#pendingCloseInfo?.closeCode,
								reason: this.#pendingCloseInfo?.reason,
							});
							return;
						}
						this.#state = "connected";
						resolve();
					},
					(err) => {
						if (this.#closedWhileConnecting) {
							// `ready` already rejected because of close(); the late
							// connect error has nowhere to go but this warning.
							if (!SUPPRESS_READY_REJECTION_WARN) {
								const msg = err instanceof Error ? err.message : String(err);
								console.warn(
									`[webtransport] connect failed after close() during connect: ${msg}`,
								);
							}
							return;
						}
						this.#state = "failed";
						reject(err);
					},
				);
			});
			// Symmetric to `#closed` below: a consumer may observe only `closed`
			// (e.g. via nativeToWebTransportLike, which forwards `ready`
			// untouched) and never await `ready`. Attach a no-op handler so a
			// connect-failure rejection on `ready` does not surface as an
			// unhandled rejection (which aborts under
			// --unhandled-rejections=strict). The getter returns this same
			// rejecting promise, so awaiters still see the error.
			this.#ready.catch(() => {});
			this.#closed = new Promise<WebTransportCloseInfo>((resolve, reject) => {
				this.#rejectClosed = reject;
				this.#sessionPromise.then(
					(s) =>
						s.closed.then((info) => {
							// A close() during connect already rejected `closed`; keep
							// the "failed" state it set.
							if (this.#state !== "failed") this.#state = "closed";
							resolve(toCloseInfo(info));
						}, reject),
					(err) => {
						// Connect failed: per W3C, `closed` rejects with the same
						// error as `ready` (a resolved {closeCode:0} was
						// indistinguishable from a clean close). Keep the "failed"
						// state that the `ready` handler set — don't mask it as a
						// clean "closed", which callers like getStats() guard on.
						if (this.#state !== "failed") {
							this.#state = "closed";
						}
						reject(err);
					},
				);
			});
			// A consumer may await only `ready` (which also rejects on connect
			// failure); attach a no-op handler so the spec-correct `closed`
			// rejection does not surface as an unhandled rejection.
			this.#closed.catch(() => {});
		} else {
			validateW3CWrapOptions(options);
			this.#configuredMaxDatagramSize = DEFAULT_LIMITS.maxDatagramSize;
			this.#datagramsReadableType = options?.datagramsReadableType ?? "default";
			this.#congestionControl =
				sessionCongestionControl.get(urlOrSession) ?? "default";
			this.#strictW3CErrors = options?.strictW3CErrors ?? false;
			const s = urlOrSession;
			this.#sessionPromise = Promise.resolve(s);
			this.#session = s;
			this.#state = "connected";
			this.#ready = s.ready;
			this.#closed = s.closed.then((info) => {
				this.#state = "closed";
				return toCloseInfo(info);
			});
		}
		// draining: spec says it resolves when close() is called and closing process has started.
		this.#draining = new Promise<void>((r) => {
			this.#drainingResolve = r;
		});
		// `draining` also resolves when the session enters its closing phase via a
		// remote/server-initiated close (not just local close()). Without this, a
		// consumer awaiting `draining` to detect server shutdown would hang
		// forever. `#drainingResolve` is idempotent, so a later local close() is
		// harmless. (Both settle paths handled so a connect-failure rejection
		// doesn't leave draining pending or surface unhandled.)
		this.#closed.then(
			() => this.#drainingResolve?.(),
			() => this.#drainingResolve?.(),
		);
		// And it resolves on the real wire signal: a peer that sends
		// WT_DRAIN_SESSION is saying the session is going away while leaving it
		// usable, which is the case the two paths above cannot see. The close
		// fallbacks stay — a peer that never drains must not hang consumers.
		this.#sessionPromise.then(
			(s) => {
				s.draining.then(
					() => this.#drainingResolve?.(),
					() => this.#drainingResolve?.(),
				);
			},
			() => {},
		);
	}

	/** Resolves when handshake completes. Rejects with WebTransportError on connect failure. */
	get ready(): Promise<void> {
		return this.#ready;
	}

	/**
	 * Resolves with close info when the session closes cleanly, and rejects
	 * with a `WebTransportError` when the connection fails to establish (same
	 * error as `ready`), per the W3C WebTransport spec.
	 */
	get closed(): Promise<WebTransportCloseInfo> {
		return this.#closed;
	}

	/** Resolves when close() has been called and closing process has started. */
	get draining(): Promise<void> {
		return this.#draining;
	}

	/** Effective congestion control mode applied by this runtime. */
	get congestionControl(): "default" | "throughput" | "low-latency" {
		return this.#congestionControl;
	}

	/** Create a send group used by sendOrder/sendGroup options. */
	createSendGroup(): WebTransportSendGroup {
		return new WebTransportSendGroup(this, this.#nextSendGroupId++);
	}

	/** Datagram duplex stream (W3C WebTransportDatagramDuplexStream). Lazily initialized and cached. */
	get datagrams(): WebTransportDatagramDuplexStream {
		if (!this.#datagramsCache) {
			this.#datagramsCache = createDatagramStreams(
				this,
				this.#datagramsReadableType,
			);
		}
		return this.#datagramsCache;
	}

	/**
	 * Incoming bidirectional streams as ReadableStream of { readable, writable }.
	 * Closes on a local or peer-application close; errors with `E_SESSION_IDLE_TIMEOUT` when the session idles out (W3C cleanup algorithm).
	 */
	get incomingBidirectionalStreams(): ReadableStream<{
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	}> {
		if (!this.#incomingBidiCache) {
			this.#incomingBidiCache = createIncomingBidiStreams(this);
		}
		return this.#incomingBidiCache;
	}

	/**
	 * Incoming unidirectional streams as ReadableStream of ReadableStream.
	 * Closes on a local or peer-application close; errors with `E_SESSION_IDLE_TIMEOUT` when the session idles out (W3C cleanup algorithm).
	 */
	get incomingUnidirectionalStreams(): ReadableStream<
		ReadableStream<Uint8Array>
	> {
		if (!this.#incomingUniCache) {
			this.#incomingUniCache = createIncomingUniStreams(this);
		}
		return this.#incomingUniCache;
	}

	/**
	 * Create a bidirectional stream (Web Streams).
	 * @throws WebTransportError E_SESSION_CLOSED if session is closed/draining/failed.
	 */
	async createBidirectionalStream(options?: {
		sendOrder?: number;
		sendGroup?: WebTransportSendGroup | null;
		waitUntilAvailable?: boolean;
	}): Promise<{
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	}> {
		const policy = this._resolveSendPolicy(options);
		if (
			this.#state === "draining" ||
			this.#state === "closed" ||
			this.#state === "failed"
		) {
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		}
		const s = await this.#sessionPromise;
		const duplex = await s.createBidirectionalStream(options);
		return nodeDuplexToWebBidi(
			duplex,
			this.#sendScheduler,
			policy,
			(bytes) => {
				this.#connStats.bytesSent += bytes;
				this._recordSendGroupBytes(policy.groupId, bytes);
			},
			(bytes) => {
				this.#connStats.bytesReceived += bytes;
			},
			this.#strictW3CErrors,
		);
	}

	/**
	 * Create a unidirectional send stream (WritableStream).
	 * @throws WebTransportError E_SESSION_CLOSED if session is closed/draining/failed.
	 */
	async createUnidirectionalStream(options?: {
		sendOrder?: number;
		sendGroup?: WebTransportSendGroup | null;
		waitUntilAvailable?: boolean;
	}): Promise<WritableStream<Uint8Array>> {
		const policy = this._resolveSendPolicy(options);
		if (
			this.#state === "draining" ||
			this.#state === "closed" ||
			this.#state === "failed"
		) {
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		}
		const s = await this.#sessionPromise;
		const writable = await s.createUnidirectionalStream(options);
		return nodeWritableToWebWritable(
			writable,
			this.#sendScheduler,
			policy,
			(bytes) => {
				this.#connStats.bytesSent += bytes;
				this._recordSendGroupBytes(policy.groupId, bytes);
			},
			this.#strictW3CErrors,
		);
	}

	/**
	 * Get connection stats (W3C WebTransportConnectionStats).
	 * Maps from session.metricsSnapshot(). Native exposes limited fields; unavailable stats are omitted.
	 * @throws DOMException InvalidStateError if state is "failed"
	 */
	async getStats(): Promise<WebTransportConnectionStats> {
		if (this.#state === "failed") {
			throw new DOMException("Transport has failed", "InvalidStateError");
		}
		// If getStats() is called while still connecting and the connect then
		// fails, awaiting #sessionPromise rejects with the raw connect error;
		// surface the consistent InvalidStateError instead.
		const s = await this.#sessionPromise.catch(() => {
			throw new DOMException("Transport has failed", "InvalidStateError");
		});
		// Prefer wire-level QUIC stats from the native layer; fall back to
		// facade byte tallies only when the native call is unavailable.
		const quic = (
			s as unknown as { _connectionStats?: () => QuicConnectionStats | null }
		)._connectionStats?.();
		return {
			datagrams: {
				droppedIncoming: 0,
				expiredIncoming: 0,
				expiredOutgoing: 0,
				lostOutgoing: 0,
			},
			bytesSent: quic ? quic.bytesSent : this.#connStats.bytesSent,
			bytesReceived: quic ? quic.bytesReceived : this.#connStats.bytesReceived,
			packetsSent: quic ? quic.packetsSent : 0,
			packetsReceived: quic ? quic.packetsReceived : 0,
			smoothedRtt: quic ? quic.rttMs : undefined,
			packetsLost: quic ? quic.packetsLost : undefined,
			estimatedSendRate: null,
		};
	}

	/** Initiate graceful close. Idempotent after first call. */
	close(info?: WebTransportCloseInfo): void {
		validateCloseInfo(info, this.#strictW3CErrors, "closeCode");
		this.#drainingResolve(); // Resolves draining as soon as close() is called
		if (this.#state === "closed" || this.#state === "failed") return;
		if (info) this.#pendingCloseInfo = info;
		if (this.#state === "connecting" && this.#failConnecting) {
			// W3C close() step 3: no session exists yet, so clean up with a
			// "session" WebTransportError. Both `ready` and `closed` reject; a
			// session that finishes connecting afterwards is closed on arrival.
			this.#closedWhileConnecting = true;
			this.#failConnecting(
				createMappedError(
					E_SESSION_CLOSED as ErrorCode,
					"E_SESSION_CLOSED: close() was called before the session was established",
					this.#strictW3CErrors,
				),
			);
			return;
		}
		if (this.#state === "connected") this.#state = "draining";
		if (this.#session) {
			this.#session.close({
				code: info?.closeCode,
				reason: info?.reason,
			});
		}
	}

	/** @internal */
	async _getSession(): Promise<ClientSession> {
		return this.#sessionPromise;
	}

	/**
	 * W3C `datagrams.maxDatagramSize`: the live session's cap (configured
	 * limit, lowered to the path maximum) once connected, the configured limit
	 * before that.
	 * @internal
	 */
	_getMaxDatagramSize(): number {
		const s = this.#session as unknown as {
			_maxDatagramSize?: () => number | null;
		} | null;
		return s?._maxDatagramSize?.() ?? this.#configuredMaxDatagramSize;
	}

	/** Internal: state for createWritable guard (not part of spec) */
	/** @internal */
	_getState(): WebTransportState {
		return this.#state;
	}

	/** @internal */
	_isStrictW3CErrors(): boolean {
		return this.#strictW3CErrors;
	}

	/** @internal */
	_resolveSendPolicy(options?: {
		sendOrder?: number;
		sendGroup?: WebTransportSendGroup | null;
		waitUntilAvailable?: boolean;
	}): SendPolicy {
		const sendOrder = options?.sendOrder ?? 0;
		if (!Number.isInteger(sendOrder)) {
			throw new TypeError("sendOrder must be an integer");
		}
		let groupId = 0;
		if (options?.sendGroup != null) {
			if (!(options.sendGroup instanceof WebTransportSendGroup)) {
				throw new DOMException(
					"sendGroup belongs to another transport",
					"InvalidStateError",
				);
			}
			if (options.sendGroup._getTransport() !== this) {
				throw new DOMException(
					"sendGroup belongs to another transport",
					"InvalidStateError",
				);
			}
			groupId = options.sendGroup._getId();
		}
		return { groupId, sendOrder };
	}

	/** @internal */
	_recordSendGroupBytes(groupId: number, bytes: number): void {
		this.#sendGroupBytesSent.set(
			groupId,
			(this.#sendGroupBytesSent.get(groupId) ?? 0) + bytes,
		);
	}

	/** @internal */
	async _getSendGroupStats(groupId: number): Promise<{
		bytesSent?: number;
		bytesAcknowledged?: number;
	}> {
		return {
			bytesSent: this.#sendGroupBytesSent.get(groupId) ?? 0,
		};
	}

	/** @internal */
	async _sendDatagramWithPolicy(
		chunk: Uint8Array,
		policy: SendPolicy,
	): Promise<void> {
		await this.#sendScheduler.enqueue(policy, async () => {
			const s = await this.#sessionPromise;
			// W3C: a datagram larger than maxDatagramSize is discarded and the
			// write resolves, so the writable stays usable for later writes.
			if (chunk.byteLength > this._getMaxDatagramSize()) return;
			await s.sendDatagram(chunk);
			this.#connStats.bytesSent += chunk.byteLength;
			this.#connStats.datagramsOut += 1;
			this._recordSendGroupBytes(policy.groupId, chunk.byteLength);
		});
	}

	/** @internal */
	_recordIncomingDatagram(chunk: Uint8Array): void {
		this.#connStats.bytesReceived += chunk.byteLength;
		this.#connStats.datagramsIn += 1;
	}

	/** @internal */
	_recordIncomingStreamBytes(bytes: number): void {
		this.#connStats.bytesReceived += bytes;
	}
}

function createDatagramWritable(
	wt: WebTransport,
	policy: SendPolicy,
): WritableStream<Uint8Array> {
	return new WritableStream<Uint8Array>({
		async write(chunk) {
			await wt._sendDatagramWithPolicy(toUint8Array(chunk), policy);
		},
	});
}

function createDatagramStreams(
	wt: WebTransport,
	readableType: "bytes" | "default",
): WebTransportDatagramDuplexStream {
	let iter: AsyncIterator<Uint8Array> | null = null;
	const getNext = async (): Promise<IteratorResult<Uint8Array>> => {
		if (!iter) {
			const s = await wt._getSession();
			iter = s.incomingDatagrams()[Symbol.asyncIterator]();
		}
		return iter.next();
	};

	const pull = async (
		controller:
			| ReadableStreamDefaultController<Uint8Array>
			| ReadableByteStreamController,
	) => {
		const { done, value } = await getNext();
		if (done) {
			controller.close();
			return;
		}
		const chunk = new Uint8Array(value);
		wt._recordIncomingDatagram(chunk);
		const byteController = controller as ReadableByteStreamController;
		if (
			readableType === "bytes" &&
			byteController.byobRequest &&
			byteController.byobRequest.view
		) {
			const view = byteController.byobRequest.view as Uint8Array;
			if (view.byteLength < chunk.length) {
				throw new RangeError("BYOB buffer smaller than datagram size");
			}
			view.set(chunk.subarray(0, chunk.length));
			byteController.byobRequest.respond(chunk.length);
			return;
		}
		controller.enqueue(chunk);
	};

	const readable =
		readableType === "bytes"
			? new ReadableStream<Uint8Array>(
					{
						type: "bytes",
						pull,
					} as unknown as object,
					{ highWaterMark: 0 },
				)
			: new ReadableStream<Uint8Array>({ pull }, { highWaterMark: 0 });
	const writable = createDatagramWritable(wt, { groupId: 0, sendOrder: 0 });
	return {
		readable,
		writable,
		createWritable(options?: {
			sendGroup?: WebTransportSendGroup | null;
			sendOrder?: number;
		}): WritableStream<Uint8Array> {
			const state = wt._getState();
			if (state === "closed" || state === "failed") {
				throw new DOMException(
					"Transport is closed or failed",
					"InvalidStateError",
				);
			}
			return createDatagramWritable(wt, wt._resolveSendPolicy(options));
		},
		get maxDatagramSize(): number {
			return wt._getMaxDatagramSize();
		},
	};
}

function attachServerBidiControls(
	duplex: Duplex,
	stream: {
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	},
): WebTransportBidirectionalStream {
	const withControls = stream as WebTransportBidirectionalStream;
	const reset = (duplex as unknown as Partial<Resettable>)[WT_RESET];
	if (typeof reset === "function") {
		withControls[WT_RESET] = (code?: number) => reset.call(duplex, code);
	}
	const stopSending = (duplex as unknown as Partial<StopSendable>)[
		WT_STOP_SENDING
	];
	if (typeof stopSending === "function") {
		withControls[WT_STOP_SENDING] = (code?: number) =>
			stopSending.call(duplex, code);
	}
	return withControls;
}

function attachServerRecvControls(
	readable: Readable,
	stream: ReadableStream<Uint8Array>,
): WebTransportReceiveStream {
	const withControls = stream as WebTransportReceiveStream;
	const stopSending = (readable as unknown as Partial<StopSendable>)[
		WT_STOP_SENDING
	];
	if (typeof stopSending === "function") {
		withControls[WT_STOP_SENDING] = (code?: number) =>
			stopSending.call(readable, code);
	}
	return withControls;
}

type ServerStreamResource = {
	dispose(): void;
	/** The session ended: release the handle; the readable errors with
	 * E_SESSION_CLOSED instead of closing as if the peer had finished. */
	endWithSession(): void;
	reset(code?: number): void;
	stopSending(code?: number): void;
};

/**
 * A native server stream as a W3C pair with independent halves: an accepted
 * or opened bidi stream, or (with the readable already done) the send half of
 * an opened unidirectional stream.
 */
class ServerBidiResource implements ServerStreamResource {
	handle: NativeBidiStreamHandle | null;
	disposed = false;
	/** Set when the session ended before this stream finished by itself. */
	sessionEnded = false;
	/** The read failure (the session ending) that ended both halves; later
	 * writes fail with it. A peer reset ends the readable alone. */
	terminalError: WebTransportError | null = null;
	readableDone = false;
	writableDone = false;
	/** True once the W3C readable began reading the handle (its first direct
	 * pull, or its read-group feeder starting) — a sink cannot open after that. */
	didRead = false;
	private writableStream: WritableStream<Uint8Array> | null = null;
	readonly onDisposed: (resource: ServerStreamResource) => void;

	constructor(
		nativeStream: NativeBidiStreamHandle,
		onDisposed: (resource: ServerStreamResource) => void,
	) {
		this.handle = nativeStream;
		this.onDisposed = onDisposed;
	}

	getWritable(): WritableStream<Uint8Array> {
		this.writableStream ??= new WritableStream<Uint8Array>(this);
		return this.writableStream;
	}

	release(abort: boolean, code = 0): void {
		if (this.disposed) return;
		this.disposed = true;
		const current = this.handle;
		this.handle = null;
		if (current) {
			if (abort) {
				try {
					current.stopSending?.(code);
				} catch {
					// Session teardown may already have closed the stream.
				}
				try {
					current.reset?.(code);
				} catch {
					// Session teardown may already have closed the stream.
				}
			}
			try {
				current.dispose?.();
			} catch {
				// Resource disposal is best-effort during stream teardown.
			}
		}
		this.onDisposed(this);
		// A group-fed readable detaches from the pump and settles.
		this.readOwner.released?.();
	}

	endWithSession(): void {
		if (this.disposed) return;
		this.sessionEnded = true;
		this.release(true);
	}

	dispose(): void {
		this.release(true);
	}

	reset(code?: number): void {
		this.release(true, checkStreamErrorCode(code));
	}

	stopSending(code?: number): void {
		const stopCode = checkStreamErrorCode(code);
		try {
			this.handle?.stopSending?.(stopCode);
		} catch {
			// Session teardown may already have closed the stream.
		}
	}

	/** The readable half's view of this resource (see native-readable.ts). */
	readonly readOwner: NativeReadableOwner = {
		current: () => (this.disposed ? null : this.handle),
		releasedError: () =>
			this.sessionEnded
				? new WebTransportError(E_SESSION_CLOSED as ErrorCode)
				: undefined,
		onRead: () => {
			this.didRead = true;
		},
		onEnd: () => {
			this.readableDone = true;
			this.maybeRelease();
		},
		onError: (err) => {
			const mapped = toWebTransportError(err);
			this.readableDone = true;
			if (isPeerStreamReset(err)) {
				this.maybeRelease();
				return mapped;
			}
			this.terminalError ??= mapped;
			this.release(true);
			return mapped;
		},
		onCancel: (reason) => this.cancel(reason),
	};

	/** See BidiStream.openReadSink — same contract on the W3C wrapper. */
	openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType {
		const current = this.handle;
		if (!current || this.disposed) throw new Error("E_STREAM_RESET");
		if (this.didRead) throw new Error("E_SINK_READ_ACTIVE");
		return openReadSinkOnNativeHandle(
			current as unknown as SinkCapableNativeHandle,
			opts,
		);
	}

	cancel(reason: unknown): void {
		if (this.disposed) return;
		this.readableDone = true;
		// W3C half-close: canceling the readable stops only the peer's sending
		// half. The writable half must stay usable for a response.
		const { code, error } = teardownStreamErrorCode(reason);
		this.stopSending(code);
		this.maybeRelease();
		if (error) throw error;
	}

	async write(chunk: Uint8Array): Promise<void> {
		const current = this.handle;
		if (!current || this.disposed) {
			throw (
				this.terminalError ??
				new WebTransportError(E_SESSION_CLOSED as ErrorCode)
			);
		}
		// A non-BufferSource throws before anything is sent; the QUIC stream
		// stays as it was, as on wasm (the web writable is errored either way).
		const bytes = toUint8Array(chunk);
		try {
			unwrapNativeVoid(await current.write(Buffer.from(bytes)));
		} catch (err) {
			this.writableDone = true;
			try {
				current.reset?.(0);
			} catch {
				// Session teardown may already have closed the stream.
			}
			this.maybeRelease();
			throw toWebTransportError(err);
		}
	}

	async close(): Promise<void> {
		const current = this.handle;
		if (!current || this.disposed) {
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		}
		try {
			const finish = current.finishWait ?? current.finish;
			if (finish) unwrapNativeVoid((await finish.call(current)) ?? null);
			this.writableDone = true;
			this.maybeRelease();
		} catch (err) {
			this.writableDone = true;
			try {
				current.reset?.(0);
			} catch {
				// Session teardown may already have closed the stream.
			}
			this.maybeRelease();
			throw toWebTransportError(err);
		}
	}

	abort(reason: unknown): void {
		if (this.disposed) return;
		this.writableDone = true;
		// W3C half-close: aborting the writable resets only our sending half;
		// the readable half keeps delivering peer data.
		const { code, error } = teardownStreamErrorCode(reason);
		try {
			this.handle?.reset?.(code);
		} catch {
			// Session teardown may already have closed the stream.
		}
		this.maybeRelease();
		if (error) throw error;
	}

	private maybeRelease(): void {
		if (this.readableDone && this.writableDone) this.release(false);
	}
}

/**
 * Keep the writable half allocation lazy for read-only consumers. The W3C
 * surface still exposes the same stable writable stream once it is requested,
 * but high-volume receive paths no longer allocate a sink they never use.
 */
function createServerBidiWebStreams(
	nativeStream: NativeBidiStreamHandle,
	onDisposed: (resource: ServerStreamResource) => void,
): {
	resource: ServerStreamResource;
	stream: WebTransportBidirectionalStream;
} {
	const resource = new ServerBidiResource(nativeStream, onDisposed);
	const readable = createIncomingReadable(nativeStream, resource.readOwner);
	const stream = {
		readable,
		get writable(): WritableStream<Uint8Array> {
			return resource.getWritable();
		},
	} as WebTransportBidirectionalStream;
	return {
		resource,
		stream: attachServerBidiResourceControls(stream, resource),
	};
}

function createServerSendWebStream(
	nativeStream: NativeSendStreamHandle,
	onDisposed: (resource: ServerStreamResource) => void,
): { resource: ServerStreamResource; writable: WritableStream<Uint8Array> } {
	const resource = new ServerBidiResource(
		nativeStream as NativeBidiStreamHandle,
		onDisposed,
	);
	resource.readableDone = true;
	const writable = resource.getWritable() as WritableStream<Uint8Array> &
		Partial<Resettable>;
	writable[WT_RESET] = (code?: number) => resource.reset(code);
	return { resource, writable };
}

function attachServerBidiResourceControls(
	stream: {
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	},
	resource: ServerStreamResource,
): WebTransportBidirectionalStream {
	const withControls = stream as WebTransportBidirectionalStream;
	withControls[WT_RESET] = (code?: number) => resource.reset(code);
	withControls[WT_STOP_SENDING] = (code?: number) => resource.stopSending(code);
	(
		withControls as unknown as {
			openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType;
		}
	).openReadSink = (opts?: StreamSinkOptionsType) =>
		(resource as ServerBidiResource).openReadSink(opts);
	return withControls;
}

class ServerIncomingUniResource implements ServerStreamResource {
	handle: NativeRecvStreamHandle | null;
	disposed = false;
	/** Set when the session ended before this stream finished by itself. */
	sessionEnded = false;
	/** True once the W3C readable began reading the handle (its first direct
	 * pull, or its read-group feeder starting) — a sink cannot open after that. */
	didRead = false;
	readonly onDisposed: (resource: ServerStreamResource) => void;

	constructor(
		nativeStream: NativeRecvStreamHandle,
		onDisposed: (resource: ServerStreamResource) => void,
	) {
		this.handle = nativeStream;
		this.onDisposed = onDisposed;
	}

	release(abort: boolean, code = 0): void {
		if (this.disposed) return;
		this.disposed = true;
		const current = this.handle;
		this.handle = null;
		if (current) {
			if (abort) {
				try {
					current.stopSending?.(code);
				} catch {
					// Session teardown may already have closed the stream.
				}
			}
			try {
				current.dispose?.();
			} catch {
				// Resource disposal is best-effort during stream teardown.
			}
		}
		this.onDisposed(this);
		// A group-fed readable detaches from the pump and settles.
		this.readOwner.released?.();
	}

	endWithSession(): void {
		if (this.disposed) return;
		this.sessionEnded = true;
		this.release(true);
	}

	dispose(): void {
		this.release(true);
	}

	reset(code?: number): void {
		this.release(true, checkStreamErrorCode(code));
	}

	stopSending(code?: number): void {
		const stopCode = checkStreamErrorCode(code);
		try {
			this.handle?.stopSending?.(stopCode);
		} catch {
			// Session teardown may already have closed the stream.
		}
	}

	/** The readable's view of this resource (see native-readable.ts). */
	readonly readOwner: NativeReadableOwner = {
		current: () => (this.disposed ? null : this.handle),
		releasedError: () =>
			this.sessionEnded
				? new WebTransportError(E_SESSION_CLOSED as ErrorCode)
				: undefined,
		onRead: () => {
			this.didRead = true;
		},
		onEnd: () => this.release(false),
		onError: (err) => {
			this.release(true);
			return toWebTransportError(err);
		},
		onCancel: (reason) => this.cancel(reason),
	};

	cancel(reason: unknown): void {
		const { code, error } = teardownStreamErrorCode(reason);
		this.release(true, code);
		if (error) throw error;
	}

	/** See RecvStream.openReadSink — same contract on the W3C wrapper. */
	openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType {
		const current = this.handle;
		if (!current || this.disposed) throw new Error("E_STREAM_RESET");
		if (this.didRead) throw new Error("E_SINK_READ_ACTIVE");
		return openReadSinkOnNativeHandle(
			current as unknown as SinkCapableNativeHandle,
			opts,
		);
	}
}

function createServerIncomingUniWebReadable(
	nativeStream: NativeRecvStreamHandle,
	onDisposed: (resource: ServerStreamResource) => void,
): {
	resource: ServerStreamResource;
	readable: WebTransportReceiveStream;
} {
	const resource = new ServerIncomingUniResource(nativeStream, onDisposed);
	const readable = createIncomingReadable(nativeStream, resource.readOwner);
	const withControls = readable as WebTransportReceiveStream;
	withControls[WT_STOP_SENDING] = (code?: number) => resource.stopSending(code);
	(
		withControls as unknown as {
			openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType;
		}
	).openReadSink = (opts?: StreamSinkOptionsType) =>
		resource.openReadSink(opts);
	return { resource, readable: withControls };
}

function createServerIncomingBidiStreams(
	nativeHandle: any,
	isClosed: () => boolean,
	closedPromise?: Promise<unknown>,
): ReadableStream<WebTransportBidirectionalStream> {
	// Pull-based: streams are accepted from native only as fast as the
	// consumer reads them, so a slow/stalled consumer cannot pile up
	// unbounded native handles in the queue.
	let cancelled = false;
	const activeStreams = new Set<ServerStreamResource>();
	const removeActiveStream = (resource: ServerStreamResource) =>
		activeStreams.delete(resource);
	const endActiveStreams = () => {
		for (const stream of activeStreams) stream.endWithSession();
		activeStreams.clear();
	};
	void closedPromise?.then(endActiveStreams, endActiveStreams);
	return new ReadableStream({
		async pull(controller) {
			if (cancelled) return;
			if (isClosed()) {
				endActiveStreams();
				controller.close();
				return;
			}
			try {
				const nativeStream = await nativeHandle.acceptBidiStream();
				if (cancelled) {
					nativeStream?.stopSending?.(0);
					nativeStream?.reset?.(0);
					nativeStream?.dispose?.();
					return;
				}
				if (!nativeStream) {
					controller.close();
					return;
				}
				const direct = createServerBidiWebStreams(
					nativeStream,
					removeActiveStream,
				);
				activeStreams.add(direct.resource);
				controller.enqueue(direct.stream);
			} catch (err) {
				if (isClosed() || isSessionCloseError(err)) {
					endActiveStreams();
					controller.close();
					return;
				}
				controller.error(toWebTransportError(err));
			}
		},
		cancel() {
			// Only stop accepting new streams. Streams already handed to the
			// application stay owned by it and are released by their own
			// lifecycle or by session close.
			cancelled = true;
		},
	});
}

function createServerIncomingUniStreams(
	nativeHandle: any,
	isClosed: () => boolean,
	closedPromise?: Promise<unknown>,
): ReadableStream<WebTransportReceiveStream> {
	// Pull-based for the same backpressure reasons as the bidi variant.
	let cancelled = false;
	const activeStreams = new Set<ServerStreamResource>();
	const removeActiveStream = (resource: ServerStreamResource) =>
		activeStreams.delete(resource);
	const endActiveStreams = () => {
		for (const stream of activeStreams) stream.endWithSession();
		activeStreams.clear();
	};
	void closedPromise?.then(endActiveStreams, endActiveStreams);
	return new ReadableStream({
		async pull(controller) {
			if (cancelled) return;
			if (isClosed()) {
				endActiveStreams();
				controller.close();
				return;
			}
			try {
				const nativeStream = await nativeHandle.acceptUniStream();
				if (cancelled) {
					nativeStream?.stopSending?.(0);
					return;
				}
				if (!nativeStream) {
					controller.close();
					return;
				}
				const direct = createServerIncomingUniWebReadable(
					nativeStream,
					removeActiveStream,
				);
				activeStreams.add(direct.resource);
				controller.enqueue(direct.readable);
			} catch (err) {
				if (isClosed() || isSessionCloseError(err)) {
					endActiveStreams();
					controller.close();
					return;
				}
				controller.error(toWebTransportError(err));
			}
		},
		cancel() {
			// Only stop accepting new streams. Streams already handed to the
			// application stay owned by it and are released by their own
			// lifecycle or by session close.
			cancelled = true;
		},
	});
}

/**
 * Ends a facade incoming-stream readable once the session's accept loop is
 * over. Per the W3C cleanup algorithm the readable closes on a clean close
 * (local, or a peer's application close) and errors on an abrupt end such as
 * an idle timeout, so the cause is read from `closed`, the one place it lives.
 * The Node-style iterators this wraps keep ending cleanly either way.
 */
async function endIncomingStreams(
	wt: WebTransport,
	controller: ReadableStreamDefaultController<any>,
): Promise<void> {
	const info = await wt.closed.catch(() => null);
	if (info && isIdleTimeoutReason(info.reason)) {
		controller.error(
			createMappedError(
				E_SESSION_IDLE_TIMEOUT as ErrorCode,
				info.reason ?? E_SESSION_IDLE_TIMEOUT,
				wt._isStrictW3CErrors(),
			),
		);
		return;
	}
	controller.close();
}

function createIncomingBidiStreams(wt: WebTransport): ReadableStream<{
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
}> {
	// Pull-based: accept from the session only as fast as the consumer reads.
	let iter: AsyncIterator<Duplex> | null = null;
	return new ReadableStream({
		async pull(controller) {
			if (!iter) {
				const s = await wt._getSession();
				iter = s.incomingBidirectionalStreams()[Symbol.asyncIterator]();
			}
			const { value: duplex, done } = await iter.next();
			if (done) {
				await endIncomingStreams(wt, controller);
				return;
			}
			controller.enqueue(
				await nodeDuplexToWebBidi(
					duplex,
					undefined,
					undefined,
					undefined,
					(bytes) => {
						wt._recordIncomingStreamBytes(bytes);
					},
					wt._isStrictW3CErrors(),
				),
			);
		},
		cancel() {
			void iter?.return?.();
		},
	});
}

function createIncomingUniStreams(
	wt: WebTransport,
): ReadableStream<ReadableStream<Uint8Array>> {
	// Pull-based: accept from the session only as fast as the consumer reads.
	let iter: AsyncIterator<Readable> | null = null;
	return new ReadableStream({
		async pull(controller) {
			if (!iter) {
				const s = await wt._getSession();
				iter = s.incomingUnidirectionalStreams()[Symbol.asyncIterator]();
			}
			const { value: readable, done } = await iter.next();
			if (done) {
				await endIncomingStreams(wt, controller);
				return;
			}
			controller.enqueue(
				nodeReadableToWebReadable(
					readable,
					(bytes) => {
						wt._recordIncomingStreamBytes(bytes);
					},
					wt._isStrictW3CErrors(),
				),
			);
		},
		cancel() {
			void iter?.return?.();
		},
	});
}

function nodeDuplexToWebBidi(
	duplex: Duplex,
	scheduler?: SendScheduler,
	policy?: SendPolicy,
	onWriteBytes?: (bytes: number) => void,
	onReadBytes?: (bytes: number) => void,
	strictW3CErrors = false,
	destroyOnReadableCancel = false,
): Promise<{
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
}> {
	const readable = nodeReadableToWebReadable(
		duplex,
		onReadBytes,
		strictW3CErrors,
		destroyOnReadableCancel,
	);
	const writable = nodeWritableToWebWritable(
		duplex,
		scheduler,
		policy,
		onWriteBytes,
		strictW3CErrors,
	);
	return Promise.resolve({ readable, writable });
}

/**
 * The native-backed client streams' readable: a byte stream pulling the addon
 * directly, with the Node stream kept only as the owner of the handle's
 * lifecycle (see `directReadOwner` in streams.ts). Null for anything without
 * a native handle, which keeps the Node adapter below.
 */
function directNativeReadable(
	r: Readable,
	onReadBytes: ((bytes: number) => void) | undefined,
	strictW3CErrors: boolean,
	destroyOnCancel: boolean,
): ReadableStream<Uint8Array> | null {
	const owner = (r as unknown as Partial<DirectReadable>)[WT_DIRECT_READ_OWNER];
	if (typeof owner !== "function") return null;
	const direct = owner.call(r, {
		toError: (err: unknown) => toWebTransportError(err, strictW3CErrors),
		destroyOnCancel,
	});
	if (!direct) return null;
	if (onReadBytes) direct.onBytes = onReadBytes;
	return createNativeByteReadable(direct);
}

function nodeReadableToWebReadable(
	r: Readable,
	onReadBytes?: (bytes: number) => void,
	strictW3CErrors = false,
	destroyOnCancel = true,
): ReadableStream<Uint8Array> {
	const direct = directNativeReadable(
		r,
		onReadBytes,
		strictW3CErrors,
		destroyOnCancel,
	);
	if (direct) return direct;
	const stopSendable = r as unknown as Partial<StopSendable>;
	// Pull-based so the web stream's highWaterMark actually bounds buffering:
	// a slow consumer stops pulls, which stops draining the native channel,
	// which lets QUIC flow control push back on the peer. The previous eager
	// start() loop buffered a fast sender unboundedly.
	const iter = r[Symbol.asyncIterator]();
	return new ReadableStream<Uint8Array>({
		async pull(controller) {
			try {
				const { value: chunk, done } = await iter.next();
				if (done) {
					controller.close();
					return;
				}
				const bytes =
					chunk instanceof Uint8Array ? chunk : new Uint8Array(chunk);
				if (onReadBytes) onReadBytes(bytes.byteLength);
				controller.enqueue(bytes);
			} catch (err) {
				controller.error(toWebTransportError(err, strictW3CErrors));
			}
		},
		async cancel(reason) {
			const { code, error } = teardownStreamErrorCode(reason);
			const fn = stopSendable[WT_STOP_SENDING];
			if (typeof fn === "function") fn.call(r, code);
			// Abort the Node/native stream before asking its async iterator to
			// return. A pending iterator.next() owns the N-API stream handle; if
			// return() runs first, cancellation can wait on that read while the
			// native stop/reset signal is still queued behind it.
			if (destroyOnCancel && !r.destroyed) r.destroy();
			await iter.return?.();
			if (error) throw error;
		},
	});
}

/**
 * Node refuses a write on a destroyed stream with `ERR_STREAM_DESTROYED`
 * before `_write` runs; report what ended the sending half instead.
 */
function writeFailureCause(w: Writable, err: Error): Error {
	if ((err as { code?: unknown }).code !== "ERR_STREAM_DESTROYED") return err;
	const recorded = (w as unknown as Partial<WriteErrorSource>)[
		WT_WRITE_ERROR
	]?.call(w);
	return (
		recorded ??
		w.errored ??
		new WebTransportError(E_STREAM_RESET as ErrorCode, "E_STREAM_RESET")
	);
}

function nodeWritableToWebWritable(
	w: Writable,
	scheduler?: SendScheduler,
	policy?: SendPolicy,
	onWriteBytes?: (bytes: number) => void,
	strictW3CErrors = false,
): WritableStream<Uint8Array> {
	const resettable = w as unknown as Partial<Resettable>;
	return new WritableStream<Uint8Array>({
		async write(chunk) {
			const bytes = toUint8Array(chunk);
			const run = () =>
				new Promise<void>((resolve, reject) => {
					w.write(Buffer.from(bytes), (err: Error | null | undefined) =>
						err ? reject(writeFailureCause(w, err)) : resolve(),
					);
				});
			try {
				if (scheduler && policy) {
					await scheduler.enqueue(policy, run);
				} else {
					await run();
				}
			} catch (err) {
				throw toWebTransportError(err, strictW3CErrors);
			}
			if (onWriteBytes) onWriteBytes(bytes.byteLength);
		},
		close() {
			return new Promise<void>((resolve, reject) => {
				w.end((err: Error | null | undefined) => {
					if (err) {
						reject(toWebTransportError(err, strictW3CErrors));
						return;
					}
					resolve();
				});
			});
		},
		abort(reason) {
			const { code, error } = teardownStreamErrorCode(reason);
			// A bidi stream's writable resets its sending half alone (W3C).
			const abortSend = (w as unknown as Partial<SendAbortable>)[WT_ABORT_SEND];
			const fn = abortSend ?? resettable[WT_RESET];
			if (typeof fn === "function") fn.call(w, code);
			if (error) throw error;
		},
	});
}

function createNativeClientSessionForTests(
	nativeHandle: any,
	strictW3CErrors = false,
): ClientSession {
	return new NativeClientSession(
		nativeHandle,
		Promise.resolve(),
		new Promise<CloseInfo>(() => {}),
		strictW3CErrors,
	);
}

function createNativeServerSessionForTests(nativeHandle: any): ServerSession {
	return new NativeServerSession(
		nativeHandle,
		new Promise<CloseInfo>(() => {}),
		DEFAULT_LIMITS.backpressureTimeoutMs,
	);
}

/** @internal */
export const __TESTING__ = {
	/**
	 * Server surfaces excluded from the 1.0 contract (reflector, campaign
	 * getters and diagnostics, campaign counters). Unstable; see
	 * server-internals.ts.
	 */
	serverInternals,
	createNativeClientSessionForTests,
	createNativeServerSessionForTests,
	createServerIncomingBidiStreamsForTests: createServerIncomingBidiStreams,
	createServerIncomingUniStreamsForTests: createServerIncomingUniStreams,
	tryLoadNativeAddonForTests: tryLoadNativeAddon,
	buildNativeAddonLoadErrorMessageForTests: buildNativeAddonLoadErrorMessage,
	nativeAddonOverrideRequestsFromEnvForTests:
		nativeAddonOverrideRequestsFromEnv,
	connectWithNativeForTests: connectWithNative,
	nativeStreamHandlesSnapshotForTests: () =>
		native?.nativeStreamHandlesSnapshot?.(),
	nativeAwaitProbeSnapshotForTests: () => native?.nativeAwaitProbeSnapshot?.(),
	nativeEventBatchersLiveForTests: () => native?.nativeEventBatchersLive?.(),
	pacerStatsForwardsForTests: pacerStatsForwards,
	nativeErrorCodes: KNOWN_ERROR_CODES,
	extractMessageErrorCodeForTests: extractMessageErrorCode,
	parseDatagramBatchSizeForTests: parseDatagramBatchSize,
	/** Frozen snapshot of what this process resolved at module init. */
	datagramBatchConfigForTests: (): Readonly<{
		batchSize: number;
		diagnosticsEnabled: boolean;
		defaultBatchSize: number;
		maxBatchSize: number;
	}> =>
		Object.freeze({
			batchSize: datagramBatchSize,
			diagnosticsEnabled: datagramBatchDiagnosticsEnabled,
			defaultBatchSize: DEFAULT_DATAGRAM_BATCH,
			maxBatchSize: MAX_DATAGRAM_BATCH,
		}),
	/** The exact generator both native session classes run. */
	createIncomingDatagramIteratorForTests: createIncomingDatagramIterator,
	datagramBatchDiagnosticsSnapshotForTests: datagramBatchDiagnosticsSnapshot,
	datagramBatchMismatchMessageForTests: DATAGRAM_BATCH_MISMATCH_MESSAGE,
	parseStreamBatchBytesForTests: parseStreamBatchBytes,
	/** Frozen snapshot of what this process resolved at module init. */
	streamBatchConfigForTests: streamBatchConfig,
	/** G5's crossing instrument: crossings/s, mean bytes/crossing, max batch. */
	streamBatchDiagnosticsSnapshotForTests: streamBatchDiagnosticsSnapshot,
	resetStreamBatchDiagnosticsForTests: resetStreamBatchDiagnostics,
	/** The exact receive-side crossing both incoming-stream readables run. */
	readStreamChunkForTests: readStreamChunk,
	/** The direct byte-stream readable every native incoming stream uses. */
	createNativeByteReadableForTests: createNativeByteReadable,
	/** The cross-stream delivery pump (read-group.ts), driven by a fake group. */
	ReadGroupPumpForTests: ReadGroupPump,
	readGroupConfigForTests: readGroupConfig,
	readGroupStateSnapshotForTests: readGroupStateSnapshot,
	setReadGroupMaxEntriesForTests,
	readGroupDiagnosticsSnapshotForTests: readGroupDiagnosticsSnapshot,
	resetReadGroupDiagnosticsForTests: resetReadGroupDiagnostics,
	/** The addon's group constructor, when this addon has one. */
	createNativeReadGroupForTests: (): NativeReadGroup | null => {
		const ReadGroup = (
			native as { StreamReadGroup?: new () => NativeReadGroup } | undefined
		)?.StreamReadGroup;
		return ReadGroup ? new ReadGroup() : null;
	},
	nativePayloadDeliveryModeForTests: () =>
		native?.nativePayloadDeliveryMode?.(),
	nativePayloadEngineOwnedMaxBytesForTests: () =>
		native?.nativePayloadEngineOwnedMaxBytes?.(),
	/** What the addon would configure for a given limits object — the same
	 * merge `createServer` performs, so a test sees the production JSON. */
	transportWindowsForLimitsForTests: (limits?: Partial<LimitsOptions>) =>
		native?.nativeTransportWindows?.(
			JSON.stringify({ ...DEFAULT_LIMITS, ...limits }),
		),
	materializePayloadBatchForTests: (payloads: (Buffer | Uint8Array)[]) =>
		native?.materializePayloadBatchForTests?.(payloads),
};

/**
 * Wrap an existing {@link ClientSession} as a browser-style WebTransport.
 *
 * Use when you obtained a session via {@link connect} but want Web Streams and W3C-style API.
 *
 * @param session - Connected ClientSession from {@link connect}.
 * @returns WebTransport with same lifecycle; `ready` resolves immediately if session is connected.
 *
 * @example
 * ```ts
 * const session = await connect("https://127.0.0.1:4433", { tls: { insecureSkipVerify: true } });
 * const wt = toWebTransport(session);
 * await wt.ready;
 * const writer = wt.datagrams.writable.getWriter();
 * await writer.write(new Uint8Array([1, 2, 3]));
 * writer.releaseLock();
 * session.close();
 * ```
 */
export function toWebTransport(session: ClientSession): WebTransport {
	return new WebTransport(session);
}

// Backend-agnostic facade: the same contract is implemented by the wasm
// backend (`@webtransport-bun/webtransport/wasm`), letting application code
// run unchanged against either backend.
export type { WebTransportLike, WtBidiStream, WtCloseInfo } from "./shared.js";
export { nativeToWebTransportLike } from "./webtransport-like-native.js";

// Backend selection + a high-level WebTransport facade over the wasm endpoint.
//
// The native Node-API addon path stays in index.ts. In a browser / Isolated Web
// App (where `UDPSocket` exists) the wasm backend is used instead, fed by a
// `UdpTransport` (Direct Sockets in production, InMemoryRelay in tests).

import {
	MemoryTicketStoreHost,
	type TicketStoreHost,
	WasmEndpoint,
	type WasmEndpointConstructorOptions,
	type WasmModule,
	type WasmSessionEvents,
	wasmTlsRefusalCode,
} from "./backend-wasm.js";
import { bindPortError, normalizeBindHost } from "./bind-host.js";
import { toUint8Array } from "./buffer-source.js";
import { normalizeCloseInfo, validateCloseInfo } from "./close-info.js";
import { limitRangeError } from "./limit-ranges.js";
export type { TicketStoreHost };
export { MemoryTicketStoreHost };
export {
	FileTicketStoreHost,
	IndexedDBTicketStoreHost,
} from "./ticket-store-hosts.js";
export {
	toWasmServerSession,
	WasmServerSession,
} from "./wasm-server-session.js";

import { createMonotonicDeadline } from "./deadline.js";
import type {
	ErrorCode,
	MetricsSnapshot,
	SessionMetricsSnapshot,
	WasmNormalizedRateLimits,
	WasmRateLimitOptions,
	WebTransportCongestionControl,
} from "./types.js";

export type { MetricsSnapshot, SessionMetricsSnapshot } from "./types.js";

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
	WebTransportError,
} from "./errors.js";

export type { WasmRateLimitOptions } from "./types.js";

import {
	assertBooleanOption,
	assertFunctionOption,
	assertKnownEntryKeys,
	assertKnownKeys,
	assertOptionsContainer,
	optionKeys,
} from "./options.js";
import {
	assertPemArgument,
	assertPemPairComplete,
	decodePem,
} from "./server-tls-args.js";
import type { WebTransportLike, WtCloseInfo } from "./shared.js";
import {
	createW3CMappedError,
	SERVER_CERTIFICATE_HASH_KEYS,
	validateServerCertificateHashEntries,
	validateW3CClientOptions,
	type W3CClientOptionSurface,
	withW3CBrowserName,
} from "./w3c-client-options.js";
import {
	__resetWasmClientPoolForTests,
	wasmCaFingerprint,
	wasmClientPoolMetricsSnapshot,
	wasmPoolKey,
	wasmPoolMakeRoom,
	wasmPoolPut,
	wasmPoolRelease,
	wasmPoolTake,
} from "./wasm-endpoint-pool.js";
import type { UdpTransport } from "./wasm-relay.js";
import { WasmWebTransport } from "./wasm-webtransport.js";
import { wasmToWebTransportLike } from "./webtransport-like-wasm.js";

export { WasmWebTransport } from "./wasm-webtransport.js";
export { __resetWasmClientPoolForTests, wasmClientPoolMetricsSnapshot };

export type WasmLimitsOptions = {
	maxSessions?: number;
	maxHandshakesInFlight?: number;
	maxStreamsPerSessionBidi?: number;
	maxStreamsPerSessionUni?: number;
	maxStreamsGlobal?: number;
	maxDatagramSize?: number;
	maxQueuedBytesGlobal?: number;
	maxQueuedBytesPerSession?: number;
	maxQueuedBytesPerStream?: number;
	backpressureTimeoutMs?: number;
	handshakeTimeoutMs?: number;
	idleTimeoutMs?: number;
};

const WASM_LIMITS_OPTION_KEYS = optionKeys<WasmLimitsOptions>()([
	"maxSessions",
	"maxHandshakesInFlight",
	"maxStreamsPerSessionBidi",
	"maxStreamsPerSessionUni",
	"maxStreamsGlobal",
	"maxDatagramSize",
	"maxQueuedBytesGlobal",
	"maxQueuedBytesPerSession",
	"maxQueuedBytesPerStream",
	"backpressureTimeoutMs",
	"handshakeTimeoutMs",
	"idleTimeoutMs",
]);
const WASM_RATE_LIMIT_OPTION_KEYS = optionKeys<WasmRateLimitOptions>()([
	"handshakesPerSec",
	"handshakesBurst",
	"streamsPerSec",
	"streamsBurst",
	"datagramsPerSec",
	"datagramsBurst",
	"streamOpensPerSec",
	"streamOpensBurst",
	"datagramsIngressPerSec",
	"datagramsIngressBurst",
]);
type WasmRateLimitName = keyof typeof DEFAULT_WASM_RATE_LIMITS;
/** Each wasm rate-limit name with the native (canonical) name it aliases. */
const NATIVE_RATE_LIMIT_NAMES: Partial<
	Record<WasmRateLimitName, keyof WasmRateLimitOptions>
> = {
	streamOpensPerSec: "streamsPerSec",
	streamOpensBurst: "streamsBurst",
	datagramsIngressPerSec: "datagramsPerSec",
	datagramsIngressBurst: "datagramsBurst",
};

/**
 * Default wasm limits. Frozen, as the root `DEFAULT_LIMITS` is: every wasm
 * endpoint reads a missing limit from this object, so writing to it would
 * silently change the defaults of every later server and client.
 */
export const DEFAULT_WASM_LIMITS: Readonly<Required<WasmLimitsOptions>> =
	Object.freeze({
		maxSessions: 2000,
		maxHandshakesInFlight: 200,
		maxStreamsPerSessionBidi: 200,
		maxStreamsPerSessionUni: 200,
		maxStreamsGlobal: 50_000,
		maxDatagramSize: 1200,
		maxQueuedBytesGlobal: 512 * 1024 * 1024,
		maxQueuedBytesPerSession: 2 * 1024 * 1024,
		maxQueuedBytesPerStream: 256 * 1024,
		backpressureTimeoutMs: 5_000,
		handshakeTimeoutMs: 10_000,
		idleTimeoutMs: 60_000,
	});

/** Default wasm rate limits, under the wasm names. Frozen for the same reason. */
export const DEFAULT_WASM_RATE_LIMITS: Readonly<WasmNormalizedRateLimits> =
	Object.freeze({
		handshakesPerSec: 20,
		handshakesBurst: 40,
		streamOpensPerSec: 200,
		streamOpensBurst: 400,
		datagramsIngressPerSec: 2000,
		datagramsIngressBurst: 5000,
	});

export type WasmNormalizedLimits = Required<WasmLimitsOptions>;
export type { WasmNormalizedRateLimits } from "./types.js";

export type WasmEndpointOptions = {
	limits?: WasmLimitsOptions;
	rateLimits?: WasmRateLimitOptions;
	/**
	 * SETTINGS_WT_MAX_SESSIONS advertised/enforced per QUIC connection
	 * (1..=256). When omitted, the Rust default applies (currently 2).
	 */
	wtMaxSessions?: number;
	/** Enable QUIC 0-RTT / early data when the wasm module supports it. */
	enable0Rtt?: boolean;
	/**
	 * When `enable0Rtt` is true, share one process-local ticket store across
	 * endpoints (loopback / same-process resume). Default false = isolated
	 * per-endpoint stores (safer for multi-tenant hosts).
	 */
	shareProcess0RttTicketStore?: boolean;
	/**
	 * Opt-in dynamic QPACK table capacity (bytes). Default 0 (literal-only).
	 * Prefer {@link enableDynamicQpack} for the 4096/16 preset.
	 */
	qpackMaxTableCapacity?: number;
	/** SETTINGS_QPACK_BLOCKED_STREAMS; default 0, or 16 when capacity > 0 and omitted. */
	qpackBlockedStreams?: number;
	/** Alias for `{ qpackMaxTableCapacity: 4096, qpackBlockedStreams: 16 }`. */
	enableDynamicQpack?: boolean;
	/**
	 * Optional JS host for 0-RTT ticket hydrate/dump across fresh endpoints.
	 * Process-local opaque vault blobs only; durable IndexedDB is out of scope.
	 */
	ticketStore?: TicketStoreHost;
	/** Quinn congestion preference wired into TransportConfig. */
	congestionControl?: WebTransportCongestionControl;
	/** Optional structured ops logger. */
	log?: (event: { type: string; [k: string]: unknown }) => void;
	/** When true, log events may include sensitive PEM/key fields. */
	debug?: boolean;
};

export const WASM_ENDPOINT_OPTION_KEYS = optionKeys<WasmEndpointOptions>()([
	"limits",
	"rateLimits",
	"wtMaxSessions",
	"enable0Rtt",
	"shareProcess0RttTicketStore",
	"qpackMaxTableCapacity",
	"qpackBlockedStreams",
	"enableDynamicQpack",
	"ticketStore",
	"congestionControl",
	"log",
	"debug",
]);

export type WasmNormalizedEndpointOptions = {
	limits: Required<WasmLimitsOptions>;
	rateLimits: WasmNormalizedRateLimits;
	/** Present only when the caller set {@link WasmEndpointOptions.wtMaxSessions}. */
	wtMaxSessions?: number;
	/** Present only when the caller set {@link WasmEndpointOptions.enable0Rtt}. */
	enable0Rtt?: boolean;
	shareProcess0RttTicketStore?: boolean;
	qpackMaxTableCapacity?: number;
	qpackBlockedStreams?: number;
	enableDynamicQpack?: boolean;
	congestionControl?: WebTransportCongestionControl;
};

const WASM_U32_MAX = 0xffff_ffff;
// The engine's hard caps (crates/wasm/src/bridge.rs); the capacity cap is
// native's too. Native has no blocked-streams option (it always advertises 0).
const MAX_QPACK_TABLE_CAPACITY = 65_536;
const MAX_QPACK_BLOCKED_STREAMS = 128;
const WASM_STABLE_ERROR_CODES: readonly ErrorCode[] = [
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
	E_INTERNAL,
];

function wasmOperationError(
	detail: string,
	fallbackCode: ErrorCode,
	fallbackMessage: string,
	streamErrorCode: number | null = null,
): WebTransportError {
	const code =
		WASM_STABLE_ERROR_CODES.find(
			(candidate) => detail === candidate || detail.startsWith(`${candidate}:`),
		) ?? fallbackCode;
	return new WebTransportError(code, detail || `${code}: ${fallbackMessage}`, {
		streamErrorCode,
	});
}

/** A read or write on a stream whose session has ended. */
function sessionEndedError(): WebTransportError {
	return new WebTransportError(
		E_SESSION_CLOSED,
		`${E_SESSION_CLOSED}: the stream's session has ended`,
	);
}

/** Same code and `E_INVALID_ARGUMENT: <detail>` message shape the native engine uses. */
function invalidOption(detail: string): WebTransportError {
	return new WebTransportError(
		E_INVALID_ARGUMENT as ErrorCode,
		`E_INVALID_ARGUMENT: ${detail}`,
	);
}

function normalizePositiveInteger(
	name: string,
	value: number,
	maximum = WASM_U32_MAX,
): number {
	if (!Number.isFinite(value) || !Number.isInteger(value)) {
		throw invalidOption(`${name} must be a finite integer`);
	}
	if (value <= 0) {
		throw invalidOption(`${name} must be a positive integer`);
	}
	if (value > maximum) {
		throw invalidOption(`${name} exceeds the supported WASM integer range`);
	}
	return value;
}

/**
 * One `limits` field: the range both engines share (`limit-ranges.ts`), then
 * the wasm engine's own u32 ceiling, which the wasm32 governor needs for the
 * fields with no shared ceiling.
 */
function normalizeLimit(
	key: keyof WasmNormalizedLimits,
	value: number | undefined,
): number {
	if (value === undefined) return DEFAULT_WASM_LIMITS[key];
	const error = limitRangeError(key, value);
	if (error !== null) throw invalidOption(error);
	if (value > WASM_U32_MAX) {
		throw invalidOption(
			`limits.${key} exceeds the supported WASM integer range`,
		);
	}
	return value;
}

/**
 * A QPACK setting over its cap is rejected, not clamped, as on the native
 * backend: advertising something other than what was asked for is a worse
 * answer than saying no.
 */
function normalizeQpackOption(
	name: string,
	value: number,
	maximum: number,
): number {
	if (!Number.isInteger(value) || value < 0 || value > maximum) {
		throw invalidOption(
			`${name} must be an integer between 0 and ${maximum}, got ${value}`,
		);
	}
	return value;
}

/**
 * Validate and default the endpoint options. Every failure (non-integer,
 * non-positive, over a ceiling, a cross-field or `rateLimits` burst < rate
 * violation, `wtMaxSessions`) throws `WebTransportError` with
 * `E_INVALID_ARGUMENT`, the code native uses for the same mistakes.
 */
export function normalizeWasmEndpointOptions(
	options: WasmEndpointOptions = {},
): WasmNormalizedEndpointOptions {
	return normalizeEndpointOptions(options, WASM_ENDPOINT_OPTION_KEYS);
}

/**
 * {@link normalizeWasmEndpointOptions} for an entry point whose options extend
 * the endpoint options: `allowedKeys` is that entry point's whole top-level
 * key list, so its own keys pass and unknown ones are refused here.
 */
function normalizeEndpointOptions(
	options: WasmEndpointOptions,
	allowedKeys: readonly string[],
): WasmNormalizedEndpointOptions {
	assertKnownKeys(options, allowedKeys);
	assertFunctionOption(options.log, "log", false);
	assertKnownKeys(options.limits, WASM_LIMITS_OPTION_KEYS, "limits");
	assertKnownKeys(
		options.rateLimits,
		WASM_RATE_LIMIT_OPTION_KEYS,
		"rateLimits",
	);
	const limits = Object.fromEntries(
		WASM_LIMITS_OPTION_KEYS.map((key) => [
			key,
			normalizeLimit(key, options.limits?.[key]),
		]),
	) as WasmNormalizedLimits;

	if (limits.maxQueuedBytesPerStream > limits.maxQueuedBytesPerSession) {
		throw invalidOption(
			"limits.maxQueuedBytesPerStream must be <= limits.maxQueuedBytesPerSession",
		);
	}
	if (limits.maxQueuedBytesPerSession > limits.maxQueuedBytesGlobal) {
		throw invalidOption(
			"limits.maxQueuedBytesPerSession must be <= limits.maxQueuedBytesGlobal",
		);
	}
	if (limits.maxStreamsPerSessionBidi > limits.maxStreamsGlobal) {
		throw invalidOption(
			"limits.maxStreamsPerSessionBidi must be <= limits.maxStreamsGlobal",
		);
	}
	if (limits.maxStreamsPerSessionUni > limits.maxStreamsGlobal) {
		throw invalidOption(
			"limits.maxStreamsPerSessionUni must be <= limits.maxStreamsGlobal",
		);
	}
	if (limits.handshakeTimeoutMs > limits.idleTimeoutMs) {
		throw invalidOption(
			"limits.handshakeTimeoutMs must be <= limits.idleTimeoutMs",
		);
	}

	const rateLimit = (name: WasmRateLimitName) => {
		const given = options.rateLimits;
		const nativeName = NATIVE_RATE_LIMIT_NAMES[name];
		const own = given?.[name];
		const alias = nativeName === undefined ? undefined : given?.[nativeName];
		if (own !== undefined && alias !== undefined) {
			throw invalidOption(
				`rateLimits.${name} and rateLimits.${nativeName} name the same limit; pass one`,
			);
		}
		const label = `rateLimits.${alias === undefined ? name : nativeName}`;
		return {
			label,
			value: normalizePositiveInteger(
				label,
				own ?? alias ?? DEFAULT_WASM_RATE_LIMITS[name],
			),
		};
	};
	const handshakesPerSec = rateLimit("handshakesPerSec");
	const handshakesBurst = rateLimit("handshakesBurst");
	const streamOpensPerSec = rateLimit("streamOpensPerSec");
	const streamOpensBurst = rateLimit("streamOpensBurst");
	const datagramsIngressPerSec = rateLimit("datagramsIngressPerSec");
	const datagramsIngressBurst = rateLimit("datagramsIngressBurst");
	for (const [rate, burst] of [
		[handshakesPerSec, handshakesBurst],
		[streamOpensPerSec, streamOpensBurst],
		[datagramsIngressPerSec, datagramsIngressBurst],
	] as const) {
		if (burst.value < rate.value) {
			throw invalidOption(`${burst.label} must be >= ${rate.label}`);
		}
	}
	const rateLimits = {
		handshakesPerSec: handshakesPerSec.value,
		handshakesBurst: handshakesBurst.value,
		streamOpensPerSec: streamOpensPerSec.value,
		streamOpensBurst: streamOpensBurst.value,
		datagramsIngressPerSec: datagramsIngressPerSec.value,
		datagramsIngressBurst: datagramsIngressBurst.value,
	};

	let wtMaxSessions: number | undefined;
	if (options.wtMaxSessions !== undefined) {
		wtMaxSessions = normalizePositiveInteger(
			"wtMaxSessions",
			options.wtMaxSessions,
			256,
		);
	}

	assertBooleanOption(options.enable0Rtt, "enable0Rtt");
	assertBooleanOption(
		options.shareProcess0RttTicketStore,
		"shareProcess0RttTicketStore",
	);
	assertBooleanOption(options.enableDynamicQpack, "enableDynamicQpack");
	assertBooleanOption(options.debug, "debug");
	const { enable0Rtt, shareProcess0RttTicketStore, enableDynamicQpack } =
		options;
	// An explicit capacity wins over the boolean, an explicit `0` included:
	// naming a capacity is the more specific request, and naming zero asks for
	// static-only. The native backend resolves the pair the same way.
	let qpackMaxTableCapacity: number | undefined;
	let qpackBlockedStreams: number | undefined;
	if (options.qpackMaxTableCapacity !== undefined) {
		qpackMaxTableCapacity = normalizeQpackOption(
			"qpackMaxTableCapacity",
			options.qpackMaxTableCapacity,
			MAX_QPACK_TABLE_CAPACITY,
		);
	} else if (enableDynamicQpack) {
		qpackMaxTableCapacity = 4096;
	}
	if (options.qpackBlockedStreams !== undefined) {
		qpackBlockedStreams = normalizeQpackOption(
			"qpackBlockedStreams",
			options.qpackBlockedStreams,
			MAX_QPACK_BLOCKED_STREAMS,
		);
	} else if (qpackMaxTableCapacity !== undefined && qpackMaxTableCapacity > 0) {
		qpackBlockedStreams = 16;
	}

	return {
		limits,
		rateLimits,
		...(wtMaxSessions === undefined ? {} : { wtMaxSessions }),
		...(enable0Rtt === undefined ? {} : { enable0Rtt }),
		...(shareProcess0RttTicketStore === undefined
			? {}
			: { shareProcess0RttTicketStore }),
		...(qpackMaxTableCapacity === undefined ? {} : { qpackMaxTableCapacity }),
		...(qpackBlockedStreams === undefined ? {} : { qpackBlockedStreams }),
		...(enableDynamicQpack === undefined ? {} : { enableDynamicQpack }),
		...(options.congestionControl === undefined
			? {}
			: { congestionControl: options.congestionControl }),
	};
}

/**
 * Opaque ownership of one payload already charged to the Rust governor.
 * Queues move this object with the payload and release it exactly once when
 * the library no longer retains that payload.
 */
export interface WasmPayloadReservation {
	readonly bytes: number;
	readonly released: boolean;
	release(): boolean;
}

type RetainedPayload = {
	data: Uint8Array;
	reservation?: WasmPayloadReservation;
};

type RetainedStreamPayload = RetainedPayload & { fin: boolean };

type ReservationDeliveryOptions = {
	/** @internal The callback assumes ownership and must release on dequeue/drop. */
	retainReservation?: boolean;
};

function accountedReservationBytes(
	data: Uint8Array,
	reservation?: WasmPayloadReservation,
	fin = false,
): number {
	if (fin && data.length === 0) {
		return reservation?.bytes ?? 0;
	}
	return Math.max(1, reservation?.bytes ?? data.length);
}

/**
 * True when the wasm backend should be used (Direct Sockets available).
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export function isWasmRuntime(): boolean {
	return (
		typeof (globalThis as { UDPSocket?: unknown }).UDPSocket !== "undefined"
	);
}

export type BackendKind = "native" | "wasm";

/**
 * W3C `WebTransportConnectionStats` as the wasm engine reports it. quinn-proto
 * counts no expired or lost datagrams, so those members are never present;
 * `droppedIncoming` counts every inbound datagram of the session that was
 * dropped before the application read it (over the ingress rate, over the
 * queued-byte budget, or pushed out of the facade's datagram queue).
 */
export type WasmConnectionStats = {
	bytesSent: number;
	bytesReceived: number;
	packetsSent: number;
	packetsReceived: number;
	datagrams: {
		droppedIncoming: number;
		expiredIncoming?: number;
		expiredOutgoing?: number;
		lostOutgoing?: number;
	};
};

/**
 * The backend this runtime would use (`"wasm"` where {@link isWasmRuntime}
 * is true, else `"native"`).
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export function selectBackend(): BackendKind {
	return isWasmRuntime() ? "wasm" : "native";
}

/** A WebTransport stream surfaced through the wasm facade. */
export class WasmStream {
	private dataCb:
		| ((
				data: Uint8Array,
				fin: boolean,
				reservation?: WasmPayloadReservation,
		  ) => void)
		| null = null;
	private dataCbRetainsReservation = false;
	private resetCb: ((code: number) => void) | null = null;
	/** Reset surfaced before a consumer subscribed; replayed by onReset. */
	private pendingResetCode: number | null = null;
	private stoppedCb: ((code: number) => void) | null = null;
	private sessionEndedCb: (() => void) | null = null;
	/** The session ended under a live recv half before anyone subscribed. */
	private sessionEndPending = false;
	/** Set once the session ended: reads and writes fail with E_SESSION_CLOSED. */
	private sessionEnded = false;
	private buffered: RetainedStreamPayload[] = [];
	private bufferedBytes = 0;
	/** Set when the peer STOP_SENDINGs our send half: writes will fail. */
	private stopCode: number | null = null;
	// Per-half completion, mirroring the Rust core. The manager releases this
	// handle only when BOTH halves are done, so a bidi stream that FINs its
	// recv half can still deliver a later STOP_SENDING on its live send half.
	private recvDone: boolean;
	private sendDone: boolean;

	/** @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
	constructor(
		private mgr: WasmTransportManager,
		/** @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
		readonly conn: number,
		/** @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
		readonly handle: number,
		readonly bidi: boolean,
		/** True for a peer-opened stream (via onStreamOpened). */
		incoming = false,
		private session: WasmSession | null = null,
	) {
		// Uni streams have only one half live: a peer-opened uni is recv-only
		// (no send half), a self-opened uni is send-only (no recv half).
		this.recvDone = !bidi && !incoming;
		this.sendDone = !bidi && incoming;
	}

	write(data: Uint8Array): number {
		return this.mgr.endpoint.streamWrite(this.handle, toUint8Array(data));
	}
	/**
	 * Write ALL bytes, waiting out closed flow-control windows. Unlike
	 * {@link write} (which returns the count accepted and may take less than
	 * the full chunk), this never silently drops a tail. Rejects if the stream
	 * is closed or reset mid-write.
	 */
	async writeAll(source: Uint8Array): Promise<void> {
		// Bytes of the BufferSource, not element values: wasm-bindgen copies a
		// non-Uint8Array view into `&[u8]` element by element.
		const data = toUint8Array(source);
		// wt_stream_write copies into wasm synchronously, so the FAST path (the
		// whole chunk accepted by the first write, no yield) needs no copy. Only
		// once we must yield do we snapshot the remainder, since the caller
		// regains control across the await and may reuse its buffer.
		let owned: Uint8Array | null = null;
		let off = 0;
		// Monotonic STALL deadline, re-armed on every accepted byte: the timeout
		// bounds time without progress, not total transfer time — a large chunk
		// draining slowly through a narrow flow-control window must not fail
		// while the peer keeps consuming. (Wall-clock Date.now() here made an
		// NTP step forward look like a stall.)
		let deadline = createMonotonicDeadline(
			this.mgr.options.limits.backpressureTimeoutMs,
		);
		while (off < data.length) {
			if (this._isSessionEnded()) throw sessionEndedError();
			if (this.stopCode !== null) {
				throw new WebTransportError(
					E_STOP_SENDING,
					`${E_STOP_SENDING}: stream stopped by peer (code ${this.stopCode})`,
					{ streamErrorCode: this.stopCode },
				);
			}
			const view = owned ? owned.subarray(off) : data.subarray(off);
			const n = this.write(view);
			if (n < 0) {
				throw this.mgr._streamWriteError(this.conn);
			}
			if (n > 0) {
				off += n;
				deadline = createMonotonicDeadline(
					this.mgr.options.limits.backpressureTimeoutMs,
				);
			}
			if (off < data.length) {
				const remainingMs = deadline.remainingMs();
				if (remainingMs <= 0) {
					throw new WebTransportError(
						E_BACKPRESSURE_TIMEOUT,
						`${E_BACKPRESSURE_TIMEOUT}: stream write remained blocked past backpressureTimeoutMs`,
					);
				}
				if (!owned) owned = data.slice(); // snapshot once before yielding
				// Window closed — wait for real progress (next pump) instead of
				// a fixed 1ms poll, capped so a stalled peer can't hang forever.
				// The loop re-attempts the write before the deadline check, so a
				// window that opened during the wait is never thrown away.
				await this.mgr.endpoint.waitForProgress(Math.min(50, remainingMs));
			}
		}
	}
	/** Pause inbound delivery; QUIC flow control throttles the sender. */
	pause(): void {
		this.mgr.endpoint.streamPause(this.handle);
	}
	/** Resume inbound delivery after {@link pause}. */
	resume(): void {
		this.mgr.endpoint.streamResume(this.handle);
	}
	/** Throws `E_SESSION_CLOSED`, sending nothing, once the stream's session ended. */
	finish(): void {
		if (this._isSessionEnded()) throw sessionEndedError();
		this.mgr.endpoint.streamFinish(this.handle);
		this.sendDone = true;
		this._maybeRelease();
	}
	/** Throws `E_INVALID_ARGUMENT`, changing nothing, unless `code` is an integer in `0..2^32-1`. */
	reset(code: number): void {
		this.mgr.endpoint.streamReset(this.handle, checkStreamErrorCode(code));
		this.sendDone = true;
		this._maybeRelease();
	}
	/**
	 * STOP_SENDING on the recv half (cancel an incoming readable). Throws
	 * `E_INVALID_ARGUMENT`, changing nothing, unless `code` is an integer in
	 * `0..2^32-1`.
	 */
	stop(code: number): void {
		this.mgr.endpoint.streamStop(this.handle, checkStreamErrorCode(code));
		this.recvDone = true;
		this._dropRetained();
		this._maybeRelease();
	}

	onData(
		cb: (
			data: Uint8Array,
			fin: boolean,
			reservation?: WasmPayloadReservation,
		) => void,
		options: ReservationDeliveryOptions = {},
	): void {
		this.dataCb = cb;
		this.dataCbRetainsReservation = options.retainReservation === true;
		const buffered = this.buffered;
		this.buffered = [];
		this.bufferedBytes = 0;
		for (let index = 0; index < buffered.length; index += 1) {
			const item = buffered[index];
			if (!item) continue;
			try {
				this._deliverData(item);
			} catch (error) {
				for (const pending of buffered.slice(index + 1)) {
					pending.reservation?.release();
				}
				throw error;
			}
		}
	}
	onReset(cb: (code: number) => void): void {
		this.resetCb = cb;
		// A reset surfaced before subscription (e.g. a recv-budget overflow on a
		// stream nobody was reading yet) must not strand a later consumer.
		if (this.pendingResetCode !== null) {
			const code = this.pendingResetCode;
			this.pendingResetCode = null;
			cb(code);
		}
	}
	/** Peer STOP_SENDING on our send half; reads continue, writes will fail. */
	onStopped(cb: (code: number) => void): void {
		this.stoppedCb = cb;
		if (this.stopCode !== null) cb(this.stopCode);
	}
	/**
	 * @internal The session ended while the recv half was live: the read side
	 * fails with E_SESSION_CLOSED. Replayed for a late subscriber, like onReset.
	 */
	onSessionEnded(cb: () => void): void {
		this.sessionEndedCb = cb;
		if (this.sessionEndPending) {
			this.sessionEndPending = false;
			cb();
		}
	}

	/** @internal */
	_pushData(
		data: Uint8Array,
		fin: boolean,
		reservation?: WasmPayloadReservation,
	): void {
		const retained = { data, fin, reservation };
		if (this.dataCb) {
			// A throwing consumer must not skip the fin bookkeeping: without it
			// the handle stays in mgr.streams until connection teardown.
			// (_deliverData already releases the reservation on the throw path.)
			try {
				this._deliverData(retained);
			} finally {
				if (fin) {
					this.recvDone = true;
					this._maybeRelease();
				}
			}
			return;
		}
		const nextBytes =
			this.bufferedBytes + accountedReservationBytes(data, reservation, fin);
		if (nextBytes > this.mgr.options.limits.maxQueuedBytesPerStream) {
			reservation?.release();
			this.mgr._reportResourceError(
				new Error("E_QUEUE_FULL: maxQueuedBytesPerStream reached"),
			);
			this._failInboundPressure();
			return;
		}
		this.buffered.push(retained);
		this.bufferedBytes = nextBytes;
		if (fin) {
			this.recvDone = true;
			this._maybeRelease();
		}
	}
	/**
	 * @internal Recv-budget failure (queue overflow or a failed host-reservation
	 * adoption): fail the recv half CLOSED instead of silently dropping payload
	 * bytes — if JS/Rust accounting ever drift, a live stream missing bytes is
	 * silent data corruption. STOP_SENDING tells the peer; the reset surfaced
	 * here (buffered chunks are still delivered first on a late onData
	 * subscribe) errors the consumer instead of hanging it until idle timeout.
	 */
	_failInboundPressure(): void {
		if (this.recvDone) return;
		this.mgr.endpoint.streamStop(this.handle, 0);
		this.recvDone = true;
		this._surfaceReset(0);
		this._maybeRelease();
	}
	/** Deliver a reset now, or park it for the eventual onReset subscriber. */
	private _surfaceReset(code: number): void {
		if (this.resetCb) this.resetCb(code);
		else this.pendingResetCode = code;
	}
	/** @internal */
	_pushReset(code: number): void {
		this._dropRetained();
		// Park for a late subscriber like every other reset path — a peer reset
		// arriving before onReset must error the eventual consumer, not vanish.
		this._surfaceReset(code);
		// A reset ends the recv half. On connection teardown the manager also
		// force-releases, so mark the send half done too to guarantee release.
		this.recvDone = true;
		this._maybeRelease();
	}
	/** @internal */
	_pushStopped(code: number): void {
		if (this.stopCode === null) {
			this.stopCode = code;
			this.stoppedCb?.(code);
		}
		this.sendDone = true;
		this._maybeRelease();
	}
	/**
	 * @internal Called when the stream's session (or its connection) ends.
	 * Ends a still-live recv half with E_SESSION_CLOSED, as native does (a
	 * cleanly-FINed stream is already settled), makes later writes fail the
	 * same way, then releases.
	 */
	_closeFromConnection(): void {
		this._dropRetained();
		this.sessionEnded = true;
		if (!this.recvDone) {
			this.recvDone = true;
			// Same parking rule as _pushReset: a consumer subscribing after the
			// session ended must still observe the failure.
			if (this.sessionEndedCb) this.sessionEndedCb();
			else this.sessionEndPending = true;
		}
		this.sendDone = true;
		this.mgr._releaseStream(this.handle);
	}

	/**
	 * Whether the stream's session ended. A stream whose halves both ended
	 * left the manager's map, so the session-end sweep never reaches it; its
	 * session still says so.
	 */
	private _isSessionEnded(): boolean {
		return this.sessionEnded || this.session?._ended === true;
	}

	/** @internal Release from the manager's map once both halves are done. */
	private _maybeRelease(): void {
		if (this.recvDone && this.sendDone) this.mgr._releaseStream(this.handle);
	}

	/** @internal Release every payload still retained before a consumer. */
	_dropRetained(): void {
		for (const item of this.buffered) item.reservation?.release();
		this.buffered = [];
		this.bufferedBytes = 0;
	}

	// INVARIANT (double-release safety): when a callback throws, the release
	// here runs first and the rethrow then reaches dispatchDecodedWasmEvent's
	// catch, which releases the same RAW token id again. That second release is
	// a safe no-op ONLY because both happen synchronously in the same dispatch
	// — no wt_poll_event (and thus no Rust-side token allocation) can interleave,
	// so the id cannot yet have been reused for a different live reservation.
	// (Rust reuses freed token ids; see backend-wasm.ts dispatchDecodedWasmEvent.)
	private _deliverData(item: RetainedStreamPayload): void {
		const callback = this.dataCb;
		if (!callback) return;
		if (this.dataCbRetainsReservation) {
			try {
				callback(item.data, item.fin, item.reservation);
			} catch (error) {
				item.reservation?.release();
				throw error;
			}
			return;
		}
		try {
			callback(item.data, item.fin);
		} finally {
			item.reservation?.release();
		}
	}
}

/** A WebTransport session (one QUIC connection) through the wasm facade. */
/**
 * Settle with `operation`, or reject once `ms` pass. The operation is left to
 * finish (or not) on its own; its late result is ignored.
 */
function withTicketStoreBound<T>(
	operation: Promise<T>,
	ms: number,
	label: string,
): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	const bound = new Promise<never>((_, reject) => {
		timer = setTimeout(
			() => reject(new Error(`${label} did not settle within ${ms}ms`)),
			ms,
		);
	});
	return Promise.race([operation, bound]).finally(() => {
		if (timer) clearTimeout(timer);
	});
}

export class WasmSession {
	/** Resolves once established; REJECTS if the connection fails first. */
	readonly ready: Promise<void>;
	/** Resolves with close info after establishment, rejects if connect fails. */
	readonly closed: Promise<WtCloseInfo>;
	/**
	 * Resolves when the peer sends WT_DRAIN_SESSION, or when this side starts
	 * closing. Draining is advisory: the session keeps working until it closes.
	 */
	readonly draining: Promise<void>;
	private resolveReady!: () => void;
	private rejectReady!: (err: Error) => void;
	private resolveClosed!: (info: WtCloseInfo) => void;
	private resolveDraining!: () => void;
	private rejectClosed!: (err: Error) => void;
	private isClosed = false;
	private closeRequested = false;
	private localCloseInfo: WtCloseInfo | null = null;
	private established = false;
	private datagramCb:
		| ((data: Uint8Array, reservation?: WasmPayloadReservation) => void)
		| null = null;
	private datagramCbRetainsReservation = false;
	private datagramQueue: RetainedPayload[] = [];
	private datagramQueuedBytes = 0;
	private incomingCb: ((stream: WasmStream) => void) | null = null;
	private incomingQueue: WasmStream[] = [];
	private datagramsInCount = 0;
	private datagramsOutCount = 0;
	/** Inbound datagrams dropped above the endpoint, for getStats(). */
	private datagramsDroppedCount = 0;

	/** @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
	constructor(
		private mgr: WasmTransportManager,
		/** @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
		readonly conn: number,
		private _sessionId: bigint,
		private readonly configuredMaxDatagramSize: number,
	) {
		this.ready = new Promise((res, rej) => {
			this.resolveReady = res;
			this.rejectReady = rej;
		});
		// A failed connect rejects `ready`; fire-and-forget consumers that only
		// use `closed` must not die of an unhandled rejection.
		this.ready.catch(() => {});
		this.closed = new Promise((res, rej) => {
			this.resolveClosed = res;
			this.rejectClosed = rej;
		});
		this.closed.catch(() => {});
		this.draining = new Promise((res) => {
			this.resolveDraining = res;
		});
	}

	get sessionId(): bigint {
		return this._sessionId;
	}

	/** Endpoint backpressure timeout used by waitUntilAvailable stream opens. */
	get backpressureTimeoutMs(): number {
		return this.mgr.options.limits.backpressureTimeoutMs;
	}

	/** @internal True once the session is fully closed. */
	get _ended(): boolean {
		return this.isClosed;
	}

	/** True once close was requested or the session is fully closed. */
	get isClosingOrClosed(): boolean {
		return this.isClosed || this.closeRequested;
	}

	/**
	 * Remote address of this session's connection, matching the native
	 * `ServerSession.peer` shape. Falls back to `0.0.0.0:0` once the connection
	 * is gone, or on a wasm package predating the `wt_conn_peer` export.
	 */
	get peer(): { ip: string; port: number } {
		return this.mgr.endpoint.connPeer(this.conn) ?? { ip: "0.0.0.0", port: 0 };
	}

	/** The congestion control this session's endpoint was created with. */
	get congestionControl(): WebTransportCongestionControl {
		return this.mgr.options.congestionControl ?? "default";
	}

	/** Quinn connection stats for W3C getStats(). */
	connectionStats(): WasmConnectionStats {
		const stats = this.mgr.endpoint.connStats(this.conn, this.sessionId);
		const live = stats && !stats.error ? stats : null;
		return {
			bytesSent: live?.bytesSent ?? 0,
			bytesReceived: live?.bytesReceived ?? 0,
			packetsSent: live?.packetsSent ?? 0,
			packetsReceived: live?.packetsReceived ?? 0,
			datagrams: {
				droppedIncoming:
					(live?.datagrams.droppedIncoming ?? 0) + this.datagramsDroppedCount,
			},
		};
	}

	/** @internal Bind the real CONNECT stream id once SessionEstablished arrives. */
	_bindSessionId(sessionId: bigint): void {
		this._sessionId = sessionId;
	}

	/**
	 * Effective per-session cap on inbound bytes this session may retain
	 * (`limits.maxQueuedBytesPerSession`). Consumers that queue on top of the
	 * session, such as the W3C facade, keep their own bound within it.
	 */
	get maxQueuedBytesPerSession(): number {
		return this.mgr.options.limits.maxQueuedBytesPerSession;
	}

	get maxDatagramSize(): number {
		return this.mgr._effectiveMaxDatagramSize(
			this.conn,
			this.sessionId,
			this.configuredMaxDatagramSize,
		);
	}

	/** Whether this connection has 0-RTT keys (ticket present). Default-off endpoints stay false. */
	get has0Rtt(): boolean {
		return this.mgr.endpoint.has0Rtt(this.conn);
	}

	/** Whether the peer accepted 0-RTT for this connection. */
	get accepted0Rtt(): boolean {
		return this.mgr.endpoint.accepted0Rtt(this.conn);
	}

	async sendDatagram(source: Uint8Array): Promise<void> {
		const data = toUint8Array(source);
		this.assertOpen("send a datagram");
		if (data.byteLength > this.maxDatagramSize) {
			this.mgr.emitLog("limit_exceeded", {
				context: "sendDatagram",
				detail: "maxDatagramSize exceeded",
			});
			// The code and bare message native reports for the same refusal.
			throw new WebTransportError(E_QUEUE_FULL, E_QUEUE_FULL);
		}
		// A server send made while others wait goes behind them, as on native.
		const behind = this.mgr.isServer && this.mgr._hasDatagramWaiters(this);
		if (!behind && this._trySendDatagram(data)) return;
		// As on native: a server send waits for the byte budget, a client send
		// fails at once.
		if (!this.mgr.isServer)
			throw new WebTransportError(E_QUEUE_FULL, E_QUEUE_FULL);
		// The caller may reuse its buffer once this call yields.
		return this.mgr._awaitDatagramBudget(this, data.slice());
	}

	/**
	 * @internal Send `data` now. False when the queued-byte budget cannot fit
	 * it; any other refusal throws.
	 */
	_trySendDatagram(data: Uint8Array): boolean {
		if (!this.mgr.endpoint.sendDatagram(this.conn, this.sessionId, data)) {
			const detail = this.mgr.endpoint.takeDatagramSendError();
			if (detail.startsWith(DATAGRAM_BUDGET_FULL)) return false;
			throw this.mgr._datagramSendError(this.conn, this.sessionId, detail);
		}
		this.datagramsOutCount += 1;
		this.mgr._recordDatagramOut();
		return true;
	}

	/**
	 * Ask the peer to stop starting new streams and datagrams on this session
	 * (WT_DRAIN_SESSION): a graceful-shutdown signal that leaves in-flight work
	 * running. Returns false when the session is not established.
	 */
	drain(): boolean {
		if (this.isClosingOrClosed) return false;
		return this.mgr.drainSession(this);
	}

	/**
	 * Close this WebTransport session. The peer is told over a WT_CLOSE_SESSION
	 * capsule on the CONNECT stream; the QUIC connection stays up for any other
	 * sessions on it.
	 */
	close(info?: WtCloseInfo): void {
		validateCloseInfo(info);
		if (this.isClosed || this.closeRequested) return;
		this.closeRequested = true;
		// A local close starts the closing phase, which is what `draining`
		// reports; a peer that never drains must not leave it pending.
		this.resolveDraining();
		// The reason travels to the peer, but the close event that resolves
		// `closed` carries only a wasm-side error detail — empty for a clean
		// local close. Keep the caller's info so our own `closed` reports what
		// was asked for, matching native.
		this.localCloseInfo = info ?? {};
		this.mgr._rejectDatagramWaiters(this);
		this.mgr.closeSession(this, info);
	}
	onDatagram(
		cb: (data: Uint8Array, reservation?: WasmPayloadReservation) => void,
		options: ReservationDeliveryOptions = {},
	): void {
		this.datagramCb = cb;
		this.datagramCbRetainsReservation = options.retainReservation === true;
		const datagrams = this.datagramQueue;
		this.datagramQueue = [];
		this.datagramQueuedBytes = 0;
		for (let index = 0; index < datagrams.length; index += 1) {
			const item = datagrams[index];
			if (!item) continue;
			try {
				this._deliverDatagram(item);
			} catch (error) {
				for (const pending of datagrams.slice(index + 1)) {
					pending.reservation?.release();
				}
				throw error;
			}
		}
	}

	/**
	 * @internal Count one inbound datagram dropped above the session (for
	 * example by the W3C facade's bounded queue) in the manager's
	 * `datagramsDropped`. Internal-stability: not part of the public contract.
	 */
	recordDatagramDropped(): void {
		this.datagramsDroppedCount += 1;
		this.mgr._recordDatagramDropped();
	}

	metricsSnapshot(): SessionMetricsSnapshot {
		return {
			datagramsIn: this.datagramsInCount,
			datagramsOut: this.datagramsOutCount,
			streamsActive: this.mgr._activeStreamCount(this.conn, this.sessionId),
			// Retained bytes, not cumulative traffic: use the same reservation
			// accounting the governor charges limits against.
			queuedBytes: this.mgr._sessionQueuedBytes(this.conn, this.sessionId),
		};
	}

	/** Takes no options: any key is `E_INVALID_ARGUMENT`. */
	createBidirectionalStream(options?: Record<string, never>): WasmStream {
		assertKnownKeys(options, []);
		this.assertOpen("create a bidirectional stream");
		return this.mgr.openStream(this, true);
	}
	/** Takes no options: any key is `E_INVALID_ARGUMENT`. */
	createUnidirectionalStream(options?: Record<string, never>): WasmStream {
		assertKnownKeys(options, []);
		this.assertOpen("create a unidirectional stream");
		return this.mgr.openStream(this, false);
	}

	/**
	 * @internal Open again after a refused open, for a caller waiting for a
	 * slot (`waitUntilAvailable`): the first refusal counted in
	 * `limitExceededCount`, a retry's does not.
	 */
	_retryStreamOpen(bidi: boolean): WasmStream {
		this.assertOpen(
			bidi ? "create a bidirectional stream" : "create a unidirectional stream",
		);
		return this.mgr.openStream(this, bidi, true);
	}
	onIncomingStream(cb: (stream: WasmStream) => void): void {
		this.incomingCb = cb;
		for (const s of this.incomingQueue) cb(s);
		this.incomingQueue = [];
	}

	/** @internal */
	_markEstablished(): void {
		if (!this.established) {
			this.established = true;
			this.resolveReady();
		}
	}
	/** @internal The peer sent WT_DRAIN_SESSION. */
	_markDraining(): void {
		this.resolveDraining();
	}
	/** @internal */
	_markClosed(info: WtCloseInfo, errorDetail = ""): void {
		if (!this.isClosed) {
			this.isClosed = true;
			// A session that closed without ever draining still leaves the
			// closing phase behind it; never leave `draining` pending.
			this.resolveDraining();
			this.mgr._rejectDatagramWaiters(this);
			this._dropRetained();
			if (!this.established) {
				const error = wasmOperationError(
					errorDetail ||
						`${E_SESSION_CLOSED}: connection closed before session established (code ${info.code ?? 0})`,
					E_SESSION_CLOSED,
					"connection closed before session established",
				);
				this.rejectReady(error);
				this.rejectClosed(error);
				return;
			}
			// What was asked for locally wins; an absent code or reason reads
			// 0 and "", as on native.
			this.resolveClosed(
				normalizeCloseInfo(this.localCloseInfo ?? undefined, info),
			);
		}
	}
	/** @internal */
	_pushDatagram(
		data: Uint8Array,
		reservation?: WasmPayloadReservation,
	): boolean {
		this.datagramsInCount += 1;
		this.mgr._recordDatagramIn();
		const retained = { data, reservation };
		if (this.datagramCb) {
			this._deliverDatagram(retained);
			return true;
		}
		const nextBytes =
			this.datagramQueuedBytes + accountedReservationBytes(data, reservation);
		if (nextBytes > this.mgr.options.limits.maxQueuedBytesPerSession) {
			reservation?.release();
			this.mgr.emitLog("limit_exceeded", {
				context: "pushDatagram",
				detail: "maxQueuedBytesPerSession reached",
			});
			this.mgr._reportResourceError(
				new Error("E_QUEUE_FULL: maxQueuedBytesPerSession reached"),
			);
			this.recordDatagramDropped();
			return false;
		}
		this.datagramQueue.push(retained);
		this.datagramQueuedBytes = nextBytes;
		return true;
	}
	/** @internal */
	_pushIncomingStream(stream: WasmStream): void {
		if (this.incomingCb) {
			this.incomingCb(stream);
			return;
		}
		const queuedOfKind = this.incomingQueue.filter(
			(candidate) => candidate.bidi === stream.bidi,
		).length;
		const limit = stream.bidi
			? this.mgr.options.limits.maxStreamsPerSessionBidi
			: this.mgr.options.limits.maxStreamsPerSessionUni;
		if (queuedOfKind >= limit) {
			stream.stop(0);
			if (stream.bidi) stream.reset(0);
			const limitName = stream.bidi
				? "maxStreamsPerSessionBidi"
				: "maxStreamsPerSessionUni";
			this.mgr.emitLog("limit_exceeded", {
				context: "pushIncomingStream",
				detail: `${limitName} reached`,
			});
			this.mgr._reportResourceError(
				new Error(`E_LIMIT_EXCEEDED: ${limitName} reached`),
			);
			return;
		}
		this.incomingQueue.push(stream);
	}

	/** @internal Release payloads/streams never handed to an application. */
	_dropRetained(): void {
		for (const item of this.datagramQueue) item.reservation?.release();
		this.datagramQueue = [];
		this.datagramQueuedBytes = 0;
		// The manager owns and tears down the underlying handles; the session must
		// still drop its pre-subscribe references so a user-held closed session
		// cannot retain every incoming stream object indefinitely.
		this.incomingQueue = [];
	}

	private _deliverDatagram(item: RetainedPayload): void {
		const callback = this.datagramCb;
		if (!callback) return;
		if (this.datagramCbRetainsReservation) {
			try {
				callback(item.data, item.reservation);
			} catch (error) {
				item.reservation?.release();
				throw error;
			}
			return;
		}
		try {
			callback(item.data);
		} finally {
			item.reservation?.release();
		}
	}

	private assertOpen(operation: string): void {
		if (!this.isClosed && !this.closeRequested) return;
		throw new WebTransportError(
			E_SESSION_CLOSED,
			`${E_SESSION_CLOSED}: cannot ${operation} after session close`,
		);
	}
}

class ManagerHostReservation implements WasmPayloadReservation {
	private isReleased = false;

	constructor(
		private readonly manager: WasmTransportManager,
		readonly conn: number,
		readonly stream: number | undefined,
		readonly token: number,
		readonly bytes: number,
		/** The session the engine charged these bytes to. */
		readonly sessionId: bigint,
	) {}

	get released(): boolean {
		return this.isReleased;
	}

	release(): boolean {
		if (this.isReleased) return false;
		this.isReleased = true;
		return this.manager._releaseHostReservation(this);
	}
}

/**
 * Owns one wasm endpoint and routes its events to per-connection sessions and
 * per-handle streams. Used for both the client (single session) and server
 * (one session per accepted connection) facades.
 */
function sessionKey(conn: number, sessionId: bigint): string {
	return `${conn}:${sessionId}`;
}

/** Prefix of the engine's refusal of a datagram the byte budget cannot fit. */
const DATAGRAM_BUDGET_FULL = "E_WOULD_BLOCK";

/** A server datagram send parked until the byte budget can fit it. */
type DatagramWaiter = {
	session: WasmSession;
	data: Uint8Array;
	resolve: () => void;
	reject: (error: Error) => void;
	timer: ReturnType<typeof setTimeout> | undefined;
};

/** Placeholder session id for a client connect before SessionEstablished. */
const PENDING_SESSION_ID = -1n;

/** A wasm JSON counter snapshot; a malformed or missing one reads as empty. */
function parseCounterSnapshot(
	read: () => string,
): Record<string, number | undefined> {
	try {
		return JSON.parse(read()) as Record<string, number | undefined>;
	} catch {
		return {};
	}
}

/**
 * The wasm engine's connection and session bookkeeping. `serveOverUdp()` and
 * `connectWasm()` hand one back: its `close()`, `metricsSnapshot()` and
 * `setLog()` are the stable part; the rest of the class is the engine's own
 * plumbing.
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export class WasmTransportManager {
	readonly endpoint: WasmEndpoint;
	private sessions = new Map<string, WasmSession>();
	/** Keys for secondary opens that failed before SessionEstablished. */
	private failedPendingOpens = new Map<string, string>();
	/**
	 * stream handle → owning connection and session, for demux of
	 * stream-data/reset/stopped. A session id alone is not unique: every
	 * connection's first session has the same id.
	 */
	private streamSessionIds = new Map<
		number,
		{ conn: number; sessionId: bigint }
	>();
	private streams = new Map<number, WasmStream>();
	private onSession: ((session: WasmSession) => void) | null;
	/** Transport the manager owns and closes on {@link close}, if any. */
	private ownedTransport: UdpTransport | null = null;
	readonly options: WasmNormalizedEndpointOptions;
	readonly ticketStore: TicketStoreHost | null;
	private lastAuthority: string | null = null;
	private closeStarted = false;
	private readonly closeListeners = new Set<() => void>();
	/** QUIC connections this client manager opened and has not seen close. */
	private readonly liveClientConns = new Set<number>();
	private releaseWhenIdle = false;
	private hostReservations = new Set<ManagerHostReservation>();
	private hostQueuedBytesGlobal = 0;
	/** Keyed by {@link sessionKey}: each session has its own budget, as on native. */
	private hostQueuedBytesPerSession = new Map<string, number>();
	private hostQueuedBytesPerStream = new Map<number, number>();
	private hostResourceError = "";
	private datagramsIn = 0;
	private datagramsOut = 0;
	private datagramsDropped = 0;
	private backpressureWaitCount = 0;
	private backpressureTimeoutCount = 0;
	private datagramWaiters = new Set<DatagramWaiter>();
	/** Payload bytes parked in {@link datagramWaiters}, per session. */
	private datagramBytesWaiting = new Map<WasmSession, number>();
	/** Parked sends in {@link datagramWaiters}, per session. */
	private datagramWaiterCount = new Map<WasmSession, number>();
	private datagramRetryScheduled = false;
	private logFn:
		| ((event: { type: string; [k: string]: unknown }) => void)
		| null = null;
	private debugLog = false;
	private closeResourceSnapshot: ReturnType<
		WasmTransportManager["_currentResourceSnapshot"]
	> | null = null;

	private constructor(
		readonly isServer: boolean,
		onSession: ((session: WasmSession) => void) | null,
		options: WasmNormalizedEndpointOptions,
		makeEndpoint: (events: WasmSessionEvents) => WasmEndpoint,
		ticketStore: TicketStoreHost | null = null,
	) {
		this.onSession = onSession;
		this.options = options;
		this.ticketStore = ticketStore;
		const events: WasmSessionEvents = {
			onEstablished: (conn, sessionId) => {
				const pendingKey = sessionKey(conn, PENDING_SESSION_ID);
				const pending = this.sessions.get(pendingKey);
				if (pending) {
					this.sessions.delete(pendingKey);
					pending._bindSessionId(sessionId);
					this.sessions.set(sessionKey(conn, sessionId), pending);
					pending._markEstablished();
					this.emitLog("session_established", {
						conn,
						sessionId: sessionId.toString(),
					});
					return;
				}
				const s = this.ensureSession(conn, sessionId);
				s._markEstablished();
				this.emitLog("session_established", {
					conn,
					sessionId: sessionId.toString(),
				});
				this.onSession?.(s);
			},
			onDatagram: (conn, sessionId, data, hostToken) => {
				// Use get, not ensureSession: a datagram surfaced after the
				// session was already closed/deleted (final drain on a graceful
				// end) must NOT resurrect a zombie session no consumer holds.
				if (!hostToken) {
					this._reportResourceError(
						new Error("E_INTERNAL: datagram payload missing host reservation"),
					);
					return;
				}
				const reservation = this._adoptHostReservation(
					conn,
					undefined,
					hostToken,
					data.length,
					false,
					sessionId,
				);
				if (!reservation) {
					// Over budget: adoption already released the token and reported
					// the error. A datagram that does not fit is dropped and
					// counted; it never closes the session.
					const dropping = this.sessions.get(sessionKey(conn, sessionId));
					if (dropping) dropping.recordDatagramDropped();
					else this._recordDatagramDropped();
					return;
				}
				const session = this.sessions.get(sessionKey(conn, sessionId));
				if (!session) {
					reservation.release();
					return;
				}
				// A refused datagram releases its own reservation and is counted
				// by the session; there is nothing left to clean up here.
				session._pushDatagram(data, reservation);
			},
			onClosed: (conn, code, detail) => {
				const matching = [...this.sessions.values()].filter(
					(s) => s.conn === conn,
				);
				this.emitLog("session_closed", {
					conn,
					code,
					sessionCount: matching.length,
					detail: detail || undefined,
				});
				for (const s of matching) {
					s._markClosed({ code, reason: detail || undefined }, detail);
					this.sessions.delete(sessionKey(s.conn, s.sessionId));
				}
				this._releaseConnectionHostReservations(conn);
				for (const [handle, ws] of this.streams) {
					if (ws.conn === conn) {
						try {
							ws._closeFromConnection();
						} catch (err) {
							this.onCallbackError?.(err);
						}
						this.streams.delete(handle);
						this.streamSessionIds.delete(handle);
					}
				}
				this.liveClientConns.delete(conn);
				if (this.releaseWhenIdle && this.liveClientConns.size === 0) {
					// Not inline: this runs inside the endpoint's event dispatch.
					queueMicrotask(() => {
						if (this.liveClientConns.size === 0) this.close().catch(() => {});
					});
				}
			},
			onSessionDraining: (conn, sessionId) => {
				this.emitLog("session_draining", {
					conn,
					sessionId: sessionId.toString(),
				});
				this.sessions.get(sessionKey(conn, sessionId))?._markDraining();
			},
			onSessionClosed: (conn, sessionId, code, reason, detail) => {
				const key = sessionKey(conn, sessionId);
				const s = this.sessions.get(key);
				this.emitLog("session_closed", {
					conn,
					sessionId: sessionId.toString(),
					code,
					reason: reason || undefined,
					detail: detail || undefined,
				});
				if (s) {
					s._markClosed(
						{ code, reason: reason || detail || undefined },
						detail,
					);
					this.sessions.delete(key);
				} else {
					// Secondary CONNECT failed/timed out before establish.
					this.failedPendingOpens.set(key, detail);
				}
				this._releaseSessionHostReservations(conn, sessionId);
				for (const [handle, owner] of [...this.streamSessionIds]) {
					if (owner.conn !== conn || owner.sessionId !== sessionId) continue;
					const ws = this.streams.get(handle);
					if (ws) {
						try {
							ws._closeFromConnection();
						} catch (err) {
							this.onCallbackError?.(err);
						}
						this.streams.delete(handle);
					}
					this.streamSessionIds.delete(handle);
				}
			},
			onStreamOpened: (conn, sessionId, stream, bidi) => {
				const s = this.ensureSession(conn, sessionId);
				const ws = new WasmStream(this, conn, stream, bidi, true, s);
				this.streams.set(stream, ws);
				this.streamSessionIds.set(stream, { conn, sessionId });
				s._pushIncomingStream(ws);
			},
			onStreamData: (_conn, stream, data, fin, hostToken) => {
				// The stream releases itself from the map once BOTH halves are
				// done (see WasmStream._maybeRelease); deleting on fin here would
				// drop a later STOP_SENDING for a still-open bidi send half.
				if (!hostToken) {
					this._reportResourceError(
						new Error("E_INTERNAL: stream payload missing host reservation"),
					);
					return;
				}
				const reservation = this._adoptHostReservation(
					_conn,
					stream,
					hostToken,
					data.length,
					fin,
				);
				if (!reservation) {
					// Adoption failed (budget exhausted; _adoptHostReservation already
					// released the host token, exactly once). Fail closed like the
					// datagram path: dropping these bytes while leaving the stream
					// readable would be silent data corruption if JS/Rust accounting
					// ever drift.
					this.streams.get(stream)?._failInboundPressure();
					return;
				}
				const target = this.streams.get(stream);
				if (target) target._pushData(data, fin, reservation);
				else reservation?.release();
			},
			onStreamReset: (_conn, stream, code) => {
				this.streams.get(stream)?._pushReset(code);
			},
			onStreamStopped: (_conn, stream, code) => {
				// Send half rejected by the peer; reads (if bidi) continue.
				this.streams.get(stream)?._pushStopped(code);
			},
		};
		this.endpoint = makeEndpoint(events);
		// A throwing user callback is contained by the pump and surfaced here
		// instead of crashing the UDP data handler / stalling the endpoint.
		this.endpoint.onError = (err) => {
			if (this.onCallbackError) this.onCallbackError(err);
			else console.error("wasm transport: event callback threw:", err);
		};
	}

	/** Optional hook for exceptions thrown by user event callbacks. */
	onCallbackError: ((err: unknown) => void) | null = null;

	/** @internal Adopt, without copying, a Rust reservation transferred to JS. */
	_adoptHostReservation(
		conn: number,
		stream: number | undefined,
		token: number,
		bytes: number,
		fin = false,
		sessionId?: bigint,
	): WasmPayloadReservation | undefined {
		const accountedBytes = fin && bytes === 0 ? 0 : Math.max(1, bytes);
		const owner =
			sessionId ??
			(stream === undefined
				? undefined
				: this.streamSessionIds.get(stream)?.sessionId);
		if (owner === undefined) {
			// The engine charged these bytes to a session; without knowing which,
			// the mirror cannot account them, so fail closed.
			this.endpoint.releaseHostReservation(token);
			this._reportResourceError(
				new Error("E_INTERNAL: payload reservation without a session"),
			);
			return undefined;
		}
		const ownerKey = sessionKey(conn, owner);
		const nextGlobal = this.hostQueuedBytesGlobal + accountedBytes;
		const nextSession =
			(this.hostQueuedBytesPerSession.get(ownerKey) ?? 0) + accountedBytes;
		const nextStream =
			stream === undefined
				? 0
				: (this.hostQueuedBytesPerStream.get(stream) ?? 0) + accountedBytes;
		let error = "";
		if (nextGlobal > this.options.limits.maxQueuedBytesGlobal) {
			error = "E_QUEUE_FULL: maxQueuedBytesGlobal reached";
		} else if (nextSession > this.options.limits.maxQueuedBytesPerSession) {
			error = "E_QUEUE_FULL: maxQueuedBytesPerSession reached";
		} else if (
			stream !== undefined &&
			nextStream > this.options.limits.maxQueuedBytesPerStream
		) {
			error = "E_QUEUE_FULL: maxQueuedBytesPerStream reached";
		}
		if (error) {
			this.endpoint.releaseHostReservation(token);
			this._reportResourceError(new Error(error));
			return undefined;
		}

		const reservation = new ManagerHostReservation(
			this,
			conn,
			stream,
			token,
			accountedBytes,
			owner,
		);
		this.hostReservations.add(reservation);
		this.hostQueuedBytesGlobal = nextGlobal;
		this.hostQueuedBytesPerSession.set(ownerKey, nextSession);
		if (stream !== undefined)
			this.hostQueuedBytesPerStream.set(stream, nextStream);
		return reservation;
	}

	/** @internal Release the one Rust token and all mirrored host counters. */
	_releaseHostReservation(reservation: ManagerHostReservation): boolean {
		if (!this.hostReservations.delete(reservation)) return false;
		this.hostQueuedBytesGlobal = Math.max(
			0,
			this.hostQueuedBytesGlobal - reservation.bytes,
		);
		this._decrementHostBytes(
			this.hostQueuedBytesPerSession,
			sessionKey(reservation.conn, reservation.sessionId),
			reservation.bytes,
		);
		if (reservation.stream !== undefined) {
			this._decrementHostBytes(
				this.hostQueuedBytesPerStream,
				reservation.stream,
				reservation.bytes,
			);
		}
		const released = this.endpoint.releaseHostReservation(reservation.token);
		this._wakeDatagramWaiters();
		return released;
	}

	/** @internal Surface a stable host-side governor failure. */
	_reportResourceError(error: unknown): void {
		this.hostResourceError =
			error instanceof Error ? error.message : String(error);
		this.onCallbackError?.(error);
	}

	/** Return and clear the latest stable host-governor diagnostic. */
	takeResourceError(): string {
		const error = this.hostResourceError;
		this.hostResourceError = "";
		return error;
	}

	/** @internal Emit a `limit`/`rate_limit` log event for E_LIMIT_EXCEEDED/E_RATE_LIMITED errors. */
	private _logIfLimitOrRateLimited(
		context: string,
		error: WebTransportError,
	): void {
		if (error.code === E_RATE_LIMITED) {
			this.emitLog("rate_limited", { context, detail: error.message });
		} else if (error.code === E_LIMIT_EXCEEDED) {
			this.emitLog("limit_exceeded", { context, detail: error.message });
		}
	}

	/** @internal Translate a failed Rust datagram send into a stable public error. */
	_datagramSendError(
		conn: number,
		sessionId: bigint,
		detail: string,
	): WebTransportError {
		const error = wasmOperationError(
			detail,
			this.sessions.has(sessionKey(conn, sessionId))
				? E_QUEUE_FULL
				: E_SESSION_CLOSED,
			"datagram send failed because the queue or session is unavailable",
		);
		this._logIfLimitOrRateLimited("sendDatagram", error);
		return error;
	}

	/** @internal Resolve the live negotiated/path cap without exceeding config. */
	_effectiveMaxDatagramSize(
		conn: number,
		sessionId: bigint,
		configured: number,
	): number {
		const effective = this.endpoint.maxDatagramSize(conn, sessionId);
		return Number.isSafeInteger(effective) && effective >= 0
			? Math.min(configured, effective)
			: configured;
	}

	/** @internal Translate a failed Rust stream write into a stable public error. */
	_streamWriteError(conn: number, sessionId?: bigint): WebTransportError {
		const open =
			sessionId === undefined
				? [...this.sessions.values()].some((s) => s.conn === conn)
				: this.sessions.has(sessionKey(conn, sessionId));
		const error = wasmOperationError(
			this.endpoint.takeStreamWriteError(),
			open ? E_STREAM_RESET : E_SESSION_CLOSED,
			"stream write failed because the stream or session is closed",
		);
		this._logIfLimitOrRateLimited("streamWrite", error);
		return error;
	}

	/** Current combined Rust-to-host retained-payload accounting. */
	resourceSnapshot(): {
		hostReservationsActive: number;
		hostQueuedBytesGlobal: number;
		rustQueuedBytesGlobal: number;
		rustHostTokensActive: number;
	} {
		return this.closeResourceSnapshot ?? this._currentResourceSnapshot();
	}

	private _currentResourceSnapshot() {
		let rust: { queuedBytesGlobal?: number; hostTokensActive?: number } = {};
		try {
			rust = JSON.parse(this.endpoint.governorSnapshot());
		} catch {
			// A malformed diagnostic snapshot must not break teardown.
		}
		return {
			hostReservationsActive: this.hostReservations.size,
			hostQueuedBytesGlobal: this.hostQueuedBytesGlobal,
			rustQueuedBytesGlobal: rust.queuedBytesGlobal ?? 0,
			rustHostTokensActive: rust.hostTokensActive ?? 0,
		};
	}

	private _decrementHostBytes<K>(
		map: Map<K, number>,
		key: K,
		bytes: number,
	): void {
		const next = (map.get(key) ?? 0) - bytes;
		if (next <= 0) map.delete(key);
		else map.set(key, next);
	}

	static create(
		wasm: WasmModule,
		udp: UdpTransport,
		isServer: boolean,
		addr: string,
		peerAddr: string,
		onSession: ((session: WasmSession) => void) | null,
		options: WasmNormalizedEndpointOptions,
		certHashesBase64?: string,
		ticketStore: TicketStoreHost | null = null,
		caPem?: string,
	): WasmTransportManager {
		const constructorOptions: WasmEndpointConstructorOptions = options;
		return new WasmTransportManager(
			isServer,
			onSession,
			options,
			(events) =>
				!isServer && caPem
					? WasmEndpoint.createCaVerifiedClient(
							wasm,
							udp,
							addr,
							peerAddr,
							caPem,
							constructorOptions,
							events,
						)
					: !isServer && certHashesBase64
						? WasmEndpoint.createPinnedClient(
								wasm,
								udp,
								addr,
								peerAddr,
								certHashesBase64,
								constructorOptions,
								events,
							)
						: WasmEndpoint.create(
								wasm,
								udp,
								isServer,
								addr,
								peerAddr,
								constructorOptions,
								events,
							),
			ticketStore,
		);
	}

	/** Wrap an endpoint already created wasm-side (e.g. via wt_new_server). */
	static adopt(
		wasm: WasmModule,
		udp: UdpTransport,
		eid: number,
		onSession: (session: WasmSession) => void,
		options: WasmNormalizedEndpointOptions,
	): WasmTransportManager {
		return new WasmTransportManager(true, onSession, options, (events) =>
			WasmEndpoint.adopt(wasm, udp, eid, events),
		);
	}

	private ensureSession(conn: number, sessionId: bigint): WasmSession {
		const key = sessionKey(conn, sessionId);
		let s = this.sessions.get(key);
		if (!s) {
			s = new WasmSession(
				this,
				conn,
				sessionId,
				this.options.limits.maxDatagramSize,
			);
			this.sessions.set(key, s);
		}
		return s;
	}

	/** Open an additional WT session on an existing QUIC connection (client). */
	async openSession(conn: number): Promise<WasmSession> {
		const sid = this.endpoint.openSession(conn);
		if (sid == null) {
			const detail = this.endpoint.takeLastError();
			this.emitLog("handshake_failed", { conn, stage: "openSession", detail });
			throw wasmOperationError(detail, E_LIMIT_EXCEEDED, "openSession failed");
		}
		// Wait until SessionEstablished demux creates/marks the session.
		const key = sessionKey(conn, sid);
		this.failedPendingOpens.delete(key);
		const deadline = Date.now() + this.options.limits.handshakeTimeoutMs;
		while (Date.now() < deadline) {
			this.endpoint.pump();
			const failedDetail = this.failedPendingOpens.get(key);
			if (failedDetail !== undefined) {
				this.failedPendingOpens.delete(key);
				const detail = failedDetail || this.endpoint.takeLastError();
				this.emitLog("handshake_failed", {
					conn,
					stage: "openSessionConnect",
					detail,
				});
				throw wasmOperationError(
					detail,
					E_SESSION_CLOSED,
					"openSession CONNECT failed",
				);
			}
			const s = this.sessions.get(key);
			if (s?.ready) {
				await s.ready;
				return s;
			}
			await new Promise((r) => setTimeout(r, 1));
		}
		// Abort stranded Rust pending CONNECT so buffers/streams do not leak.
		try {
			this.endpoint.closeSession(conn, sid, 0, "openSession timeout");
		} catch {
			/* best-effort */
		}
		this.failedPendingOpens.delete(key);
		this.emitLog("handshake_failed", {
			conn,
			stage: "openSessionTimeout",
		});
		throw new WebTransportError(
			E_HANDSHAKE_TIMEOUT,
			"openSession timed out waiting for CONNECT 200",
		);
	}

	/** @internal */
	openStream(session: WasmSession, bidi: boolean, retry = false): WasmStream {
		const handle = this.endpoint.openStream(
			session.conn,
			session.sessionId,
			bidi,
			retry,
		);
		if (handle < 0) {
			const detail = this.endpoint.takeLastError();
			throw wasmOperationError(
				detail,
				E_SESSION_CLOSED,
				"openStream failed because the session is unavailable",
			);
		}
		const ws = new WasmStream(this, session.conn, handle, bidi, false, session);
		this.streams.set(handle, ws);
		this.streamSessionIds.set(handle, {
			conn: session.conn,
			sessionId: session.sessionId,
		});
		return ws;
	}

	/** @internal Remove a stream whose both halves are complete. */
	_releaseStream(handle: number): void {
		this.streams.delete(handle);
		this.streamSessionIds.delete(handle);
	}

	/** @internal Aggregate one session's outbound datagram send for {@link metricsSnapshot}. */
	_recordDatagramOut(): void {
		this.datagramsOut += 1;
		// Native releases a send's transient reservation and wakes every
		// waiter; the first of each session's waiters tries again.
		this._wakeDatagramWaiters();
	}

	/** @internal Whether `session` has a server send parked. */
	_hasDatagramWaiters(session: WasmSession): boolean {
		return this.datagramWaiterCount.has(session);
	}

	/**
	 * @internal Park a server send until the byte budget fits it, like native:
	 * it counts one wait, is retried whenever budget is released, a datagram
	 * is sent or the send ahead of it leaves, and rejects with
	 * E_BACKPRESSURE_TIMEOUT once `backpressureTimeoutMs` passes. A session's
	 * parked sends go out in call order: only the first one still waiting is
	 * tried. Nothing is reserved while parked; the waiter holds its own copy of
	 * the payload, and the parked payload bytes of one session stay within
	 * `maxQueuedBytesPerSession`: a send past that fails with E_QUEUE_FULL at
	 * once and counts no wait.
	 */
	_awaitDatagramBudget(session: WasmSession, data: Uint8Array): Promise<void> {
		const waiting =
			(this.datagramBytesWaiting.get(session) ?? 0) + data.byteLength;
		if (waiting > this.options.limits.maxQueuedBytesPerSession) {
			return Promise.reject(new WebTransportError(E_QUEUE_FULL, E_QUEUE_FULL));
		}
		this.datagramBytesWaiting.set(session, waiting);
		this.datagramWaiterCount.set(
			session,
			(this.datagramWaiterCount.get(session) ?? 0) + 1,
		);
		this.backpressureWaitCount += 1;
		return new Promise<void>((resolve, reject) => {
			const waiter: DatagramWaiter = {
				session,
				data,
				resolve,
				reject,
				timer: undefined,
			};
			waiter.timer = setTimeout(() => {
				this._unparkDatagramWaiter(waiter);
				// The send behind it may fit where this one did not.
				this._wakeDatagramWaiters();
				this.backpressureTimeoutCount += 1;
				reject(
					new WebTransportError(E_BACKPRESSURE_TIMEOUT, E_BACKPRESSURE_TIMEOUT),
				);
			}, this.options.limits.backpressureTimeoutMs);
			this.datagramWaiters.add(waiter);
		});
	}

	private _unparkDatagramWaiter(waiter: DatagramWaiter): void {
		this.datagramWaiters.delete(waiter);
		clearTimeout(waiter.timer);
		const waiting =
			(this.datagramBytesWaiting.get(waiter.session) ?? 0) -
			waiter.data.byteLength;
		if (waiting > 0) this.datagramBytesWaiting.set(waiter.session, waiting);
		else this.datagramBytesWaiting.delete(waiter.session);
		const count = (this.datagramWaiterCount.get(waiter.session) ?? 0) - 1;
		if (count > 0) this.datagramWaiterCount.set(waiter.session, count);
		else this.datagramWaiterCount.delete(waiter.session);
	}

	/** @internal Reject the parked sends of `session` (every session when omitted). */
	_rejectDatagramWaiters(session?: WasmSession): void {
		for (const waiter of this.datagramWaiters) {
			if (session && waiter.session !== session) continue;
			this._unparkDatagramWaiter(waiter);
			waiter.reject(new WebTransportError(E_SESSION_CLOSED, E_SESSION_CLOSED));
		}
	}

	private _wakeDatagramWaiters(): void {
		if (this.datagramWaiters.size === 0 || this.datagramRetryScheduled) return;
		this.datagramRetryScheduled = true;
		queueMicrotask(() => {
			this.datagramRetryScheduled = false;
			this._retryDatagramWaiters();
		});
	}

	private _retryDatagramWaiters(): void {
		// Insertion order is call order; a session's first send that still does
		// not fit holds the ones behind it.
		const blocked = new Set<WasmSession>();
		for (const waiter of this.datagramWaiters) {
			if (blocked.has(waiter.session)) continue;
			let sent: boolean;
			try {
				sent = waiter.session._trySendDatagram(waiter.data);
			} catch (error) {
				this._unparkDatagramWaiter(waiter);
				waiter.reject(error as Error);
				continue;
			}
			if (!sent) {
				blocked.add(waiter.session);
				continue;
			}
			this._unparkDatagramWaiter(waiter);
			waiter.resolve();
		}
	}
	/** @internal Aggregate one session's inbound datagram delivery for {@link metricsSnapshot}. */
	_recordDatagramIn(): void {
		this.datagramsIn += 1;
	}
	/** @internal Aggregate one session's dropped inbound datagram for {@link metricsSnapshot}. */
	_recordDatagramDropped(): void {
		this.datagramsDropped += 1;
	}

	/** @internal Count live (not yet released) streams belonging to one session. */
	_activeStreamCount(conn: number, sessionId: bigint): number {
		let count = 0;
		for (const [handle, owner] of this.streamSessionIds) {
			if (owner.conn !== conn || owner.sessionId !== sessionId) continue;
			if (this.streams.has(handle)) count += 1;
		}
		return count;
	}

	connectClient(authority: string): WasmSession {
		const conn = this.endpoint.connect(authority);
		if (conn <= 0) {
			// wt_connect returns a non-positive sentinel for a closed endpoint,
			// server endpoint, or rejected params. No
			// Rust connection exists, so `ready` would hang. Fail it eagerly.
			const detail = this.endpoint.takeLastError();
			this.emitLog("handshake_failed", { stage: "connectClient", detail });
			throw wasmOperationError(
				detail,
				E_SESSION_CLOSED,
				"wasm connect failed because the endpoint rejected the connection",
			);
		}
		this.liveClientConns.add(conn);
		return this.ensureSession(conn, PENDING_SESSION_ID);
	}

	/** True once {@link close} has started; a closed manager is never reused. */
	get isClosed(): boolean {
		return this.closeStarted;
	}

	/** Sessions currently tracked (pending or established) on this endpoint. */
	get activeSessionCount(): number {
		return this.sessions.size;
	}

	/** @internal Run `listener` once when {@link close} starts. */
	onClosed(listener: () => void): void {
		if (this.closeStarted) listener();
		else this.closeListeners.add(listener);
	}

	/**
	 * @internal Close this client manager (and release the transport it owns)
	 * as soon as it has no QUIC connection left. For managers that are not
	 * pooled: the engine ends a connection one handshake timeout after its last
	 * session, so a script that only closes its session can exit.
	 */
	_releaseWhenIdle(): void {
		this.releaseWhenIdle = true;
	}

	/**
	 * Hydrate opaque client tickets from {@link ticketStore} before connect.
	 * No-op when no host is configured or the key is empty.
	 */
	async hydrateTicketsFromHost(authority: string): Promise<boolean> {
		this.lastAuthority = authority;
		if (!this.ticketStore || !this.options.enable0Rtt) return false;
		// A failing or stalled host must not fail or hang the connect: it
		// degrades to a full handshake and is reported. The bound is the
		// handshake budget, because the handshake timer starts after this.
		let blob: Uint8Array | null;
		try {
			blob = await withTicketStoreBound(
				this.ticketStore.take(authority),
				this.options.limits.handshakeTimeoutMs,
				"ticketStore.take",
			);
		} catch (error) {
			this.emitLog("ticket_hydrate_failed", { authority });
			this._reportResourceError(error);
			return false;
		}
		if (!blob || blob.length === 0) return false;
		return this.endpoint.importClientTicket(authority, blob);
	}

	/** Remember authority for auto ticket dump on close. */
	rememberAuthority(authority: string): void {
		this.lastAuthority = authority;
	}

	/**
	 * Dump client tickets minted on this endpoint into {@link ticketStore}.
	 * Called automatically on {@link close} when a store is configured; also
	 * available for explicit dump after NST.
	 */
	async dumpTicketsToHost(authority: string): Promise<boolean> {
		if (!this.ticketStore || !this.options.enable0Rtt) return false;
		const blob = this.endpoint.dumpClientTicket(authority);
		if (!blob || blob.length === 0) return false;
		await withTicketStoreBound(
			this.ticketStore.put(authority, blob),
			this.options.limits.handshakeTimeoutMs,
			"ticketStore.put",
		);
		return true;
	}

	/** Native-shaped metrics snapshot: governor, TLS resolver and JS counters. */
	metricsSnapshot(): MetricsSnapshot {
		const rust = parseCounterSnapshot(() => this.endpoint.governorSnapshot());
		const tls = parseCounterSnapshot(() => this.endpoint.tlsSnapshot());
		return {
			nowMs: Date.now(),
			sessionsActive: this.sessions.size,
			// No tasks on wasm: aliases the shared type requires (docs/METRICS.md).
			sessionTasksActive: this.sessions.size,
			streamTasksActive: this.streams.size,
			handshakesInFlight: rust.handshakesInFlight ?? 0,
			streamsActive: this.streams.size,
			datagramsIn: this.datagramsIn,
			datagramsOut: this.datagramsOut,
			// The endpoint drops over-rate and over-budget datagrams before
			// they reach the host, so they are counted there (manager-level,
			// not per session), not in this.datagramsDropped.
			datagramsDropped:
				this.datagramsDropped +
				(rust.rateLimitedDatagramIngressCount ?? 0) +
				(rust.datagramsDroppedCount ?? 0),
			datagramsDroppedTooLarge: rust.datagramsDroppedTooLargeCount ?? 0,
			queuedBytesGlobal: this.hostQueuedBytesGlobal,
			backpressureWaitCount: this.backpressureWaitCount,
			backpressureTimeoutCount: this.backpressureTimeoutCount,
			// Every rate-limit refusal lands in exactly one dimension counter
			// (the by-prefix count is a subset of them, not a fourth kind).
			rateLimitedCount:
				(rust.rateLimitedHandshakeCount ?? 0) +
				(rust.rateLimitedStreamOpenCount ?? 0) +
				(rust.rateLimitedDatagramIngressCount ?? 0),
			limitExceededCount: rust.limitExceededCount ?? 0,
			sniCertSelections: tls.sniCertSelections ?? 0,
			defaultCertSelections: tls.defaultCertSelections ?? 0,
			unknownSniRejectedCount: tls.unknownSniRejectedCount ?? 0,
		};
	}

	/** Optional ops logging (Phase 7). */
	setLog(
		log: ((event: { type: string; [k: string]: unknown }) => void) | null,
		debug = false,
	): void {
		this.logFn = log;
		this.debugLog = debug;
	}

	/** @internal Structured ops logging (Phase 7); also called from {@link WasmSession}. */
	emitLog(type: string, fields: Record<string, unknown> = {}): void {
		if (!this.logFn) return;
		// Only raw PEM material is sensitive here — derived hashes like
		// `defaultCertHashBase64` are already handed to clients for pinning,
		// so a naive "cert"/"key" substring match would over-redact them.
		const event = this.debugLog
			? { type, ...fields }
			: {
					type,
					...Object.fromEntries(
						Object.entries(fields).filter(([k]) => !/pem$/i.test(k)),
					),
				};
		try {
			this.logFn(event);
		} catch {
			/* ignore logger failures */
		}
	}

	/** @internal Signal WT_DRAIN_SESSION for one established session. */
	drainSession(session: WasmSession): boolean {
		if (session.sessionId === PENDING_SESSION_ID) return false;
		return this.endpoint.drainSession(session.conn, session.sessionId);
	}

	/**
	 * @internal Close one session over its CONNECT stream; the QUIC connection
	 * survives for any sibling sessions.
	 */
	closeSession(session: WasmSession, info?: WtCloseInfo): void {
		if (session.sessionId === PENDING_SESSION_ID) {
			this.endpoint.closeConn(
				session.conn,
				info?.code ?? 0,
				info?.reason ?? "",
			);
			return;
		}
		this.endpoint.closeSession(
			session.conn,
			session.sessionId,
			info?.code ?? 0,
			info?.reason ?? "",
		);
	}

	private _releaseConnectionHostReservations(conn: number): void {
		for (const reservation of [...this.hostReservations]) {
			if (reservation.conn === conn) reservation.release();
		}
	}

	/**
	 * Release the retained inbound bytes charged to one closing session; its
	 * siblings on the same connection keep theirs.
	 */
	private _releaseSessionHostReservations(
		conn: number,
		sessionId: bigint,
	): void {
		for (const reservation of [...this.hostReservations]) {
			if (this._reservationBelongsTo(reservation, conn, sessionId)) {
				reservation.release();
			}
		}
	}

	/** Whether one retained payload is charged to the given session. */
	private _reservationBelongsTo(
		reservation: ManagerHostReservation,
		conn: number,
		sessionId: bigint,
	): boolean {
		return reservation.conn === conn && reservation.sessionId === sessionId;
	}

	/**
	 * @internal Bytes currently retained by one session's inbound queues. This
	 * is the same reservation accounting the governor enforces limits against,
	 * so queue depth never drifts from what actually holds memory.
	 */
	_sessionQueuedBytes(conn: number, sessionId: bigint): number {
		let total = 0;
		for (const reservation of this.hostReservations) {
			if (this._reservationBelongsTo(reservation, conn, sessionId)) {
				total += reservation.bytes;
			}
		}
		return total;
	}

	/** Take ownership of a transport so {@link close} releases its socket. */
	ownTransport(udp: UdpTransport): void {
		this.ownedTransport = udp;
	}

	/**
	 * Persist any 0-RTT ticket for the last authority. Runs first in
	 * {@link close} because `dumpClientTicket` reads wasm state that
	 * `finishClose` frees; only the host `put` is asynchronous.
	 *
	 * The returned promise always carries a handler, so a caller that ignores
	 * it cannot raise an unhandled rejection, and it still rejects for a caller
	 * that awaits {@link close}.
	 */
	private _persistTicketsOnClose(): Promise<void> {
		const authority = this.lastAuthority;
		if (!authority || !this.ticketStore || !this.options.enable0Rtt) {
			return Promise.resolve();
		}
		const persisted = this.dumpTicketsToHost(authority).then(() => undefined);
		persisted.catch((error) => {
			this.emitLog("ticket_persist_failed", { authority });
			this._reportResourceError(error);
		});
		return persisted;
	}

	/**
	 * Shut down the endpoint: CONNECTION_CLOSE every session, drop wasm state,
	 * and close an owned transport so its UDP socket/port is released.
	 *
	 * Teardown itself is synchronous and INFALLIBLE by contract: it must never
	 * throw. A step that throws would mask the caller's original error (e.g.
	 * the connect failure that triggered this close) and skip the steps after
	 * it — every phase is isolated and reported instead of propagated.
	 *
	 * The returned promise settles once 0-RTT ticket persistence has finished,
	 * so `await manager.close()` guarantees a durable ticket store. It rejects
	 * when persistence failed; the failure is also reported through
	 * {@link onCallbackError}/{@link takeResourceError} for callers that do not
	 * await. The W3C `WebTransport.close()` facade is unaffected — it closes a
	 * session, not the manager, and stays synchronous and void.
	 */
	close(): Promise<void> {
		this.closeStarted = true;
		const authority = this.lastAuthority;
		const persisted = this._persistTicketsOnClose();
		this.emitLog("endpoint_close", { authority });
		const guard = (step: () => void) => {
			try {
				step();
			} catch (error) {
				try {
					this._reportResourceError(error);
				} catch {
					// onCallbackError hook threw while reporting — nothing left
					// to report to; teardown continues regardless.
				}
			}
		};
		guard(() => this.endpoint.beginClose());
		for (const session of this.sessions.values()) {
			guard(() => session._markClosed({ code: 0, reason: "endpoint closed" }));
		}
		guard(() => this._rejectDatagramWaiters());
		for (const stream of this.streams.values()) {
			guard(() => stream._dropRetained());
		}
		for (const reservation of [...this.hostReservations]) {
			guard(() => reservation.release());
		}
		this.sessions.clear();
		this.streams.clear();
		this.streamSessionIds.clear();
		this.failedPendingOpens.clear();
		// First close wins: a second close() runs after finishClose() freed the
		// endpoint, so governorSnapshot() would report zeros and clobber the
		// diagnostic captured at real teardown time.
		guard(() => {
			this.closeResourceSnapshot ??= this._currentResourceSnapshot();
		});
		guard(() => this.endpoint.finishClose());
		guard(() => this.ownedTransport?.close?.());
		this.ownedTransport = null;
		const listeners = [...this.closeListeners];
		this.closeListeners.clear();
		for (const listener of listeners) guard(listener);
		return persisted;
	}

	/**
	 * Live TLS update (Phase 6). Requires wasm bridge `wt_update_tls`.
	 * Accepts JSON matching native rotate_tls_config shape when supported.
	 */
	async updateTls(tls: {
		certPem?: string;
		keyPem?: string;
		/** Whole-map replacement. Applied before `sniRemove`/`sniUpsert`. */
		sni?: Array<{ serverName: string; certPem: string; keyPem: string }>;
		/** Incremental insert-or-replace; leaves other entries alone. */
		sniUpsert?: Array<{
			serverName: string;
			certPem: string;
			keyPem: string;
		}>;
		/** Incremental removal by server name (case-insensitive). */
		sniRemove?: string[];
		unknownSniPolicy?: "reject" | "default";
	}): Promise<void> {
		const fn = (
			this.endpoint as unknown as {
				updateTls?: (json: string) => string;
			}
		).updateTls;
		if (typeof fn !== "function") {
			throw new WebTransportError(
				E_UNSUPPORTED_ARGUMENT as ErrorCode,
				"E_UNSUPPORTED_ARGUMENT: wt_update_tls not available in this wasm build",
			);
		}
		const result = JSON.parse(fn.call(this.endpoint, JSON.stringify(tls))) as {
			error?: string;
			defaultCertHashBase64?: string;
		};
		if (result.error) {
			this.emitLog("tls_update_failed", { error: result.error });
			throw new WebTransportError(
				wasmTlsRefusalCode(result.error) ?? E_TLS,
				result.error,
			);
		}
		// A rotated default cert changes the hash pin clients trust; surface it
		// via the structured log so operators can redistribute it out-of-band.
		this.emitLog("tls_update", {
			sniCount: tls.sni?.length ?? 0,
			sniUpserted: tls.sniUpsert?.length ?? 0,
			sniRemoved: tls.sniRemove?.length ?? 0,
			unknownSniPolicy: tls.unknownSniPolicy ?? "reject",
			defaultCertHashBase64: result.defaultCertHashBase64,
		});
	}

	tlsSnapshot(): {
		unknownSniPolicy: "reject" | "default";
		defaultCertPresent: boolean;
		sniServerNames: string[];
		defaultCertHashBase64?: string;
	} {
		const fn = (
			this.endpoint as unknown as {
				tlsSnapshot?: () => string;
			}
		).tlsSnapshot;
		if (typeof fn !== "function") {
			return {
				unknownSniPolicy: "reject",
				defaultCertPresent: true,
				sniServerNames: [],
			};
		}
		try {
			return JSON.parse(fn.call(this.endpoint)) as {
				unknownSniPolicy: "reject" | "default";
				defaultCertPresent: boolean;
				sniServerNames: string[];
				defaultCertHashBase64?: string;
			};
		} catch {
			return {
				unknownSniPolicy: "reject",
				defaultCertPresent: true,
				sniServerNames: [],
			};
		}
	}
}

/** Options for {@link connectWasm} / {@link connectWasmUnified}. */
export interface WasmConnectOptions {
	/**
	 * Comma-separated base64 SHA-256 cert hashes to pin (the `hashBase64` from
	 * `serveOverUdp`/`wt_generate_cert`) — the browser's
	 * `serverCertificateHashes` trust model. STRONGLY recommended: without it
	 * the client accepts ANY server certificate.
	 */
	certHashBase64?: string;
	/**
	 * PEM bundle of CA roots to verify the server's chain against, as an
	 * alternative to `certHashBase64` pinning. Mutually exclusive with it, and
	 * the only roots trusted — wasm has no system trust store.
	 */
	caPem?: string;
	limits?: WasmLimitsOptions;
	wtMaxSessions?: number;
	/** Opt-in QUIC TLS 1.3 early data (default false). */
	enable0Rtt?: boolean;
	/**
	 * Share the process-local 0-RTT ticket store across Wasm endpoints in this
	 * process (default false / per-endpoint). Same semantics as
	 * {@link WasmEndpointOptions.shareProcess0RttTicketStore}.
	 */
	shareProcess0RttTicketStore?: boolean;
	/**
	 * Opt-in dynamic QPACK table capacity (bytes). Default 0 (literal-only).
	 * Prefer {@link enableDynamicQpack} for the 4096/16 preset.
	 */
	qpackMaxTableCapacity?: number;
	/** SETTINGS_QPACK_BLOCKED_STREAMS; default 0, or 16 when capacity > 0 and omitted. */
	qpackBlockedStreams?: number;
	/** Alias for `{ qpackMaxTableCapacity: 4096, qpackBlockedStreams: 16 }`. */
	enableDynamicQpack?: boolean;
	/**
	 * Optional JS host for 0-RTT ticket hydrate/dump across fresh endpoints.
	 * Process-local opaque vault blobs only; durable IndexedDB is out of scope.
	 */
	ticketStore?: TicketStoreHost;
	/**
	 * W3C connect-time options, validated with the same checks as the native
	 * URL constructor and applied to this connection: `allowPooling` and
	 * `requireUnreliable` select the pooled endpoint, `congestionControl`
	 * configures it.
	 */
	allowPooling?: boolean;
	requireUnreliable?: boolean;
	congestionControl?: WebTransportCongestionControl;
	/**
	 * W3C form of {@link certHashBase64}: the SHA-256 digests to pin, as
	 * `serverCertificateHashes(cert)` returns them. Mutually exclusive with
	 * `certHashBase64` and `caPem`, and with `allowPooling`
	 * (`NotSupportedError`, as in W3C).
	 */
	serverCertificateHashes?: W3CClientOptionSurface["serverCertificateHashes"];
	/** Options of the facade that wraps the session (`connectWasmUnified`). */
	strictW3CErrors?: boolean;
	datagramsReadableType?: "bytes" | "default";
}

const WASM_CONNECT_OPTION_KEYS = optionKeys<WasmConnectOptions>()([
	"certHashBase64",
	"caPem",
	"limits",
	"wtMaxSessions",
	"enable0Rtt",
	"shareProcess0RttTicketStore",
	"qpackMaxTableCapacity",
	"qpackBlockedStreams",
	"enableDynamicQpack",
	"ticketStore",
	"allowPooling",
	"requireUnreliable",
	"congestionControl",
	"serverCertificateHashes",
	"strictW3CErrors",
	"datagramsReadableType",
]);

function bytesToBase64(bytes: Uint8Array): string {
	let binary = "";
	for (const byte of bytes) binary += String.fromCharCode(byte);
	return btoa(binary);
}

/**
 * Every check {@link connectWasm} makes before it dials, synchronously: the
 * endpoint options, the W3C connect-time options (with the native URL
 * constructor's messages and browser names), and the trust options. Returns
 * the normalized endpoint options and the pin to apply.
 *
 * @internal
 */
export function validateWasmConnectOptions(opts: WasmConnectOptions): {
	normalized: WasmNormalizedEndpointOptions;
	certHashBase64: string | undefined;
} {
	const normalized = normalizeEndpointOptions(opts, WASM_CONNECT_OPTION_KEYS);
	assertBooleanOption(opts.strictW3CErrors, "strictW3CErrors");
	const strict = opts.strictW3CErrors;
	validateW3CClientOptions(
		{
			allowPooling: opts.allowPooling,
			requireUnreliable: opts.requireUnreliable,
			congestionControl: opts.congestionControl,
			datagramsReadableType: opts.datagramsReadableType,
			serverCertificateHashes: opts.serverCertificateHashes,
		},
		strict,
	);
	let certHashBase64 = opts.certHashBase64;
	if (opts.serverCertificateHashes !== undefined) {
		assertKnownEntryKeys(
			opts.serverCertificateHashes,
			SERVER_CERTIFICATE_HASH_KEYS,
			"serverCertificateHashes",
			strict,
		);
		validateServerCertificateHashEntries(opts.serverCertificateHashes, strict);
		if (opts.certHashBase64 !== undefined || opts.caPem !== undefined) {
			throw createW3CMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: serverCertificateHashes and ${opts.certHashBase64 !== undefined ? "certHashBase64" : "caPem"} are mutually exclusive`,
				strict,
			);
		}
		certHashBase64 = opts.serverCertificateHashes
			.map((entry) => bytesToBase64(toUint8Array(entry.value)))
			.join(",");
	}
	const allowPooling = opts.allowPooling === true;
	if (allowPooling && certHashBase64) {
		throw new WebTransportError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: serverCertificateHashes cannot be used with allowPooling=true",
		);
	}
	if (allowPooling && normalized.enable0Rtt === true) {
		throw new WebTransportError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: enable0Rtt cannot be used with allowPooling=true",
		);
	}
	if (certHashBase64 && opts.caPem) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: certHashBase64 and caPem are mutually exclusive",
		);
	}
	return { normalized, certHashBase64 };
}

/**
 * Grace beyond the configured handshake deadline before the host gives up on
 * its own. The wasm endpoint enforces the real deadline and reports the precise
 * failure; this fallback only covers a stalled pump, where `ready` would
 * otherwise stay pending forever.
 */
const HANDSHAKE_STALL_GRACE_MS = 500;

/**
 * Await the client handshake, applying the strict W3C name to whatever the
 * backend reports. Connect failures reach the caller before any facade wraps
 * the session, so this is where a strict wasm client gets browser-style names.
 */
async function awaitClientReady(
	session: WasmSession,
	mgr: WasmTransportManager,
	strictW3CErrors?: boolean,
): Promise<void> {
	const timeoutMs =
		mgr.options.limits.handshakeTimeoutMs + HANDSHAKE_STALL_GRACE_MS;
	let timer: ReturnType<typeof setTimeout> | undefined;
	let stalled = false;
	try {
		await Promise.race([
			session.ready,
			new Promise<never>((_, reject) => {
				timer = setTimeout(() => {
					stalled = true;
					reject(
						createW3CMappedError(
							E_HANDSHAKE_TIMEOUT,
							`E_HANDSHAKE_TIMEOUT: connect stalled with no endpoint progress after ${timeoutMs}ms`,
							strictW3CErrors,
						),
					);
				}, timeoutMs);
			}),
		]);
	} catch (error) {
		if (stalled) {
			// This connection has its own conn id even on a pooled manager, so
			// closing it strands no sibling session. The abandoned `ready` is
			// observed here so its later rejection cannot go unhandled.
			session.ready.catch(() => {});
			session.close();
		}
		throw withW3CBrowserName(error, strictW3CErrors);
	} finally {
		if (timer) clearTimeout(timer);
	}
}

/**
 * Client: connect to a WebTransport server over the given UDP transport.
 *
 * Ownership: once the options have been validated, `udp` belongs to the
 * library. The manager returned for a new endpoint closes it when the manager
 * closes; on a pool hit (`allowPooling`) the pooled manager keeps using the
 * transport it was created with and the unused `udp` passed here is closed
 * before this returns. Option validation errors are thrown before ownership
 * moves, so the caller still owns `udp` then.
 *
 * A manager that is not pooled closes itself (and releases `udp`) once its
 * QUIC connection has ended, which the engine does one handshake timeout after
 * the last session closes; it is a single-connection manager. A pooled manager
 * stays in the pool until it is closed or evicted.
 *
 * With `allowPooling`, every option that shapes the endpoint takes part in the
 * pool key (see `wasmPoolKey`); `enable0Rtt` cannot be combined with pooling.
 */
export async function connectWasm(
	wasm: WasmModule,
	udp: UdpTransport,
	authority: string,
	addr = "127.0.0.1:0",
	peerAddr = "127.0.0.1:443",
	opts: WasmConnectOptions = {},
): Promise<{ session: WasmSession; manager: WasmTransportManager }> {
	const { normalized, certHashBase64 } = validateWasmConnectOptions(opts);
	const allowPooling = opts.allowPooling === true;

	const createManager = (): WasmTransportManager => {
		try {
			const created = WasmTransportManager.create(
				wasm,
				udp,
				false,
				addr,
				peerAddr,
				null,
				normalized,
				certHashBase64,
				opts.ticketStore ?? null,
				opts.caPem,
			);
			created.ownTransport(udp);
			return created;
		} catch (error) {
			try {
				udp.close?.();
			} catch {}
			throw error;
		}
	};

	let mgr: WasmTransportManager;
	let lease: (() => void) | null = null;
	if (allowPooling) {
		const url = (() => {
			try {
				return new URL(
					authority.includes("://") ? authority : `https://${authority}`,
				);
			} catch {
				return null;
			}
		})();
		const host = url?.hostname ?? authority;
		const port = url?.port
			? Number(url.port)
			: peerAddr.includes(":")
				? Number(peerAddr.slice(peerAddr.lastIndexOf(":") + 1))
				: 443;
		const caFingerprint = opts.caPem
			? await wasmCaFingerprint(opts.caPem)
			: undefined;
		const key = wasmPoolKey({
			scheme: url?.protocol?.replace(":", "") || "https",
			host,
			port,
			serverName: host,
			requireUnreliable: opts.requireUnreliable,
			congestionControl: opts.congestionControl,
			tlsFingerprint: certHashBase64
				? `cert:${certHashBase64}`
				: caFingerprint
					? `ca:${caFingerprint}`
					: "accept-any",
			peerAddr,
			addr,
			limits: normalized.limits,
			wtMaxSessions: normalized.wtMaxSessions,
			qpackMaxTableCapacity: normalized.qpackMaxTableCapacity,
			qpackBlockedStreams: normalized.qpackBlockedStreams,
			enable0Rtt: normalized.enable0Rtt,
			shareProcess0RttTicketStore: normalized.shareProcess0RttTicketStore,
			ticketStore: opts.ticketStore,
		});
		const hit = wasmPoolTake(key);
		if (hit) {
			mgr = hit;
			// The pooled endpoint keeps its own socket; this one will never be used.
			try {
				udp.close?.();
			} catch {}
		} else {
			try {
				wasmPoolMakeRoom();
			} catch (error) {
				try {
					udp.close?.();
				} catch {}
				throw error;
			}
			mgr = createManager();
			wasmPoolPut(key, mgr);
		}
		const pooledMgr = mgr;
		let leased = true;
		lease = () => {
			if (!leased) return;
			leased = false;
			wasmPoolRelease(pooledMgr);
		};
	} else {
		mgr = createManager();
		mgr._releaseWhenIdle();
	}

	try {
		mgr.rememberAuthority(authority);
		await mgr.hydrateTicketsFromHost(authority);
		const session = mgr.connectClient(authority);
		await awaitClientReady(session, mgr, opts.strictW3CErrors);
		if (lease) session.closed.then(lease, lease);
		return { session, manager: mgr };
	} catch (err) {
		if (lease) lease();
		else {
			try {
				void mgr.close().catch(() => {});
			} catch {}
		}
		throw err;
	}
}

/**
 * `ticketStore` hydrates and persists CLIENT tickets for 0-RTT resumption. The
 * wasm server keeps its ticket-encryption state inside the engine and has no
 * host-side store to feed, so the option would do nothing; refuse it rather
 * than ignore it.
 */
function assertNoServerTicketStore(opts: WasmEndpointOptions): void {
	if (opts.ticketStore !== undefined) {
		throw new WebTransportError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: ticketStore is a client option (0-RTT ticket hydrate/persist); the wasm server does not take one",
		);
	}
}

/** Server: accept WebTransport sessions over the given UDP transport. */
export function createWasmServer(
	wasm: WasmModule,
	udp: UdpTransport,
	onSession: (session: WasmSession) => void,
	addr = "0.0.0.0:443",
	peerAddr = "127.0.0.1:0",
	opts: WasmEndpointOptions = {},
): WasmTransportManager {
	assertFunctionOption(onSession, "onSession", true);
	assertOptionsContainer(opts);
	assertNoServerTicketStore(opts);
	const normalized = normalizeWasmEndpointOptions(opts);
	const mgr = WasmTransportManager.create(
		wasm,
		udp,
		true,
		addr,
		peerAddr,
		onSession,
		normalized,
	);
	if (opts.log) mgr.setLog(opts.log, opts.debug === true);
	return mgr;
}

type ServeOverUdpOptions = {
	localAddress?: string;
	localPort: number;
	commonName?: string;
	validityDays?: number;
	/** Optional PEM pair — when both set, the endpoint is built atomically (no generate-then-rotate). */
	certPem?: string;
	keyPem?: string;
	onSession: (session: WasmSession) => void;
} & WasmEndpointOptions;

/**
 * The PEM pair to build the endpoint with, or none to generate a certificate.
 * As `createServer`: both halves or neither (an empty string is omitted).
 */
function serveOverUdpPemPair(
	certPem: unknown,
	keyPem: unknown,
): { certPem: string; keyPem: string } | Record<string, never> {
	assertPemArgument(certPem, "certPem");
	assertPemArgument(keyPem, "keyPem");
	return assertPemPairComplete(certPem, keyPem)
		? { certPem: decodePem(certPem), keyPem: decodePem(keyPem) }
		: {};
}

const SERVE_OVER_UDP_OPTION_KEYS = optionKeys<ServeOverUdpOptions>()([
	"localAddress",
	"localPort",
	"commonName",
	"validityDays",
	"certPem",
	"keyPem",
	"onSession",
	...WASM_ENDPOINT_OPTION_KEYS,
]);

/**
 * @internal Refuse a generated-certificate `commonName` that is not a
 * non-empty string or a `validityDays` outside the integer range `1..14` the
 * engine would otherwise clamp into (browsers accept a hash-pinned
 * certificate for at most 14 days). `prefix` is the path the caller's options
 * put them under, such as `"tls."`.
 */
export function assertCertGenerationOptions(
	commonName: unknown,
	validityDays: unknown,
	prefix = "",
): void {
	if (
		commonName !== undefined &&
		(typeof commonName !== "string" || commonName.length === 0)
	) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT,
			`E_INVALID_ARGUMENT: ${prefix}commonName must be a non-empty string`,
		);
	}
	if (
		validityDays !== undefined &&
		(!Number.isInteger(validityDays) ||
			(validityDays as number) < 1 ||
			(validityDays as number) > 14)
	) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT,
			`E_INVALID_ARGUMENT: ${prefix}validityDays must be an integer in 1..14, got ${JSON.stringify(validityDays)}`,
		);
	}
}

/**
 * Browser/IWA convenience: serve WebTransport over a Direct Sockets UDPSocket.
 * Returns the manager and the `serverCertificateHashes` value clients must pin.
 * `bind` is `(localAddress, localPort) => Promise<UdpTransport>` — pass
 * `DirectSocketsUdpTransport.bind` (kept injectable so the package core has no
 * hard dependency on the browser-only module).
 */
export async function serveOverUdp(
	wasm: WasmModule,
	bind: (localAddress: string, localPort: number) => Promise<UdpTransport>,
	opts: ServeOverUdpOptions,
): Promise<{
	manager: WasmTransportManager;
	certHashBase64: string;
	localPort: number;
}> {
	assertNoServerTicketStore(opts);
	const normalized = normalizeEndpointOptions(opts, SERVE_OVER_UDP_OPTION_KEYS);
	assertFunctionOption(opts.onSession, "onSession", true);
	assertCertGenerationOptions(opts.commonName, opts.validityDays);
	const pemFields = serveOverUdpPemPair(opts.certPem, opts.keyPem);
	const portError = bindPortError(opts.localPort, "localPort");
	if (portError !== undefined) throw invalidOption(portError);
	if (opts.localAddress !== undefined) {
		const host = normalizeBindHost(opts.localAddress, "localAddress");
		if ("error" in host) throw invalidOption(host.error);
	}
	const udp = await bind(opts.localAddress ?? "0.0.0.0", opts.localPort);
	// With the ephemeral port 0 the OS picks; the endpoint must be told the real
	// port or it advertises :0 as its own address.
	const localPort = udp.localPort ?? opts.localPort;
	let adopted = false;
	let eid: number | null = null;
	try {
		if (opts.localPort === 0 && localPort === 0) {
			throw new Error(
				"bind() requested ephemeral port 0 but the transport did not report a bound localPort",
			);
		}
		const notBefore = Math.floor(Date.now() / 1000) - 3600;
		const json = wasm.wt_new_server_with_options(
			JSON.stringify({
				addr: `${opts.localAddress ?? "0.0.0.0"}:${localPort}`,
				peerAddr: "127.0.0.1:0",
				commonName: opts.commonName ?? "localhost",
				validityDays: opts.validityDays ?? 14,
				notBeforeUnix: notBefore,
				...pemFields,
				...normalized,
			}),
		);
		let parsed: { eid?: number; hashBase64?: string; error?: string };
		try {
			parsed = JSON.parse(json) as {
				eid?: number;
				hashBase64?: string;
				error?: string;
			};
		} catch (cause) {
			throw new Error("wt_new_server returned invalid JSON", { cause });
		}
		if (parsed.error || parsed.eid == null || parsed.hashBase64 == null) {
			const refusalCode = wasmTlsRefusalCode(parsed.error ?? "");
			if (refusalCode !== undefined) {
				throw new WebTransportError(refusalCode, parsed.error as string);
			}
			throw new Error(`wt_new_server failed: ${parsed.error ?? "unknown"}`);
		}
		// From here the wasm side owns an endpoint. Until `adopted`, nothing
		// else will ever free it, so the catch below has to.
		eid = parsed.eid;
		const manager = WasmTransportManager.adopt(
			wasm,
			udp,
			parsed.eid,
			opts.onSession,
			normalized,
		);
		// manager.close() now releases the bound UDP socket too.
		manager.ownTransport(udp);
		adopted = true;
		if (opts.log) manager.setLog(opts.log, opts.debug === true);
		return { manager, certHashBase64: parsed.hashBase64, localPort };
	} catch (err) {
		if (!adopted) {
			// Once adopted, manager.close() owns both of these.
			if (eid != null) {
				try {
					wasm.wt_close_endpoint(eid);
				} catch {
					/* ignore close failures during cleanup */
				}
			}
			try {
				udp.close?.();
			} catch {
				/* ignore close failures during cleanup */
			}
		}
		throw err;
	}
}

/**
 * Connect over the wasm backend and present the session through the shared
 * {@link WebTransportLike} contract. The returned `transport` is backend
 * agnostic; `manager` is exposed so callers can `close()` the endpoint.
 */
export async function connectWasmUnified(
	wasm: WasmModule,
	udp: UdpTransport,
	authority: string,
	addr = "127.0.0.1:0",
	peerAddr = "127.0.0.1:443",
	opts: WasmConnectOptions = {},
): Promise<{ transport: WebTransportLike; manager: WasmTransportManager }> {
	assertOptionsContainer(opts);
	// connectWasm checks every option before it dials and applies the
	// connect-time ones; the facade takes only what applies to a wrapper.
	const wrapOptions = {
		strictW3CErrors: opts.strictW3CErrors,
		datagramsReadableType: opts.datagramsReadableType,
	};
	const { session, manager } = await connectWasm(
		wasm,
		udp,
		authority,
		addr,
		peerAddr,
		opts,
	);
	try {
		return {
			transport: wasmToWebTransportLike(
				new WasmWebTransport(session, wrapOptions),
			),
			manager,
		};
	} catch (error) {
		// Wrapping should not fail after the checks above, but if it does the
		// caller has no handle on what was created, so tear it down.
		try {
			session.close();
		} catch {}
		if (opts.allowPooling !== true) {
			try {
				void manager.close().catch(() => {});
			} catch {}
		}
		throw error;
	}
}

/**
 * Construction args for the wasm side of {@link createUnifiedClient}: the
 * positional arguments of {@link connectWasmUnified} plus every
 * {@link WasmConnectOptions} field, so the two cannot drift apart.
 */
export interface WasmClientArgs extends WasmConnectOptions {
	kind: "wasm";
	wasm: WasmModule;
	udp: UdpTransport;
	authority: string;
	addr?: string;
	peerAddr?: string;
}

/** Construction args for the native side of {@link createUnifiedClient}. */
export interface NativeClientArgs {
	kind: "native";
	/** Wraps an already-constructed native W3C `WebTransport` instance. */
	create: () => WebTransportLike;
}

const WASM_CLIENT_ARGS_KEYS = optionKeys<WasmClientArgs>()([
	"kind",
	"wasm",
	"udp",
	"authority",
	"addr",
	"peerAddr",
	...WASM_CONNECT_OPTION_KEYS,
]);
const NATIVE_CLIENT_ARGS_KEYS = optionKeys<NativeClientArgs>()([
	"kind",
	"create",
]);

/**
 * Selector factory: yield a backend-agnostic {@link WebTransportLike} for the
 * current runtime. The wasm and native sides take different construction args
 * (module/udp vs a native-instance factory) — both yield the same contract.
 *
 * Wasm returns `{ transport, manager }` so callers can
 * `manager.dumpTicketsToHost(authority)` when a {@link TicketStoreHost} is set.
 * Native returns the transport alone.
 */
export async function createUnifiedClient(
	args: WasmClientArgs,
): Promise<{ transport: WebTransportLike; manager: WasmTransportManager }>;
export async function createUnifiedClient(
	args: NativeClientArgs,
): Promise<WebTransportLike>;
export async function createUnifiedClient(
	args: WasmClientArgs | NativeClientArgs,
): Promise<
	| WebTransportLike
	| { transport: WebTransportLike; manager: WasmTransportManager }
> {
	if (args.kind === "wasm") {
		assertKnownKeys(args, WASM_CLIENT_ARGS_KEYS);
		const {
			kind: _kind,
			wasm,
			udp,
			authority,
			addr,
			peerAddr,
			...options
		} = args;
		return connectWasmUnified(wasm, udp, authority, addr, peerAddr, options);
	}
	assertKnownKeys(args, NATIVE_CLIENT_ARGS_KEYS);
	return args.create();
}

import type { TicketStoreHost } from "./endpoint/endpoint.js";
import {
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
	WebTransportError,
} from "../shared/errors.js";
import { optionKeys } from "../shared/options/options.js";
import type {
	ErrorCode,
	WasmNormalizedRateLimits,
	WasmRateLimitOptions,
	WebTransportCongestionControl,
} from "../shared/types.js";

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
	/** Idle-stream threshold in ms, as native's; 0 turns it off. */
	streamIdleWarningMs?: number;
};

export const WASM_LIMITS_OPTION_KEYS = optionKeys<WasmLimitsOptions>()([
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
	"streamIdleWarningMs",
]);
export const WASM_RATE_LIMIT_OPTION_KEYS = optionKeys<WasmRateLimitOptions>()([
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
export type WasmRateLimitName = keyof typeof DEFAULT_WASM_RATE_LIMITS;
/** Each wasm rate-limit name with the native (canonical) name it aliases. */
export const NATIVE_RATE_LIMIT_NAMES: Partial<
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
		streamIdleWarningMs: 30_000,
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
export type { WasmNormalizedRateLimits } from "../shared/types.js";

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

export const WASM_U32_MAX = 0xffff_ffff;
// The engine's hard caps (crates/wasm/src/bridge.rs); the capacity cap is
// native's too. Native has no blocked-streams option (it always advertises 0).
export const MAX_QPACK_TABLE_CAPACITY = 65_536;
export const MAX_QPACK_BLOCKED_STREAMS = 128;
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

export function wasmOperationError(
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
export function sessionEndedError(): WebTransportError {
	return new WebTransportError(
		E_SESSION_CLOSED,
		`${E_SESSION_CLOSED}: the stream's session has ended`,
	);
}

/** Same code and `E_INVALID_ARGUMENT: <detail>` message shape the native engine uses. */
export function invalidOption(detail: string): WebTransportError {
	return new WebTransportError(
		E_INVALID_ARGUMENT as ErrorCode,
		`E_INVALID_ARGUMENT: ${detail}`,
	);
}

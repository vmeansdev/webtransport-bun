import type { TicketStoreHost } from "../backend-wasm.js";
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
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../errors.js";
import type {
	ErrorCode,
	WasmNormalizedRateLimits,
	WasmRateLimitOptions,
} from "../types.js";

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

export const DEFAULT_WASM_LIMITS = {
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
} as const;

export const DEFAULT_WASM_RATE_LIMITS = {
	handshakesPerSec: 20,
	handshakesBurst: 40,
	streamOpensPerSec: 200,
	streamOpensBurst: 400,
	datagramsIngressPerSec: 2000,
	datagramsIngressBurst: 5000,
} as const;

export type WasmNormalizedLimits = {
	[K in keyof typeof DEFAULT_WASM_LIMITS]: number;
};
export type { WasmNormalizedRateLimits } from "../types.js";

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
	congestionControl?: "default" | "throughput" | "low-latency";
	/** Optional structured ops logger. */
	log?: (event: { type: string; [k: string]: unknown }) => void;
	/** When true, log events may include sensitive PEM/key fields. */
	debug?: boolean;
};

export type WasmNormalizedEndpointOptions = {
	limits: Required<WasmLimitsOptions>;
	rateLimits: Required<WasmRateLimitOptions>;
	/** Present only when the caller set {@link WasmEndpointOptions.wtMaxSessions}. */
	wtMaxSessions?: number;
	/** Present only when the caller set {@link WasmEndpointOptions.enable0Rtt}. */
	enable0Rtt?: boolean;
	shareProcess0RttTicketStore?: boolean;
	qpackMaxTableCapacity?: number;
	qpackBlockedStreams?: number;
	enableDynamicQpack?: boolean;
	congestionControl?: "default" | "throughput" | "low-latency";
};

export const WASM_U32_MAX = 0xffff_ffff;
export const HOST_TIMER_MAX_MS = 0x7fff_ffff;
// Same number as MAX_STREAMS_PER_SESSION in index.ts (not exported there): quinn
// allocates per permitted remote stream, so an unbounded cap costs O(limit) per
// connection.
export const MAX_STREAMS_PER_SESSION = 65_536;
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

/** Same code and `E_INVALID_ARGUMENT: <detail>` message shape the native engine uses. */
export function invalidOption(detail: string): WebTransportError {
	return new WebTransportError(
		E_INVALID_ARGUMENT as ErrorCode,
		`E_INVALID_ARGUMENT: ${detail}`,
	);
}

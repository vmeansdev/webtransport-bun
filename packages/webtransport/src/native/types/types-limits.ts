import type { RateLimitOptions } from "../../shared/types.js";

/** Limits configuration for server and client sessions. */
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
	/**
	 * Idle-stream threshold in ms. A stream the application has not used
	 * (read, written, closed, aborted, cancelled, reset, stopped, or handed
	 * to a sink) for this long counts in its session's `streamsIdle`, and a
	 * session that reaches a stream cap while it has idle streams logs one
	 * `warn` event. Default 30000; 0 turns both off. Read by the TypeScript
	 * layer only (docs/SPEC.md, "Idle streams").
	 */
	streamIdleWarningMs?: number;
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
	streamIdleWarningMs: 30_000,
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

export type { LogEvent } from "../../shared/user-log.js";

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

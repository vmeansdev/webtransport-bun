/**
 * Shared type declarations for WebTransport public + cross-backend API.
 */

/**
 * W3C `WebTransportCongestionControl`: the congestion-control preference of a
 * connection. Native maps `"throughput"` to BBR and `"low-latency"` to NewReno;
 * `"default"` is Cubic.
 */
export type WebTransportCongestionControl =
	| "default"
	| "throughput"
	| "low-latency";

/** W3C WebTransportCloseInfo shape used by native W3C facade. */
export type WebTransportCloseInfo = {
	closeCode?: number;
	reason?: string;
};

/** Internal/bridge close info used by shared contract helpers. */
export type CloseInfo = {
	code?: number;
	reason?: string;
};

/** Backend-agnostic stream surface for WHATWG-style adapters. */
export interface WtBidiStream {
	readonly readable: ReadableStream<Uint8Array>;
	readonly writable: WritableStream<Uint8Array>;
}

/** Minimal close information common to both backends. */
export interface WtCloseInfo {
	readonly code?: number;
	readonly reason?: string;
}

/** Optional connection stats (W3C-shaped subset). */
export type WebTransportLikeStats = {
	bytesSent: number;
	bytesReceived: number;
	packetsSent: number;
	packetsReceived: number;
};

/**
 * Declared members that a backend may omit. Runtime must match this set —
 * see `WEBTRANSPORT_LIKE_OPTIONAL` test.
 */
export const WEBTRANSPORT_LIKE_OPTIONAL = ["getStats"] as const;

/** The common WebTransport surface satisfied by both backends. */
export interface WebTransportLike {
	readonly ready: Promise<void>;
	readonly closed: Promise<WtCloseInfo>;
	close(info?: WtCloseInfo): void;
	sendDatagram(data: Uint8Array): Promise<void>;
	incomingDatagrams(): AsyncIterable<Uint8Array>;
	createBidirectionalStream(): Promise<WtBidiStream>;
	createUnidirectionalStream(): Promise<WritableStream<Uint8Array>>;
	incomingBidirectionalStreams(): AsyncIterable<WtBidiStream>;
	incomingUnidirectionalStreams(): AsyncIterable<ReadableStream<Uint8Array>>;
	/** Optional: present on native and wasm facades; check with `if (t.getStats)`. */
	getStats?(): Promise<WebTransportLikeStats>;
}

/**
 * Error codes for WebTransport programmatic handling, shared by the native and
 * wasm layers.
 *
 * The union is open: a minor release may add a code, so a `switch` over it
 * needs a `default` branch. A code is never removed or given a new meaning
 * outside a major release. The `E_SINK_*` members
 * ({@link ExperimentalSinkErrorCode}) follow the experimental sink API's
 * stability instead (docs/SPEC.md, "Semver rules").
 */
export type ErrorCode =
	| "E_TLS"
	| "E_HANDSHAKE_TIMEOUT"
	| "E_SESSION_CLOSED"
	| "E_SESSION_IDLE_TIMEOUT"
	| "E_SERVER_CLOSING"
	| "E_STREAM_RESET"
	| "E_STOP_SENDING"
	| "E_QUEUE_FULL"
	| "E_BACKPRESSURE_TIMEOUT"
	| "E_LIMIT_EXCEEDED"
	| "E_RATE_LIMITED"
	| "E_INVALID_ARGUMENT"
	| "E_UNSUPPORTED_ARGUMENT"
	| "E_INTERNAL"
	| ExperimentalSinkErrorCode;

/**
 * Error codes of the native stream sink (`openReadSink` / `SinkReader`,
 * RFC_STREAM_SINK). They are thrown as `Error`s whose message starts with the
 * code, or carried in-band as a sink ring's terminal record.
 *
 * @experimental Like the sink itself, this set may change in a 1.x minor
 * (docs/SPEC.md, "Experimental surfaces"); the codes above it are stable.
 */
export type ExperimentalSinkErrorCode =
	| "E_SINK_ACTIVE"
	| "E_SINK_ALREADY_OPEN"
	| "E_SINK_BAD_BUFFER"
	| "E_SINK_BAD_OPTIONS"
	| "E_SINK_CLOSED"
	| "E_SINK_FRAME_FAULT"
	| "E_SINK_INTERNAL"
	| "E_SINK_LIMIT"
	| "E_SINK_OVERSIZED"
	| "E_SINK_READ_ACTIVE"
	| "E_SINK_STALLED";

/** Shared native rate limits configured per endpoint/server. */
export type RateLimitOptions = {
	handshakesPerSec: number;
	handshakesBurst: number;
	/** Per /24 (IPv4) or /64 (IPv6) prefix; defaults 100 */
	handshakesBurstPerPrefix?: number;
	streamsPerSec: number;
	streamsBurst: number;
	datagramsPerSec: number;
	datagramsBurst: number;
};

/**
 * Wasm rate limit controls. The native names ({@link RateLimitOptions}) are
 * canonical; the wasm engine's own names are accepted as their aliases, so one
 * object configures either engine. Naming one limit both ways throws
 * `E_INVALID_ARGUMENT`.
 */
export type WasmRateLimitOptions = {
	handshakesPerSec?: number;
	handshakesBurst?: number;
	/** Canonical name of {@link streamOpensPerSec}. */
	streamsPerSec?: number;
	/** Canonical name of {@link streamOpensBurst}. */
	streamsBurst?: number;
	/** Canonical name of {@link datagramsIngressPerSec}. */
	datagramsPerSec?: number;
	/** Canonical name of {@link datagramsIngressBurst}. */
	datagramsBurst?: number;
	/** Wasm alias of {@link streamsPerSec}. */
	streamOpensPerSec?: number;
	/** Wasm alias of {@link streamsBurst}. */
	streamOpensBurst?: number;
	/** Wasm alias of {@link datagramsPerSec}. */
	datagramsIngressPerSec?: number;
	/** Wasm alias of {@link datagramsBurst}. */
	datagramsIngressBurst?: number;
};

/** Wasm normalized rate limits mirrored from DEFAULT_WASM_RATE_LIMITS. */
export type WasmNormalizedRateLimits = {
	handshakesPerSec: number;
	handshakesBurst: number;
	streamOpensPerSec: number;
	streamOpensBurst: number;
	datagramsIngressPerSec: number;
	datagramsIngressBurst: number;
};

/**
 * Latency histogram snapshot (Prometheus histogram format). Declared here,
 * not in index.ts, so the wasm backend can name it without loading the
 * native addon.
 */
export type HistogramSnapshot = {
	le: number[];
	cumulativeCount: number[];
	count: number;
	sumSecs: number;
};

/** Aggregate server metrics snapshot; the wasm backend fills the subset it can count. */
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
	/**
	 * Diagnostic, native only: addon bookkeeping read by leak checks. The
	 * name and presence of each `native*` field may change in a minor release
	 * (docs/METRICS.md, "Diagnostic fields").
	 */
	nativeSessionRegistryEntries?: number;
	/**
	 * Diagnostic, native only: addon bookkeeping read by leak checks. The
	 * name and presence of each `native*` field may change in a minor release
	 * (docs/METRICS.md, "Diagnostic fields").
	 */
	nativeTrackedTasks?: number;
	/**
	 * Diagnostic, native only: addon bookkeeping read by leak checks. The
	 * name and presence of each `native*` field may change in a minor release
	 * (docs/METRICS.md, "Diagnostic fields").
	 */
	nativeRateLimitEntries?: number;
	/**
	 * Diagnostic, native only: addon bookkeeping read by leak checks. The
	 * name and presence of each `native*` field may change in a minor release
	 * (docs/METRICS.md, "Diagnostic fields").
	 */
	nativeBidiHandlesLive?: number;
	/**
	 * Diagnostic, native only: addon bookkeeping read by leak checks. The
	 * name and presence of each `native*` field may change in a minor release
	 * (docs/METRICS.md, "Diagnostic fields").
	 */
	nativeUniSendHandlesLive?: number;
	/**
	 * Diagnostic, native only: addon bookkeeping read by leak checks. The
	 * name and presence of each `native*` field may change in a minor release
	 * (docs/METRICS.md, "Diagnostic fields").
	 */
	nativeUniRecvHandlesLive?: number;
	/**
	 * Diagnostic, native only: unsettled N-API async operations this server
	 * still owns. Non-zero after `close()` resolves means the addon is still
	 * holding the host event loop open. The name and presence may change in a
	 * minor release (docs/METRICS.md, "Diagnostic fields").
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

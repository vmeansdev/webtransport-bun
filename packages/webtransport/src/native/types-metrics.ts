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

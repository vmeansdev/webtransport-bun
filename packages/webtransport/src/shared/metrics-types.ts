// Metrics snapshot types shared by both engines; `types.ts` re-exports them.
// Pure: loads no addon and no `node:` module.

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
	/**
	 * Both engines. The share of {@link datagramsDropped} the QUIC transport
	 * evicted, oldest first, from a server connection's full datagram receive
	 * buffer (the server stops pulling while a session's budget is full).
	 * Live: each snapshot includes the evictions so far on open sessions, and
	 * those of ended sessions stay counted.
	 */
	datagramsDroppedTransportBuffer?: number;
	/** Native ingest only. Park events when session slack cannot fit maxDatagramSize. */
	datagramsSkippedQueueFull?: number;

	queuedBytesGlobal: number;
	/** Server datagram sends that waited for byte budget, once per send. Stream writes are counted in {@link streamWriteWaitCount}. */
	backpressureWaitCount: number;
	/** Server datagram sends that timed out with `E_BACKPRESSURE_TIMEOUT`. Stream writes are counted in {@link streamWriteTimeoutCount}. */
	backpressureTimeoutCount: number;
	/**
	 * Both engines, cumulative. Stream writes on this server's sessions that
	 * could not be taken at once and had to wait, each counted once however
	 * long or often it waits (docs/METRICS.md).
	 */
	streamWriteWaitCount: number;
	/**
	 * Both engines, cumulative. Stream writes on this server's sessions that
	 * failed at their own deadline with `E_BACKPRESSURE_TIMEOUT`; a later write
	 * that reports the same failure is not counted again (docs/METRICS.md).
	 */
	streamWriteTimeoutCount: number;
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
	 * Both engines, cumulative. This session's stream writes that could not
	 * be taken at once and had to wait, each counted once
	 * (`MetricsSnapshot.streamWriteWaitCount`).
	 */
	streamWriteWaitCount: number;
	/**
	 * Both engines, cumulative. This session's stream writes that failed at
	 * their own deadline with `E_BACKPRESSURE_TIMEOUT`
	 * (`MetricsSnapshot.streamWriteTimeoutCount`).
	 */
	streamWriteTimeoutCount: number;
	/**
	 * Native only, cumulative. This session's streams whose slot was released
	 * only when the garbage collector finalised them, because the application
	 * never read them to the end, stopped them or destroyed them
	 * (docs/OPERATIONS.md, "Abandoned streams").
	 */
	streamsAbandoned?: number;
	/**
	 * Native client only, cumulative. Datagrams this session's sends queued
	 * (each send had resolved) that the QUIC transport then dropped unsent,
	 * oldest first, to make room in its full datagram send buffer: sends
	 * faster than the congestion window lets out (docs/METRICS.md).
	 */
	datagramsDroppedOutgoing?: number;
	/**
	 * Native client only, cumulative. Inbound datagrams this session dropped
	 * when the 256-slot channel filled, over the session's datagram budget,
	 * or evicted from the QUIC transport's full receive buffer. The same count
	 * the `WebTransport` facade's `getStats().datagrams.droppedIncoming`
	 * reports, kept after close (docs/METRICS.md).
	 */
	datagramsDroppedIncoming?: number;
	/**
	 * Active streams of this session the application holds and has not used
	 * for `limits.streamIdleWarningMs`, computed when the snapshot is taken:
	 * nothing read, written, closed, aborted, cancelled, reset, stopped or
	 * handed to a sink since (what the peer does does not count). 0 after
	 * close and when the threshold is 0. Every session type on both engines
	 * reports it (docs/SPEC.md, "Idle streams").
	 */
	streamsIdle?: number;
};

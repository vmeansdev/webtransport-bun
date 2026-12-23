//! What the engine reports about itself, as plain values.

/// Latency histogram snapshot for Prometheus export (P3.1).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HistogramSnapshot {
    /// Bucket upper bounds (le) in seconds. Last is 10.0; +Inf = count.
    pub le: Vec<f64>,
    /// Cumulative counts per bucket (index matches le).
    pub cumulative_count: Vec<u64>,
    /// Total observations.
    pub count: u64,
    /// Sum of all observed durations in seconds.
    pub sum_secs: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReflectSendErrorsSnapshot {
    pub not_connected: u64,
    pub unsupported_by_peer: u64,
    pub too_large: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerMetricsSnapshot {
    pub now_ms: f64,
    pub sessions_active: u32,
    pub session_high_water: u64,
    pub session_reservations: u64,
    pub session_cap_refusals: u64,
    pub session_tasks_active: u32,
    pub stream_tasks_active: u32,
    pub handshakes_in_flight: u32,
    pub streams_active: u32,
    pub datagrams_in: u64,
    pub datagrams_out: u64,
    pub datagrams_dropped: u64,
    pub datagrams_dropped_rate_limited: u64,
    pub datagrams_dropped_too_large: u64,
    pub datagrams_dropped_queue_global: u64,
    pub datagrams_dropped_queue_session: u64,
    /// Evicted by quinn from a full receive buffer; live, see ServerMetrics.
    pub datagrams_dropped_transport_buffer: u64,
    /// Native ingest only. Park events when session slack cannot fit maxDatagramSize.
    pub datagrams_skipped_queue_full: u64,
    pub queued_bytes_global: u64,
    pub backpressure_wait_count: u64,
    pub backpressure_timeout_count: u64,
    /// Stream writes that waited to be admitted / failed at their own deadline.
    pub stream_write_wait_count: u64,
    pub stream_write_timeout_count: u64,
    /// Datagram sends that had to take the parking N-API path and
    /// therefore created a host event-loop reference for their promise.
    pub datagram_sends_async: u64,
    /// Mirror calls served — one payload fanned out to many
    /// sessions across a single Node-API crossing. Never counted in
    /// `datagram_sends_async`: the mirror creates no promise.
    pub datagram_mirror_calls: u64,
    /// Targets those mirror calls attempted.
    pub datagram_mirror_targets: u64,
    /// `sendDatagramMirrorPaced()` calls served. Separate from
    /// `datagram_mirror_calls` because the two envelopes mean different things:
    /// one reports delivery, the other admission to the pacer's schedule.
    pub datagram_mirror_paced_calls: u64,
    /// Targets those paced calls offered to admission.
    pub datagram_mirror_paced_targets: u64,
    /// Deferred mirror reports lost to ring overflow. Process-wide,
    /// like the pacer's schedule: `drained + this == deferredFailures`.
    pub mirror_reports_dropped: u64,
    /// Datagrams the per-server reflector matched.
    pub datagram_reflect_hits: u64,
    /// Reflected replies the transport accepted.
    pub datagram_reflect_sent: u64,
    /// Reflected replies dropped because the sender queue was full.
    pub datagram_reflect_queue_full: u64,
    /// Reflected replies the transport refused (dropped, never retried).
    pub datagram_reflect_send_errors: u64,
    pub datagram_reflect_ring_bypass_marked: u64,
    pub datagram_reflect_ring_bypass_refreshed: u64,
    pub datagram_reflect_ring_bypass_refused: u64,
    pub datagram_reflect_ring_bypass_expired: u64,
    pub datagram_reflect_ring_bypassed: u64,
    pub datagram_reflect_ring_direct_blocked: u64,
    pub datagram_reflect_ring_direct_errors: u64,
    pub datagram_reflect_ring_gso_fallback: u64,
    /// Process-wide. Cross-connection UDP send batching
    /// (`WEBTRANSPORT_NATIVE_UDP_SEND_BATCH`): sendmmsg calls, datagrams sent
    /// through them, datagrams sent one at a time instead (unsupported shape
    /// or platform), `WouldBlock`s handed to a driver because the ring was
    /// full, datagrams dropped because the flusher was gone or a fallback
    /// WouldBlock, congestion drops admitted by the EAGAIN drop mode, send
    /// errors, the largest batch flushed, and transient drops (below). All
    /// zero while batching is off.
    pub udp_send_batch_calls: u64,
    pub udp_send_batch_messages: u64,
    pub udp_send_batch_fallback: u64,
    pub udp_send_batch_blocked: u64,
    pub udp_send_batch_dropped: u64,
    pub udp_send_batch_congestion_dropped: u64,
    pub udp_send_batch_oversized: u64,
    pub udp_send_batch_errors: u64,
    pub udp_send_batch_max_batch: u64,
    /// Datagrams the batched sender skipped after a transient send error
    /// (ENOBUFS, or an unreachable or refusing peer or route), counted as
    /// lost packets instead of ending the endpoint.
    pub udp_send_batch_transient_dropped: u64,
    /// Datagram read tasks the wtransport driver spawned in this process
    /// (0 when `WTRANSPORT_DATAGRAM_PUMP=0` selects the inline path), and how
    /// many are alive now. Process-wide, like the batch counters above.
    pub datagram_pumps_spawned: u64,
    pub datagram_pumps_live: u64,
    pub datagram_reflect_send_errors_by_reason: ReflectSendErrorsSnapshot,
    /// Receive-to-reflection duration. Present when any observation.
    pub datagram_reflect_hold: Option<HistogramSnapshot>,
    pub rate_limited_count: u64,
    pub limit_exceeded_count: u64,
    /// Streams whose slot was released by garbage collection
    /// because the application never read to the end, stopped or destroyed them.
    pub streams_abandoned: u64,
    /// Sessions the QUIC idle timeout ended.
    pub sessions_closed_by_idle: u64,
    /// Sessions this server ended itself on shutdown.
    pub sessions_closed_by_reap: u64,
    /// Every other way a session ended (peer close, transport error).
    pub sessions_closed_other: u64,
    /// Diagnostic count of unsettled N-API async operations owned by this
    /// server. Non-zero after `close()` resolves means the host event loop is
    /// still referenced by this addon.
    pub native_async_ops_pending: u32,
    pub sni_cert_selections: u64,
    pub default_cert_selections: u64,
    pub unknown_sni_rejected_count: u64,
    /// Diagnostic count of native sessions still owned by this server.
    pub native_session_registry_entries: u32,
    /// Diagnostic count of tracked native tasks still owned by this server.
    pub native_tracked_tasks: u32,
    /// Diagnostic count of rate-limit entries still owned by this server.
    pub native_rate_limit_entries: u32,
    /// Diagnostic count of live JS-visible native bidi stream handles.
    pub native_bidi_handles_live: u32,
    /// Diagnostic count of live JS-visible native unidirectional send handles.
    pub native_uni_send_handles_live: u32,
    /// Diagnostic count of live JS-visible native unidirectional receive handles.
    pub native_uni_recv_handles_live: u32,
    /// Stream sinks currently running (RFC_STREAM_SINK).
    pub sinks_active: u32,
    /// Cumulative drop-newest sink records lost, process-wide.
    pub sink_dropped_records: u64,
    /// Handshake latency, first Initial to CONNECT accepted. Present when any observation.
    pub handshake_latency: HistogramSnapshot,
    /// Datagram send enqueue latency. Present when any observation.
    pub datagram_enqueue_latency: HistogramSnapshot,
    /// Stream open latency (create_bidi/create_uni). Present when any observation.
    pub stream_open_latency: HistogramSnapshot,
    /// Transport counters summed over the connections live at this snapshot.
    pub quic: QuicAggregate,
}

/// Real QUIC transport stats from quinn (wire-level, not facade tallies).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QuicConnectionStats {
    pub rtt_ms: f64,
    /// UDP payload bytes sent/received on the connection (wire bytes).
    pub bytes_sent: u64,
    pub bytes_received: u64,
    /// QUIC packets sent/lost. `packets_received` is the legacy receive field:
    /// the pinned quinn release exposes received UDP datagrams, not a separate
    /// received QUIC-packet total, so it aliases `udp_datagrams_received`.
    pub packets_sent: u64,
    pub packets_received: u64,
    pub packets_lost: u64,
    /// Application DATAGRAM frames emitted/consumed by QUIC.
    pub datagram_frames_sent: u64,
    pub datagram_frames_received: u64,
    /// UDP datagrams emitted/consumed by QUIC. These remain distinct from
    /// application DATAGRAM frames because one UDP datagram can carry other
    /// frame classes and transport batching can change their relationship.
    pub udp_datagrams_sent: u64,
    pub udp_datagrams_received: u64,
    /// Current max datagram payload size for this path (None until known).
    pub max_datagram_size: Option<u32>,
    /// Inbound datagrams dropped before the application read them: the ones
    /// the transport evicted from its full receive buffer (the vendored
    /// quinn-proto's `datagrams_dropped`), plus, on a client session, the ones
    /// over its datagram budget. Read per call; nothing is counted per datagram.
    pub datagrams_dropped_incoming: u64,
}

fn quic_stats_from_snapshot(
    stats: &wtransport::quinn::ConnectionStats,
    max_datagram_size: Option<usize>,
) -> QuicConnectionStats {
    QuicConnectionStats {
        rtt_ms: stats.path.rtt.as_secs_f64() * 1000.0,
        bytes_sent: stats.udp_tx.bytes,
        bytes_received: stats.udp_rx.bytes,
        packets_sent: stats.path.sent_packets,
        packets_received: stats.udp_rx.datagrams,
        packets_lost: stats.path.lost_packets,
        datagram_frames_sent: stats.frame_tx.datagram,
        datagram_frames_received: stats.frame_rx.datagram,
        udp_datagrams_sent: stats.udp_tx.datagrams,
        udp_datagrams_received: stats.udp_rx.datagrams,
        max_datagram_size: max_datagram_size.map(|n| n as u32),
        datagrams_dropped_incoming: stats.datagrams_dropped,
    }
}

pub fn quic_stats_from_conn(conn: &wtransport::Connection) -> QuicConnectionStats {
    let stats = conn.quic_connection().stats();
    quic_stats_from_snapshot(&stats, conn.max_datagram_size())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerTlsSnapshot {
    pub sni_server_names: Vec<String>,
    pub unknown_sni_policy: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionMetricsSnapshot {
    pub datagrams_in: u64,
    pub datagrams_out: u64,
    pub streams_active: u32,
    pub queued_bytes: u64,
    /// This session's stream writes that waited to be admitted / failed at
    /// their own deadline; see `ServerMetricsSnapshot`.
    pub stream_write_wait_count: u64,
    pub stream_write_timeout_count: u64,
    /// This session's streams whose slot was released by garbage
    /// collection; see `ServerMetricsSnapshot::streams_abandoned`.
    pub streams_abandoned: u64,
    /// Client sessions only. Datagrams this session's sends queued (each send
    /// resolved) that the QUIC transport then dropped unsent, oldest first,
    /// to make room in its full datagram send buffer.
    pub datagrams_dropped_outgoing: Option<u64>,
    /// Client sessions only. Inbound datagrams this session dropped before the
    /// application read them: over its datagram budget, or evicted from the
    /// transport's full receive buffer.
    pub datagrams_dropped_incoming: Option<u64>,
}

#[path = "metrics_quic.rs"]
mod quic;
pub use quic::QuicAggregate;

#[cfg(test)]
#[path = "metrics_tests.rs"]
mod tests;

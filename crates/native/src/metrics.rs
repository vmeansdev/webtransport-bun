use napi_derive::napi;

/// Latency histogram snapshot for Prometheus export (P3.1).
#[napi(object)]
pub struct HistogramSnapshot {
    /// Bucket upper bounds (le) in seconds. Last is 10.0; +Inf = count.
    pub le: Vec<f64>,
    /// Cumulative counts per bucket (index matches le).
    pub cumulative_count: Vec<f64>,
    /// Total observations.
    pub count: f64,
    /// Sum of all observed durations in seconds.
    pub sum_secs: f64,
}

#[napi(object)]
pub struct ReflectSendErrorsSnapshot {
    pub not_connected: f64,
    pub unsupported_by_peer: f64,
    pub too_large: f64,
}

#[napi(object)]
pub struct ServerMetricsSnapshot {
    pub now_ms: f64,
    pub sessions_active: u32,
    pub session_high_water: f64,
    pub session_reservations: f64,
    pub session_cap_refusals: f64,
    pub session_tasks_active: u32,
    pub stream_tasks_active: u32,
    pub handshakes_in_flight: u32,
    pub streams_active: u32,
    pub datagrams_in: f64,
    pub datagrams_out: f64,
    pub datagrams_dropped: f64,
    /// Present on native snapshots. Omit on WASM (do not zero).
    pub datagrams_dropped_rate_limited: Option<f64>,
    pub datagrams_dropped_too_large: Option<f64>,
    pub datagrams_dropped_queue_global: Option<f64>,
    pub datagrams_dropped_queue_session: Option<f64>,
    /// Evicted by quinn from a full receive buffer; live, see ServerMetrics.
    pub datagrams_dropped_transport_buffer: Option<f64>,
    /// Native ingest only. Park events when session slack cannot fit maxDatagramSize.
    pub datagrams_skipped_queue_full: Option<f64>,
    pub queued_bytes_global: f64,
    pub backpressure_wait_count: f64,
    pub backpressure_timeout_count: f64,
    /// Stream writes that waited to be admitted / failed at their own deadline.
    pub stream_write_wait_count: f64,
    pub stream_write_timeout_count: f64,
    /// Native only. Datagram sends that had to take the parking N-API path and
    /// therefore created a host event-loop reference for their promise.
    pub datagram_sends_async: Option<f64>,
    /// Native only. Mirror calls served — one payload fanned out to many
    /// sessions across a single Node-API crossing. Never counted in
    /// `datagram_sends_async`: the mirror creates no promise.
    pub datagram_mirror_calls: Option<f64>,
    /// Native only. Targets those mirror calls attempted.
    pub datagram_mirror_targets: Option<f64>,
    /// Native only. `sendDatagramMirrorPaced()` calls served. Separate from
    /// `datagram_mirror_calls` because the two envelopes mean different things:
    /// one reports delivery, the other admission to the pacer's schedule.
    pub datagram_mirror_paced_calls: Option<f64>,
    /// Native only. Targets those paced calls offered to admission.
    pub datagram_mirror_paced_targets: Option<f64>,
    /// Native only. Deferred mirror reports lost to ring overflow. Process-wide,
    /// like the pacer's schedule: `drained + this == deferredFailures`.
    pub mirror_reports_dropped: Option<f64>,
    /// Native only. Datagrams the per-server reflector matched.
    pub datagram_reflect_hits: Option<f64>,
    /// Native only. Reflected replies the transport accepted.
    pub datagram_reflect_sent: Option<f64>,
    /// Native only. Reflected replies dropped because the sender queue was full.
    pub datagram_reflect_queue_full: Option<f64>,
    /// Native only. Reflected replies the transport refused (dropped, never retried).
    pub datagram_reflect_send_errors: Option<f64>,
    pub datagram_reflect_ring_bypass_marked: Option<f64>,
    pub datagram_reflect_ring_bypass_refreshed: Option<f64>,
    pub datagram_reflect_ring_bypass_refused: Option<f64>,
    pub datagram_reflect_ring_bypass_expired: Option<f64>,
    pub datagram_reflect_ring_bypassed: Option<f64>,
    pub datagram_reflect_ring_direct_blocked: Option<f64>,
    pub datagram_reflect_ring_direct_errors: Option<f64>,
    pub datagram_reflect_ring_gso_fallback: Option<f64>,
    /// Native only, process-wide. Cross-connection UDP send batching
    /// (`WEBTRANSPORT_NATIVE_UDP_SEND_BATCH`): sendmmsg calls, datagrams sent
    /// through them, datagrams sent one at a time instead (unsupported shape
    /// or platform), `WouldBlock`s handed to a driver because the ring was
    /// full, datagrams dropped because the flusher was gone or a fallback
    /// WouldBlock, congestion drops admitted by the EAGAIN drop mode, send
    /// errors, the largest batch flushed, and transient drops (below). All
    /// zero while batching is off.
    pub udp_send_batch_calls: Option<f64>,
    pub udp_send_batch_messages: Option<f64>,
    pub udp_send_batch_fallback: Option<f64>,
    pub udp_send_batch_blocked: Option<f64>,
    pub udp_send_batch_dropped: Option<f64>,
    pub udp_send_batch_congestion_dropped: Option<f64>,
    pub udp_send_batch_oversized: Option<f64>,
    pub udp_send_batch_errors: Option<f64>,
    pub udp_send_batch_max_batch: Option<f64>,
    /// Datagrams the batched sender skipped after a transient send error
    /// (ENOBUFS, or an unreachable or refusing peer or route), counted as
    /// lost packets instead of ending the endpoint.
    pub udp_send_batch_transient_dropped: Option<f64>,
    /// Datagram read tasks the wtransport driver spawned in this process
    /// (0 when `WTRANSPORT_DATAGRAM_PUMP=0` selects the inline path), and how
    /// many are alive now. Process-wide, like the batch counters above.
    pub datagram_pumps_spawned: Option<f64>,
    pub datagram_pumps_live: Option<f64>,
    pub datagram_reflect_send_errors_by_reason: Option<ReflectSendErrorsSnapshot>,
    /// Native only. Receive-to-reflection duration. Present when any observation.
    pub datagram_reflect_hold: Option<HistogramSnapshot>,
    pub rate_limited_count: f64,
    pub limit_exceeded_count: f64,
    /// Native only. Streams whose slot was released by garbage collection
    /// because the application never read to the end, stopped or destroyed them.
    pub streams_abandoned: Option<f64>,
    /// Native only. Sessions the QUIC idle timeout ended.
    pub sessions_closed_by_idle: Option<f64>,
    /// Native only. Sessions this server ended itself on shutdown.
    pub sessions_closed_by_reap: Option<f64>,
    /// Native only. Every other way a session ended (peer close, transport error).
    pub sessions_closed_other: Option<f64>,
    /// Diagnostic count of unsettled N-API async operations owned by this
    /// server. Non-zero after `close()` resolves means the host event loop is
    /// still referenced by this addon.
    pub native_async_ops_pending: u32,
    pub sni_cert_selections: f64,
    pub default_cert_selections: f64,
    pub unknown_sni_rejected_count: f64,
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
    /// Native only. Stream sinks currently running (RFC_STREAM_SINK).
    pub sinks_active: Option<u32>,
    /// Native only. Cumulative drop-newest sink records lost, process-wide.
    pub sink_dropped_records: Option<f64>,
    /// Handshake latency, first Initial to CONNECT accepted. Present when any observation.
    pub handshake_latency: Option<HistogramSnapshot>,
    /// Datagram send enqueue latency. Present when any observation.
    pub datagram_enqueue_latency: Option<HistogramSnapshot>,
    /// Stream open latency (create_bidi/create_uni). Present when any observation.
    pub stream_open_latency: Option<HistogramSnapshot>,
    /// Native only. Connections that were live when this snapshot was taken and
    /// therefore contributed to the `quic_*` sums below.
    pub quic_sessions: Option<f64>,
    /// Native only. quinn transport counters summed over those live connections.
    /// A boundary sample, not a lifetime total: a closed session's counters are
    /// gone with it, so two boundaries may only be differenced across a window
    /// whose session set is stable. Together with the application's own receive
    /// tally these discriminate NIC-to-quinn loss (`quic_udp_datagrams_received`
    /// short of what the peer sent) from quinn-to-application loss
    /// (`quic_datagram_frames_received` short of what the app counted).
    pub quic_udp_datagrams_received: Option<f64>,
    pub quic_udp_datagrams_sent: Option<f64>,
    pub quic_datagram_frames_received: Option<f64>,
    pub quic_datagram_frames_sent: Option<f64>,
    pub quic_packets_sent: Option<f64>,
    pub quic_packets_lost: Option<f64>,
}

/// Process-wide native stream-handle counts used by post-close residency
/// diagnostics after the owning ServerHandle has been released.
#[napi(object)]
pub struct NativeStreamHandlesSnapshot {
    pub bidi_handles_live: u32,
    pub uni_send_handles_live: u32,
    pub uni_recv_handles_live: u32,
}

/// The QUIC flow-control snapshot a given limits JSON resolves to. Diagnostic
/// only: it reports what the transport would be configured with, so callers can
/// see whether an explicit window took effect or a derived one did.
#[napi(object)]
pub struct TransportWindowsSnapshot {
    pub stream_receive_window: f64,
    pub receive_window: f64,
    pub send_window: f64,
    pub datagram_channel_capacity: f64,
}

/// Real QUIC transport stats from quinn (wire-level, not facade tallies).
#[napi(object)]
pub struct QuicConnectionStats {
    pub rtt_ms: f64,
    /// UDP payload bytes sent/received on the connection (wire bytes).
    pub bytes_sent: f64,
    pub bytes_received: f64,
    /// QUIC packets sent/lost. `packets_received` is the legacy receive field:
    /// the pinned quinn release exposes received UDP datagrams, not a separate
    /// received QUIC-packet total, so it aliases `udp_datagrams_received`.
    pub packets_sent: f64,
    pub packets_received: f64,
    pub packets_lost: f64,
    /// Application DATAGRAM frames emitted/consumed by QUIC.
    pub datagram_frames_sent: f64,
    pub datagram_frames_received: f64,
    /// UDP datagrams emitted/consumed by QUIC. These remain distinct from
    /// application DATAGRAM frames because one UDP datagram can carry other
    /// frame classes and transport batching can change their relationship.
    pub udp_datagrams_sent: f64,
    pub udp_datagrams_received: f64,
    /// Current max datagram payload size for this path (None until known).
    pub max_datagram_size: Option<u32>,
    /// Inbound datagrams dropped before the application read them: the ones
    /// the transport evicted from its full receive buffer (the vendored
    /// quinn-proto's `datagrams_dropped`), plus, on a client session, the ones
    /// over its datagram budget. Read per call; nothing is counted per datagram.
    pub datagrams_dropped_incoming: f64,
}

fn quic_stats_from_snapshot(
    stats: &wtransport::quinn::ConnectionStats,
    max_datagram_size: Option<usize>,
) -> QuicConnectionStats {
    QuicConnectionStats {
        rtt_ms: stats.path.rtt.as_secs_f64() * 1000.0,
        bytes_sent: stats.udp_tx.bytes as f64,
        bytes_received: stats.udp_rx.bytes as f64,
        packets_sent: stats.path.sent_packets as f64,
        packets_received: stats.udp_rx.datagrams as f64,
        packets_lost: stats.path.lost_packets as f64,
        datagram_frames_sent: stats.frame_tx.datagram as f64,
        datagram_frames_received: stats.frame_rx.datagram as f64,
        udp_datagrams_sent: stats.udp_tx.datagrams as f64,
        udp_datagrams_received: stats.udp_rx.datagrams as f64,
        max_datagram_size: max_datagram_size.map(|n| n as u32),
        datagrams_dropped_incoming: stats.datagrams_dropped as f64,
    }
}

pub fn quic_stats_from_conn(conn: &wtransport::Connection) -> QuicConnectionStats {
    let stats = conn.quic_connection().stats();
    quic_stats_from_snapshot(&stats, conn.max_datagram_size())
}

#[napi(object)]
pub struct ServerTlsSnapshot {
    pub sni_server_names: Vec<String>,
    pub unknown_sni_policy: String,
}

#[napi(object)]
pub struct SessionMetricsSnapshot {
    pub datagrams_in: f64,
    pub datagrams_out: f64,
    pub streams_active: u32,
    pub queued_bytes: f64,
    /// This session's stream writes that waited to be admitted / failed at
    /// their own deadline; see `ServerMetricsSnapshot`.
    pub stream_write_wait_count: f64,
    pub stream_write_timeout_count: f64,
    /// Native only. This session's streams whose slot was released by garbage
    /// collection; see `ServerMetricsSnapshot::streams_abandoned`.
    pub streams_abandoned: Option<f64>,
    /// Native client only. Datagrams this session's sends queued (each send
    /// resolved) that the QUIC transport then dropped unsent, oldest first,
    /// to make room in its full datagram send buffer.
    pub datagrams_dropped_outgoing: Option<f64>,
    /// Native client only. Inbound datagrams this session dropped before the
    /// application read them: over its datagram budget, or evicted from the
    /// transport's full receive buffer.
    pub datagrams_dropped_incoming: Option<f64>,
}

/// Client pool metrics (debug/test). Present when allowPooling is used.
#[napi(object)]
pub struct ClientPoolMetricsSnapshot {
    pub hits: u32,
    pub misses: u32,
    pub evict_idle: u32,
    pub evict_broken: u32,
}

#[path = "metrics_quic.rs"]
mod quic;
pub use quic::QuicAggregate;

#[cfg(test)]
#[path = "metrics_tests.rs"]
mod tests;

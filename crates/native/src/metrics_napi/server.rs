//! The server's metrics object.

use super::{HistogramSnapshot, ReflectSendErrorsSnapshot};
use napi_derive::napi;

mod convert;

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

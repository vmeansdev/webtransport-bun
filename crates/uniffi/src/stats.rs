//! Counters of sessions and servers.

use crate::error::{Result, WebTransportError};
use crate::session::Session;
use webtransport_core::metrics::{
    HistogramSnapshot, QuicConnectionStats, ServerMetricsSnapshot, SessionMetricsSnapshot,
};

/// What passed through one session.
#[derive(Debug, Clone, uniffi::Record)]
pub struct SessionStats {
    pub datagrams_in: u64,
    pub datagrams_out: u64,
    pub streams_active: u64,
    pub queued_bytes: u64,
    /// Stream writes that had to wait, and those that waited too long.
    pub stream_write_waits: u64,
    pub stream_write_timeouts: u64,
    /// Client sessions only: datagrams dropped unsent by a full
    /// transport buffer, and received ones dropped unread.
    pub datagrams_dropped_outgoing: Option<u64>,
    pub datagrams_dropped_incoming: Option<u64>,
}

impl From<SessionMetricsSnapshot> for SessionStats {
    fn from(from: SessionMetricsSnapshot) -> Self {
        Self {
            datagrams_in: from.datagrams_in,
            datagrams_out: from.datagrams_out,
            streams_active: from.streams_active.into(),
            queued_bytes: from.queued_bytes,
            stream_write_waits: from.stream_write_wait_count,
            stream_write_timeouts: from.stream_write_timeout_count,
            datagrams_dropped_outgoing: from.datagrams_dropped_outgoing,
            datagrams_dropped_incoming: from.datagrams_dropped_incoming,
        }
    }
}

/// What the QUIC connection under a session counts. Pooled sessions share it.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ConnectionStats {
    pub rtt_ms: f64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub packets_sent: u64,
    pub packets_lost: u64,
    pub udp_datagrams_sent: u64,
    pub udp_datagrams_received: u64,
    pub datagram_frames_sent: u64,
    pub datagram_frames_received: u64,
    pub datagrams_dropped_incoming: u64,
}

impl From<QuicConnectionStats> for ConnectionStats {
    fn from(from: QuicConnectionStats) -> Self {
        Self {
            rtt_ms: from.rtt_ms,
            bytes_sent: from.bytes_sent,
            bytes_received: from.bytes_received,
            packets_sent: from.packets_sent,
            packets_lost: from.packets_lost,
            udp_datagrams_sent: from.udp_datagrams_sent,
            udp_datagrams_received: from.udp_datagrams_received,
            datagram_frames_sent: from.datagram_frames_sent,
            datagram_frames_received: from.datagram_frames_received,
            datagrams_dropped_incoming: from.datagrams_dropped_incoming,
        }
    }
}

/// How often something happened and how long it took together.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Latency {
    pub count: u64,
    pub seconds: f64,
}

impl From<HistogramSnapshot> for Latency {
    fn from(from: HistogramSnapshot) -> Self {
        Self {
            count: from.count,
            seconds: from.sum_secs,
        }
    }
}

/// What a server did since it started, and what it is doing now.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ServerStats {
    pub sessions_active: u64,
    /// The most sessions there were at once.
    pub sessions_peak: u64,
    pub handshakes_in_flight: u64,
    pub streams_active: u64,
    pub queued_bytes: u64,
    pub datagrams_in: u64,
    pub datagrams_out: u64,
    /// Received datagrams that were dropped, for any reason, and why.
    pub datagrams_dropped: u64,
    pub datagrams_dropped_rate_limited: u64,
    pub datagrams_dropped_too_large: u64,
    pub datagrams_dropped_queue_global: u64,
    pub datagrams_dropped_queue_session: u64,
    pub datagrams_dropped_transport_buffer: u64,
    /// Sends of datagrams that had to wait, and those that waited too long.
    pub datagram_send_waits: u64,
    pub datagram_send_timeouts: u64,
    pub stream_write_waits: u64,
    pub stream_write_timeouts: u64,
    pub mirror_calls: u64,
    pub mirror_targets: u64,
    /// Refusals by a rate limit and by another limit.
    pub rate_limited: u64,
    pub limit_exceeded: u64,
    pub sessions_closed_by_idle: u64,
    /// Sessions this server ended when it closed.
    pub sessions_closed_by_server: u64,
    pub sessions_closed_other: u64,
    pub sni_cert_selections: u64,
    pub default_cert_selections: u64,
    pub unknown_sni_rejections: u64,
    pub handshake_latency: Latency,
    pub datagram_send_latency: Latency,
    pub stream_open_latency: Latency,
    /// Sums over the connections that are open now.
    pub open_udp_datagrams_received: u64,
    pub open_udp_datagrams_sent: u64,
    pub open_datagram_frames_received: u64,
    pub open_datagram_frames_sent: u64,
    pub open_packets_sent: u64,
    pub open_packets_lost: u64,
}

impl From<ServerMetricsSnapshot> for ServerStats {
    fn from(from: ServerMetricsSnapshot) -> Self {
        Self {
            sessions_active: from.sessions_active.into(),
            sessions_peak: from.session_high_water,
            handshakes_in_flight: from.handshakes_in_flight.into(),
            streams_active: from.streams_active.into(),
            queued_bytes: from.queued_bytes_global,
            datagrams_in: from.datagrams_in,
            datagrams_out: from.datagrams_out,
            datagrams_dropped: from.datagrams_dropped,
            datagrams_dropped_rate_limited: from.datagrams_dropped_rate_limited,
            datagrams_dropped_too_large: from.datagrams_dropped_too_large,
            datagrams_dropped_queue_global: from.datagrams_dropped_queue_global,
            datagrams_dropped_queue_session: from.datagrams_dropped_queue_session,
            datagrams_dropped_transport_buffer: from.datagrams_dropped_transport_buffer,
            datagram_send_waits: from.backpressure_wait_count,
            datagram_send_timeouts: from.backpressure_timeout_count,
            stream_write_waits: from.stream_write_wait_count,
            stream_write_timeouts: from.stream_write_timeout_count,
            mirror_calls: from.datagram_mirror_calls,
            mirror_targets: from.datagram_mirror_targets,
            rate_limited: from.rate_limited_count,
            limit_exceeded: from.limit_exceeded_count,
            sessions_closed_by_idle: from.sessions_closed_by_idle,
            sessions_closed_by_server: from.sessions_closed_by_reap,
            sessions_closed_other: from.sessions_closed_other,
            sni_cert_selections: from.sni_cert_selections,
            default_cert_selections: from.default_cert_selections,
            unknown_sni_rejections: from.unknown_sni_rejected_count,
            handshake_latency: from.handshake_latency.into(),
            datagram_send_latency: from.datagram_enqueue_latency.into(),
            stream_open_latency: from.stream_open_latency.into(),
            open_udp_datagrams_received: from.quic.udp_datagrams_received,
            open_udp_datagrams_sent: from.quic.udp_datagrams_sent,
            open_datagram_frames_received: from.quic.datagram_frames_received,
            open_datagram_frames_sent: from.quic.datagram_frames_sent,
            open_packets_sent: from.quic.packets_sent,
            open_packets_lost: from.quic.packets_lost,
        }
    }
}

#[uniffi::export]
impl Session {
    pub fn stats(&self) -> SessionStats {
        self.core.metrics_snapshot().into()
    }

    /// Throws `SessionClosed` once the session is over.
    pub fn connection_stats(&self) -> Result<ConnectionStats> {
        let stats = self.core.connection_stats();
        let over = || WebTransportError::wire("E_SESSION_CLOSED");
        Ok(stats.ok_or_else(over)?.into())
    }
}

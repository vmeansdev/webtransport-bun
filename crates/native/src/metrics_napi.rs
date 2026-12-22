//! The metrics objects JavaScript receives. JavaScript has no unsigned 64-bit
//! number, so counters cross as doubles.

use crate::metrics as core;
use napi_derive::napi;

mod server;

pub(crate) use server::ServerMetricsSnapshot;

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

impl From<core::HistogramSnapshot> for HistogramSnapshot {
    fn from(core: core::HistogramSnapshot) -> Self {
        let core::HistogramSnapshot {
            le,
            cumulative_count,
            count,
            sum_secs,
        } = core;
        Self {
            le,
            cumulative_count: cumulative_count.into_iter().map(|n| n as f64).collect(),
            count: count as f64,
            sum_secs,
        }
    }
}

#[napi(object)]
pub struct ReflectSendErrorsSnapshot {
    pub not_connected: f64,
    pub unsupported_by_peer: f64,
    pub too_large: f64,
}

impl From<core::ReflectSendErrorsSnapshot> for ReflectSendErrorsSnapshot {
    fn from(core: core::ReflectSendErrorsSnapshot) -> Self {
        let core::ReflectSendErrorsSnapshot {
            not_connected,
            unsupported_by_peer,
            too_large,
        } = core;
        Self {
            not_connected: not_connected as f64,
            unsupported_by_peer: unsupported_by_peer as f64,
            too_large: too_large as f64,
        }
    }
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

impl From<core::QuicConnectionStats> for QuicConnectionStats {
    fn from(core: core::QuicConnectionStats) -> Self {
        let core::QuicConnectionStats {
            rtt_ms,
            bytes_sent,
            bytes_received,
            packets_sent,
            packets_received,
            packets_lost,
            datagram_frames_sent,
            datagram_frames_received,
            udp_datagrams_sent,
            udp_datagrams_received,
            max_datagram_size,
            datagrams_dropped_incoming,
        } = core;
        Self {
            rtt_ms,
            bytes_sent: bytes_sent as f64,
            bytes_received: bytes_received as f64,
            packets_sent: packets_sent as f64,
            packets_received: packets_received as f64,
            packets_lost: packets_lost as f64,
            datagram_frames_sent: datagram_frames_sent as f64,
            datagram_frames_received: datagram_frames_received as f64,
            udp_datagrams_sent: udp_datagrams_sent as f64,
            udp_datagrams_received: udp_datagrams_received as f64,
            max_datagram_size,
            datagrams_dropped_incoming: datagrams_dropped_incoming as f64,
        }
    }
}

#[napi(object)]
pub struct ServerTlsSnapshot {
    pub sni_server_names: Vec<String>,
    pub unknown_sni_policy: String,
}

impl From<core::ServerTlsSnapshot> for ServerTlsSnapshot {
    fn from(core: core::ServerTlsSnapshot) -> Self {
        let core::ServerTlsSnapshot {
            sni_server_names,
            unknown_sni_policy,
        } = core;
        Self {
            sni_server_names,
            unknown_sni_policy,
        }
    }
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

impl From<core::SessionMetricsSnapshot> for SessionMetricsSnapshot {
    fn from(core: core::SessionMetricsSnapshot) -> Self {
        let core::SessionMetricsSnapshot {
            datagrams_in,
            datagrams_out,
            streams_active,
            queued_bytes,
            stream_write_wait_count,
            stream_write_timeout_count,
            streams_abandoned,
            datagrams_dropped_outgoing,
            datagrams_dropped_incoming,
        } = core;
        Self {
            datagrams_in: datagrams_in as f64,
            datagrams_out: datagrams_out as f64,
            streams_active,
            queued_bytes: queued_bytes as f64,
            stream_write_wait_count: stream_write_wait_count as f64,
            stream_write_timeout_count: stream_write_timeout_count as f64,
            streams_abandoned: Some(streams_abandoned as f64),
            datagrams_dropped_outgoing: datagrams_dropped_outgoing.map(|n| n as f64),
            datagrams_dropped_incoming: datagrams_dropped_incoming.map(|n| n as f64),
        }
    }
}

/// Client pool metrics (debug/test). Present when allowPooling is used.
#[napi(object)]
pub struct ClientPoolMetricsSnapshot {
    pub hits: u32,
    pub misses: u32,
    pub evict_idle: u32,
    pub evict_broken: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_snapshot_crosses_with_every_group_in_its_own_field() {
        let js: ServerMetricsSnapshot = core::ServerMetricsSnapshot {
            now_ms: 1.5,
            datagrams_in: 1 << 40,
            datagrams_dropped_too_large: 3,
            sinks_active: 4,
            datagram_reflect_send_errors_by_reason: core::ReflectSendErrorsSnapshot {
                not_connected: 5,
                unsupported_by_peer: 6,
                too_large: 7,
            },
            handshake_latency: core::HistogramSnapshot {
                le: vec![0.5],
                cumulative_count: vec![8],
                count: 9,
                sum_secs: 10.25,
            },
            quic: core::QuicAggregate {
                sessions: 11,
                udp_datagrams_received: 12,
                udp_datagrams_sent: 13,
                datagram_frames_received: 14,
                datagram_frames_sent: 15,
                packets_sent: 16,
                packets_lost: 17,
            },
            ..Default::default()
        }
        .into();
        assert_eq!(js.now_ms, 1.5);
        assert_eq!(js.datagrams_in, 1_099_511_627_776.0);
        assert_eq!(js.datagrams_dropped_too_large, Some(3.0));
        assert_eq!(js.sinks_active, Some(4));
        let reasons = js.datagram_reflect_send_errors_by_reason.unwrap();
        assert_eq!(
            [
                reasons.not_connected,
                reasons.unsupported_by_peer,
                reasons.too_large
            ],
            [5.0, 6.0, 7.0]
        );
        let latency = js.handshake_latency.unwrap();
        assert_eq!(latency.le, [0.5]);
        assert_eq!(latency.cumulative_count, [8.0]);
        assert_eq!((latency.count, latency.sum_secs), (9.0, 10.25));
        assert!(js.datagram_reflect_hold.is_none());
        assert_eq!(
            [
                js.quic_sessions,
                js.quic_udp_datagrams_received,
                js.quic_udp_datagrams_sent,
                js.quic_datagram_frames_received,
                js.quic_datagram_frames_sent,
                js.quic_packets_sent,
                js.quic_packets_lost,
            ],
            [11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0].map(Some)
        );
    }
}

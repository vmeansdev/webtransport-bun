//! Counters of sessions and servers, as structs and as Prometheus text.

use crate::buffer::{Held, wt_buf};
use crate::config::wt_str;
use crate::engine::{EngineObject, wt_engine};
use crate::fault::{Fault, WT_E_SESSION_CLOSED, gives, wt_error};
use crate::handles;
use crate::raw::{self, Out, export};
use crate::server::{get as server_of, wt_server};
use crate::session::{get as session_of, wt_session};
use webtransport_core::metrics::{
    HistogramSnapshot, QuicConnectionStats, ServerMetricsSnapshot, SessionMetricsSnapshot,
};
use webtransport_core::prometheus::prometheus_text;

/// What passed through one session.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_session_stats {
    pub datagrams_in: u64,
    pub datagrams_out: u64,
    pub streams_active: u64,
    pub queued_bytes: u64,
    /// Stream writes that had to wait, and those that waited too long.
    pub stream_write_waits: u64,
    pub stream_write_timeouts: u64,
    /// Client sessions only, else 0: datagrams dropped unsent by a full
    /// transport buffer, and received ones dropped unread.
    pub datagrams_dropped_outgoing: u64,
    pub datagrams_dropped_incoming: u64,
}

impl From<SessionMetricsSnapshot> for wt_session_stats {
    fn from(from: SessionMetricsSnapshot) -> Self {
        Self {
            datagrams_in: from.datagrams_in,
            datagrams_out: from.datagrams_out,
            streams_active: from.streams_active.into(),
            queued_bytes: from.queued_bytes,
            stream_write_waits: from.stream_write_wait_count,
            stream_write_timeouts: from.stream_write_timeout_count,
            datagrams_dropped_outgoing: from.datagrams_dropped_outgoing.unwrap_or(0),
            datagrams_dropped_incoming: from.datagrams_dropped_incoming.unwrap_or(0),
        }
    }
}

/// What the QUIC connection under a session counts. Pooled sessions share it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_connection_stats {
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

impl From<QuicConnectionStats> for wt_connection_stats {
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

/// How often something happened and how long it took together. The buckets are
/// in `wt_server_prometheus`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_latency {
    pub count: u64,
    pub seconds: f64,
}

impl From<HistogramSnapshot> for wt_latency {
    fn from(from: HistogramSnapshot) -> Self {
        Self {
            count: from.count,
            seconds: from.sum_secs,
        }
    }
}

/// What a server did since it started, and what it is doing now.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_server_stats {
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
    pub handshake_latency: wt_latency,
    pub datagram_send_latency: wt_latency,
    pub stream_open_latency: wt_latency,
    /// Sums over the connections that are open now.
    pub open_udp_datagrams_received: u64,
    pub open_udp_datagrams_sent: u64,
    pub open_datagram_frames_received: u64,
    pub open_datagram_frames_sent: u64,
    pub open_packets_sent: u64,
    pub open_packets_lost: u64,
}

impl From<ServerMetricsSnapshot> for wt_server_stats {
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

/// Shared connections of `allow_pooling` clients.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_pool_stats {
    /// Sessions that joined a connection.
    pub hits: u64,
    /// Sessions that had to make one.
    pub misses: u64,
    /// Connections dropped because nobody used them.
    pub evicted_idle: u64,
    /// Connections dropped because they had failed.
    pub evicted_broken: u64,
}

/// A label on every line of the Prometheus text.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_label {
    pub name: wt_str,
    pub value: wt_str,
}

export! {
    /// Fills in `out`, a `wt_session_stats` of `out_size` bytes.
    fn wt_session_get_stats(session: wt_session, out: *mut wt_session_stats, out_size: usize) {
        let stats = session_of(session)?.0.metrics_snapshot().into();
        // SAFETY: the header's contract for `out`.
        unsafe { raw::write_sized(out, out_size, stats) }
    }

    /// Fills in `out`, a `wt_connection_stats` of `out_size` bytes.
    /// `WT_E_SESSION_CLOSED` once the session is over.
    fn wt_session_get_connection_stats(session: wt_session, out: *mut wt_connection_stats, out_size: usize) {
        let stats = session_of(session)?.0.connection_stats();
        let stats = stats.ok_or_else(|| Fault::bare(WT_E_SESSION_CLOSED))?.into();
        // SAFETY: the header's contract for `out`.
        unsafe { raw::write_sized(out, out_size, stats) }
    }

    /// Fills in `out`, a `wt_pool_stats` of `out_size` bytes.
    fn wt_engine_get_pool_stats(engine: wt_engine, out: *mut wt_pool_stats, out_size: usize) {
        let from = handles::get::<EngineObject>(engine)?;
        let from = from.core.state().client_pool.metrics();
        let stats = wt_pool_stats {
            hits: from.hits,
            misses: from.misses,
            evicted_idle: from.evict_idle,
            evicted_broken: from.evict_broken,
        };
        // SAFETY: the header's contract for `out`.
        unsafe { raw::write_sized(out, out_size, stats) }
    }

    /// Fills in `out`, a `wt_server_stats` of `out_size` bytes.
    fn wt_server_get_stats(server: wt_server, out: *mut wt_server_stats, out_size: usize) {
        let stats = server_of(server)?.core.metrics_snapshot()?.into();
        // SAFETY: the header's contract for `out`.
        unsafe { raw::write_sized(out, out_size, stats) }
    }

    /// The server's metrics as Prometheus text, in a buffer of one item. Each
    /// name starts with `prefix`, or with `webtransport_` if that is empty.
    /// Null if it fails.
    fn wt_server_prometheus(server: wt_server, prefix: *const u8, prefix_len: usize, labels: *const wt_label, label_count: usize, error: Out<'_, wt_error>) -> Option<Box<wt_buf>> {
        gives(error, || {
        let server = server_of(server)?;
        // SAFETY: the header's contract for `prefix`.
        let prefix = match unsafe { raw::text(prefix, prefix_len) }? {
            "" => "webtransport_",
            prefix => prefix,
        };
        // SAFETY: the header's contract for `labels`.
        let labels = unsafe { raw::array(labels, label_count) }?
            .iter()
            .map(|label| {
                // SAFETY: the same contract.
                let name = unsafe { label.name.text() }?;
                // SAFETY: the same contract.
                let value = unsafe { label.value.text() }?;
                Ok((name, value))
            })
            .collect::<Result<Vec<_>, Fault>>()?;
        let text = prometheus_text(&server.core.metrics_snapshot()?, prefix, &labels);
        Ok(Some(Box::new(wt_buf::new(Held::Texts(vec![text])))))
        })
    }
}

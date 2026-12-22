//! Atomic server metrics for Phase 4.3.1. Updated by wtransport accept/session logic.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Notify;

use super::histogram::{self, LatencyHistogram};
use super::metrics::HistogramSnapshot;

/// Result of a global+session queued-bytes reservation.
///
/// Recv ingest maps `Global`/`Session` onto datagram drop reasons. The send
/// path treats both as “not reserved yet” and waits — it must not count as
/// `datagrams_dropped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReserveQueuedBytes {
    Ok,
    Global,
    Session,
}

impl ReserveQueuedBytes {
    pub fn is_ok(self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// Why one inbound datagram was dropped at ingest. Handshake/stream rate-limit
/// rejects use `rate_limited_count` only and must not appear here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramDropReason {
    RateLimited,
    TooLarge,
    QueueGlobal,
    QueueSession,
}

/// Why one reflected reply was refused by the transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflectSendErrorReason {
    NotConnected,
    UnsupportedByPeer,
    TooLarge,
}

/// Logged once per server, on the first stream counted in `streams_abandoned`.
pub(crate) const ABANDONED_STREAM_WARNING: &str = "a stream was released by garbage collection: \
the application never read it to the end, stopped it or destroyed it, so it held a stream slot \
until then (counted in streamsAbandoned)";

#[derive(Default)]
pub struct ServerMetrics {
    pub sessions_active: AtomicU64,
    pub session_reservations: AtomicU64,
    pub session_high_water: AtomicU64,
    pub session_cap_refusals: AtomicU64,
    pub handshakes_in_flight: AtomicU64,
    pub streams_active: AtomicU64,
    pub session_tasks_active: AtomicU64,
    pub stream_tasks_active: AtomicU64,
    /// The endpoint accept loop, which lives as long as the server does. Kept
    /// separate so per-session drain checks are not permanently offset by it.
    /// Abort removes handles before cancellation completes. Shutdown also
    /// waits for this private owner gauge to drop to zero.
    pub accept_tasks_active: AtomicU64,
    pub datagrams_in: AtomicU64,
    pub datagrams_out: AtomicU64,
    pub datagrams_dropped: AtomicU64,
    pub datagrams_dropped_rate_limited: AtomicU64,
    pub datagrams_dropped_too_large: AtomicU64,
    pub datagrams_dropped_queue_global: AtomicU64,
    pub datagrams_dropped_queue_session: AtomicU64,
    /// Received datagrams quinn evicted from a full receive buffer, folded in
    /// whenever a snapshot reads the live sessions and once more when each
    /// session ends; see `fold_transport_buffer_drops`.
    pub datagrams_dropped_transport_buffer: AtomicU64,
    pub datagrams_skipped_queue_full: AtomicU64,
    pub queued_bytes_global: AtomicU64,
    /// Stream bytes queued for sending, across sessions. Kept apart from
    /// `queued_bytes_global` so queued sends cannot starve receives; the
    /// snapshot reports the sum.
    pub queued_bytes_global_send: AtomicU64,
    pub backpressure_wait_count: AtomicU64,
    pub backpressure_timeout_count: AtomicU64,
    /// Stream writes, across sessions, that had to wait to be admitted:
    /// counted once per write. See `SessionMetrics::stream_write_wait_count`.
    pub stream_write_wait_count: AtomicU64,
    /// Stream writes, across sessions, that failed at their own deadline with
    /// `E_BACKPRESSURE_TIMEOUT`.
    pub stream_write_timeout_count: AtomicU64,
    /// Datagram sends that could not be served synchronously and had to take
    /// the parking N-API path. Every one of those hands JavaScript a promise
    /// backed by a ThreadsafeFunction — a host event-loop reference — so this
    /// counter is how exposed a server is to that class, not a latency metric.
    pub datagram_sends_async: AtomicU64,
    /// Mirror (one-payload-to-many-sessions) calls this server has served.
    ///
    /// Deliberately not folded into `datagram_sends_async`: the mirror hands
    /// JavaScript no promise, and that counter's meaning is host-loop exposure.
    /// A new send path invisible to its own meter is the defect these two exist
    /// to avoid.
    pub datagram_mirror_calls: AtomicU64,
    /// Targets those calls *attempted*. Delivery is per-session `datagrams_out`,
    /// which the mirror increments exactly as every other send path does, so a
    /// mirrored datagram is indistinguishable from a looped one there.
    pub datagram_mirror_targets: AtomicU64,
    /// `sendDatagramMirrorPaced()` calls this server has served.
    ///
    /// Its own meter rather than a share of `datagram_mirror_calls`: the two
    /// paths report different things — one delivery, one admission — and a
    /// counter that summed them would name neither.
    pub datagram_mirror_paced_calls: AtomicU64,
    /// Targets those calls *offered to admission*, so
    /// `offered - pacer.admittedTargets` is the pacer's `refusedTargets`.
    /// Delivery stays per-session `datagrams_out`, as on every other send path.
    pub datagram_mirror_paced_targets: AtomicU64,
    /// Datagrams the per-server reflector matched, whatever the send did.
    pub datagram_reflect_hits: AtomicU64,
    /// Reflected replies quinn accepted. Delivery stays per-session `datagrams_out`.
    pub datagram_reflect_sent: AtomicU64,
    /// Reflected replies dropped because the sender-thread queue was full.
    pub datagram_reflect_queue_full: AtomicU64,
    /// Reflected replies quinn refused, total and by reason. Never retried:
    /// the receive task must not park on a send.
    pub datagram_reflect_send_errors: AtomicU64,
    pub datagram_reflect_send_not_connected: AtomicU64,
    pub datagram_reflect_send_unsupported: AtomicU64,
    pub datagram_reflect_send_too_large: AtomicU64,
    /// Receive-to-reflection duration for every match.
    pub datagram_reflect_hold: LatencyHistogram,
    /// Wakes datagram senders competing for this server instance's global byte budget.
    pub(crate) datagram_capacity_notify: Arc<Notify>,
    /// Global stream slots can be released by a different session.
    pub(crate) stream_capacity_notify: Arc<Notify>,
    /// Sessions whose stream writes wait for the global send half, in the
    /// order they first waited.
    pub(crate) stream_send_line: crate::client_stream::ServerSendLine,
    pub rate_limited_count: AtomicU64,
    pub limit_exceeded_count: AtomicU64,
    /// Streams whose slot came back only when the garbage collector finalised
    /// a stream the application never read to the end, stopped or destroyed.
    pub streams_abandoned: AtomicU64,
    /// Where the first abandoned-stream warning goes; set once at server start.
    // Weak, so this never keeps the log channel open past the server's close.
    abandoned_stream_log: std::sync::OnceLock<tokio::sync::mpsc::WeakSender<crate::LogEvent>>,
    /// The UDP socket the endpoint wrapped, which `close()` waits for.
    pub(crate) udp_socket: Arc<crate::socket_witness::SocketWitness>,
    /// Ends the endpoint driver some time after a close, so it frees that socket.
    pub(crate) endpoint_cut: Arc<crate::endpoint_cut::EndpointCut>,
    /// Sessions the QUIC idle timeout ended — the peer stopped speaking and
    /// never came back.
    pub sessions_closed_by_idle: AtomicU64,
    /// Sessions this server ended itself on shutdown.
    pub sessions_closed_by_reap: AtomicU64,
    /// Sessions that ended with some other application close code — the peer
    /// closing, or a local close carrying a code. Kept so reaped-vs-lost is
    /// read against the rest of the classified closes, not against a total.
    pub sessions_closed_other: AtomicU64,
    pub handshake_histogram: LatencyHistogram,
    pub datagram_enqueue_histogram: LatencyHistogram,
    pub stream_open_histogram: LatencyHistogram,
}

impl ServerMetrics {}

mod counters;
mod snapshot;

#[cfg(test)]
#[path = "server_metrics_tests.rs"]
mod tests;

/// Runs between a reservation's charge on the global budget and the one on its
/// session, where a test can stand in for another session racing it. Nothing
/// outside tests.
#[inline]
pub(crate) fn after_global_charge() {
    #[cfg(test)]
    if let Some(race) = AFTER_GLOBAL_CHARGE.take() {
        race();
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_GLOBAL_CHARGE: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

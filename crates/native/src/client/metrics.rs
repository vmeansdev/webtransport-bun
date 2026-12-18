//! Per-client-session metrics and channel request type aliases.

use crate::client_stream::{
    ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle, StreamKind,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::oneshot;

/// Per-client-session atomic metrics.
#[derive(Default)]
pub struct ClientMetrics {
    pub datagrams_in: AtomicU64,
    pub datagrams_out: AtomicU64,
    pub streams_active: AtomicU64,
    /// Open bidi streams in either direction, checked against
    /// `limits.max_streams_per_session_bidi`.
    pub streams_bidi_active: AtomicU64,
    /// Open uni streams in either direction, checked against
    /// `limits.max_streams_per_session_uni`.
    pub streams_uni_active: AtomicU64,
    /// Bytes charged to the datagram budget.
    pub queued_bytes: AtomicU64,
    /// Inbound datagrams dropped because they exceeded the channel or byte limit.
    /// `getStats().datagrams.droppedIncoming` adds the transport's.
    pub datagrams_dropped: AtomicU64,
    /// The counters this session's stream budgets charge.
    pub(crate) stream_budget: Arc<crate::session_registry::SessionMetrics>,
    /// Streams whose slot came back only when the garbage collector finalised
    /// a stream the application never read to the end, stopped or destroyed.
    pub streams_abandoned: AtomicU64,
    /// Datagrams this session's sends queued that the transport then dropped
    /// unsent, oldest first, from its full datagram send buffer: the last
    /// value read from the connection (`latch_transport_drops`).
    pub datagrams_dropped_outgoing: AtomicU64,
    /// Inbound datagrams the transport evicted from its full receive buffer
    /// before this session read them: the last value read from the
    /// connection (`latch_transport_drops`).
    pub datagrams_dropped_incoming_transport: AtomicU64,
    /// Where this session's log events go; `None` without a log callback.
    pub(crate) log: Option<Arc<crate::client_log::ClientLog>>,
}

impl ClientMetrics {
    pub(crate) fn log(&self, event: crate::client_log::ClientLogEvent<'_>) {
        if let Some(log) = &self.log {
            log.emit(event);
        }
    }

    /// What `metricsSnapshot().queuedBytes` reports: the datagram budget plus
    /// the stream budget in both directions, as a server session sums its own.
    pub(crate) fn queued_bytes_total(&self) -> u64 {
        self.queued_bytes.load(Ordering::Relaxed)
            + self.stream_budget.queued_bytes.load(Ordering::Relaxed)
            + self.stream_budget.queued_bytes_send.load(Ordering::Relaxed)
    }

    /// Read the connection's datagram evictions (the vendored quinn-proto's
    /// `datagrams_dropped_outgoing` and `datagrams_dropped`) into
    /// `datagrams_dropped_outgoing` and `datagrams_dropped_incoming_transport`,
    /// which keep the last value once the connection is gone.
    pub(crate) fn latch_transport_drops(&self, conn: &wtransport::Connection) {
        let stats = conn.quic_connection().stats();
        self.datagrams_dropped_outgoing
            .fetch_max(stats.datagrams_dropped_outgoing, Ordering::Relaxed);
        self.datagrams_dropped_incoming_transport
            .fetch_max(stats.datagrams_dropped, Ordering::Relaxed);
    }

    /// Every inbound datagram this session dropped before the application
    /// read it: over the datagram budget, or evicted by the transport.
    pub(crate) fn datagrams_dropped_incoming(&self) -> u64 {
        self.datagrams_dropped.load(Ordering::Relaxed)
            + self
                .datagrams_dropped_incoming_transport
                .load(Ordering::Relaxed)
    }

    /// Count a stream slot released by garbage collection, and warn on the
    /// first one of the session, as the server does for its own.
    pub(crate) fn record_stream_abandoned(&self) {
        if self.streams_abandoned.fetch_add(1, Ordering::Relaxed) == 0 {
            self.log(crate::client_log::ClientLogEvent::StreamAbandoned);
        }
    }

    /// Counts a new stream against the session caps, or refuses it. Opens and
    /// accepts run on separate tasks, so the check and the increment are one
    /// compare-and-swap: two racing streams can never both take the last slot.
    pub(crate) fn try_admit_stream(&self, kind: StreamKind, cap: u64) -> bool {
        let counter = match kind {
            StreamKind::Bidi => &self.streams_bidi_active,
            StreamKind::Uni => &self.streams_uni_active,
        };
        let admitted = counter
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < cap).then_some(n + 1)
            })
            .is_ok();
        if admitted {
            self.streams_active.fetch_add(1, Ordering::Relaxed);
        }
        admitted
    }
}

pub(super) enum ConnectResult {
    Ok(String),
    Err(String),
}

/// Client session closed event for JS callback.
#[derive(Clone, Debug)]
pub struct ClientSessionClosed {
    pub id: String,
    pub code: Option<u32>,
    pub reason: Option<String>,
}

/// Request to open a bidi stream. Response sent via oneshot.
pub(super) type OpenBiReq =
    oneshot::Sender<std::result::Result<ClientBidiStreamHandle, crate::error::WtError>>;
pub(super) type OpenUniReq =
    oneshot::Sender<std::result::Result<ClientUniSendHandle, crate::error::WtError>>;
pub(super) type AcceptBiReq =
    oneshot::Sender<std::result::Result<ClientBidiStreamHandle, crate::error::AcceptRefusal>>;
pub(super) type AcceptUniReq =
    oneshot::Sender<std::result::Result<ClientUniRecvHandle, crate::error::AcceptRefusal>>;

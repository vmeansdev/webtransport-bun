//! Session registry mapping session IDs to live session state.
//!
//! Used by SessionHandle to send/recv datagrams and streams via the wtransport Connection.
//! Sessions are removed when the connection closes.

use dashmap::DashMap;
use once_cell::sync::Lazy;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::{mpsc, oneshot, Mutex, Notify};
use tokio::time::Instant;
use wtransport::Connection;

use crate::client_stream::{ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle};
use crate::server_metrics::ServerMetrics;

/// Per-session metrics for `metricsSnapshot()` and per-session stream caps.
#[derive(Default)]
pub struct SessionMetrics {
    pub datagrams_in: AtomicU64,
    pub datagrams_out: AtomicU64,
    pub streams_bidi_active: AtomicU64,
    pub streams_uni_active: AtomicU64,
    pub queued_bytes: AtomicU64,
    /// Stream bytes this session has queued for sending; see
    /// `ServerMetrics::queued_bytes_global_send`.
    pub queued_bytes_send: AtomicU64,
    /// This session's share of `ServerMetrics::streams_abandoned`.
    pub streams_abandoned: AtomicU64,
}

impl SessionMetrics {
    pub fn streams_active(&self) -> u64 {
        self.streams_bidi_active.load(Ordering::Relaxed)
            + self.streams_uni_active.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramCapacityError {
    Closed,
    Timeout,
}

/// Reserve datagram queue credit without losing capacity or lifecycle wakes.
pub async fn reserve_datagram_capacity(
    metrics: &Arc<ServerMetrics>,
    session_metrics: &Arc<SessionMetrics>,
    session_notify: &Arc<Notify>,
    lifecycle_closed: &Arc<AtomicBool>,
    limits: &crate::limits::Limits,
    reserved: u64,
    deadline: Instant,
) -> std::result::Result<(), DatagramCapacityError> {
    loop {
        let session_notified = session_notify.notified();
        tokio::pin!(session_notified);
        session_notified.as_mut().enable();
        let owner_notified = metrics.datagram_capacity_notify.notified();
        tokio::pin!(owner_notified);
        owner_notified.as_mut().enable();

        if lifecycle_closed.load(Ordering::Acquire) {
            return Err(DatagramCapacityError::Closed);
        }

        if metrics
            .try_reserve_queued_bytes_with_session(
                &session_metrics.queued_bytes,
                reserved,
                limits.max_queued_bytes_global,
                limits.max_queued_bytes_per_session,
            )
            .is_ok()
        {
            if lifecycle_closed.load(Ordering::Acquire) {
                metrics.release_datagram_capacity(
                    &session_metrics.queued_bytes,
                    session_notify,
                    reserved,
                );
                return Err(DatagramCapacityError::Closed);
            }
            return Ok(());
        }

        metrics
            .backpressure_wait_count
            .fetch_add(1, Ordering::Relaxed);

        let now = Instant::now();
        if now >= deadline {
            metrics
                .backpressure_timeout_count
                .fetch_add(1, Ordering::Relaxed);
            return Err(DatagramCapacityError::Timeout);
        }

        let remain = deadline.saturating_duration_since(now);
        if tokio::time::timeout(remain, async {
            tokio::select! {
                _ = &mut session_notified => {},
                _ = &mut owner_notified => {},
            }
        })
        .await
        .is_err()
        {
            if lifecycle_closed.load(Ordering::Acquire) {
                return Err(DatagramCapacityError::Closed);
            }
            metrics
                .backpressure_timeout_count
                .fetch_add(1, Ordering::Relaxed);
            return Err(DatagramCapacityError::Timeout);
        }
    }
}

/// Channel capacity for datagrams per session (bounded to prevent unbounded buffering).
pub(crate) const DGRAM_CHANNEL_CAPACITY: usize = 2048;
const STREAM_ACCEPT_CAPACITY: usize = 256;

/// Request to create a bidi stream. Response via oneshot.
pub type CreateBiReq = oneshot::Sender<std::result::Result<ClientBidiStreamHandle, String>>;
/// Request to create a uni stream. Response via oneshot.
pub type CreateUniReq = oneshot::Sender<std::result::Result<ClientUniSendHandle, String>>;

/// Live state for an open session.
pub struct SessionState {
    /// Owning server instance id for isolated shutdown/rotation.
    pub owner_server_id: u64,
    /// Connection handle for sending datagrams and opening streams.
    pub conn: Connection,
    /// Receiver for datagrams forwarded from the connection.
    pub dgram_rx: Arc<Mutex<mpsc::Receiver<DatagramSlot>>>,
    /// Server metrics (for datagrams_out when send_datagram succeeds).
    pub metrics: Arc<ServerMetrics>,
    /// Per-session metrics for stream caps and metricsSnapshot.
    pub session_metrics: Arc<SessionMetrics>,
    /// Receiver for accepted bidi streams (forwarded from accept loop).
    pub bidi_accept_rx: Arc<Mutex<mpsc::Receiver<Box<ClientBidiStreamHandle>>>>,
    /// Receiver for accepted uni streams.
    pub uni_accept_rx: Arc<Mutex<mpsc::Receiver<Box<ClientUniRecvHandle>>>>,
    /// Sender for create-bidi requests.
    pub create_bi_tx: mpsc::Sender<CreateBiReq>,
    /// Sender for create-uni requests.
    pub create_uni_tx: mpsc::Sender<CreateUniReq>,
    /// Notifies waiters when stream capacity may have changed.
    pub stream_capacity_notify: Arc<Notify>,
    /// Notifies waiters when datagram queued-byte capacity or lifecycle may have changed.
    pub datagram_capacity_notify: Arc<Notify>,
    /// Wakes datagram readers when the session closes, and nothing else.
    ///
    /// Deliberately not `datagram_capacity_notify`: that one fires on every
    /// send-capacity release, so a parked reader sharing it would wake and
    /// re-arm proportionally to the send rate on the datagram hot path.
    pub datagram_lifecycle_notify: Arc<Notify>,
    /// Sticky lifecycle state closes the lost-wake window around registry removal.
    pub datagram_lifecycle_closed: Arc<AtomicBool>,
    /// Native-only direct-consume state for accepted bidi streams.
    pub bidi_discard: StreamDiscardState,
    /// Native-only direct-consume state for accepted uni streams.
    pub uni_discard: StreamDiscardState,
    /// Effective limits for this session (captured from owning server).
    pub limits: crate::limits::Limits,
    /// Whether the session request arrived as 0-RTT early data (replayable).
    pub is_0rtt: bool,
    /// Whether the TLS handshake has completed. Initialized true for non-0-RTT
    /// sessions (accept resolves post-handshake); for 0-RTT sessions the
    /// accept-loop watcher flips it at handshake completion.
    pub handshake_confirmed: Arc<AtomicBool>,
}

static REGISTRY: Lazy<DashMap<String, SessionState>> = Lazy::new(DashMap::new);

/// Number of registry entries still owned by one server instance.
/// This is diagnostic-only and intentionally scoped to the owner so a
/// concurrent server cannot hide a retained session from close evidence.
/// Which server owns a session, if it is still registered. Read once when a
/// `SessionHandle` is built so per-call async-op accounting needs no lookup.
mod datagram_slot;
mod discard;
mod lifecycle;
mod ops;

pub(crate) use datagram_slot::TRANSPORT_ZERO_COPY_MIN_PAYLOAD;
#[cfg(test)]
use datagram_slot::{retains_transport_buffer, TRANSPORT_DATAGRAM_BACKING_ESTIMATE};
pub use datagram_slot::{DatagramReservation, DatagramSlot};
pub use discard::StreamDiscardState;
pub use lifecycle::{
    abort_session, close_all, close_all_for_owner, close_session, drain_session,
    get_session_metrics, remove, send_goaway,
};
pub use ops::{
    bidi_discard_state, enable_bidi_discard, enable_uni_discard, get, get_datagram_read_state,
    get_datagram_send_state, get_datagram_send_state_for_owner, get_limits,
    get_stream_accept_state, get_stream_capacity_notify, insert, owner_entry_count, owner_of,
    owner_quic_aggregate, uni_discard_state, zero_rtt_state, DatagramSendState,
};

#[cfg(test)]
#[path = "session_registry_tests.rs"]
mod tests;

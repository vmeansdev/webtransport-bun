//! Session registry mapping session IDs to live session state.
//!
//! Used by SessionHandle to send/recv datagrams and streams via the wtransport Connection.
//! Sessions are removed when the connection closes.

use dashmap::DashMap;
use once_cell::sync::Lazy;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::{Mutex, Notify, mpsc, oneshot};
use wtransport::Connection;

use crate::client_stream::{ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle};
use crate::server_metrics::ServerMetrics;

/// Per-session metrics for `metricsSnapshot()` and per-session stream caps.
#[derive(Default)]
pub struct SessionMetrics {
    pub datagrams_in: AtomicU64,
    pub datagrams_out: AtomicU64,
    /// How much of quinn's receive-buffer eviction count for this session's
    /// connection is already in `ServerMetrics::datagrams_dropped_transport_buffer`.
    pub datagrams_evicted_counted: AtomicU64,
    pub streams_bidi_active: AtomicU64,
    pub streams_uni_active: AtomicU64,
    pub queued_bytes: AtomicU64,
    /// Woken whenever `queued_bytes` falls, the datagram send line moves or the
    /// session closes: what a datagram send or receive parked on this
    /// session's budget waits on. Stream receive releases wake it too, so a
    /// waiter blocked only by its own session never needs the server-wide
    /// wake.
    pub capacity_notify: Arc<Notify>,
    /// Stream bytes this session has queued for sending; see
    /// `ServerMetrics::queued_bytes_global_send`.
    pub queued_bytes_send: AtomicU64,
    /// This session's share of `ServerMetrics::streams_abandoned`.
    pub streams_abandoned: AtomicU64,
    /// Payload bytes of datagram sends parked on backpressure, capped at
    /// `max_queued_bytes_per_session` so parked sends cannot grow without bound.
    pub datagram_bytes_waiting: AtomicU64,
    /// Datagram sends that may wait, in the order they were made.
    pub datagram_send_line: DatagramSendLine,
    /// Stream writes waiting for send bytes, in the order they first waited.
    pub(crate) stream_send_line: crate::client_stream::StreamSendLine,
    /// Stream writes that had to wait to be admitted, once per write however
    /// many times it waits: for send bytes, for the half's write gate held by
    /// an earlier write, or for room in the half's command queue.
    pub stream_write_wait_count: AtomicU64,
    /// Stream writes that failed at their own deadline with
    /// `E_BACKPRESSURE_TIMEOUT`. A later write that reports an earlier write's
    /// timeout is not counted again.
    pub stream_write_timeout_count: AtomicU64,
    /// Whether the session has ended; every stream budget reaches it here.
    pub lifecycle: SessionLifecycle,
}

impl SessionMetrics {
    pub fn streams_active(&self) -> u64 {
        self.streams_bidi_active.load(Ordering::Relaxed)
            + self.streams_uni_active.load(Ordering::Relaxed)
    }
}

/// Channel capacity for datagrams per session (bounded to prevent unbounded buffering).
pub(crate) const DGRAM_CHANNEL_CAPACITY: usize = 2048;
const STREAM_ACCEPT_CAPACITY: usize = 256;

/// Which attempt of one caller-visible stream open a request is. Retries
/// still pass through admission; only a repeated local cap refusal is
/// omitted from limitExceededCount.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenAttempt {
    First,
    AfterRefusal,
}

impl OpenAttempt {
    /// The JavaScript `alreadyRefused` argument; absent is a first attempt.
    pub fn from_js(already_refused: Option<bool>) -> Self {
        match already_refused {
            Some(true) => Self::AfterRefusal,
            Some(false) | None => Self::First,
        }
    }
}

pub struct CreateRequest<T> {
    pub reply: oneshot::Sender<std::result::Result<T, String>>,
    pub attempt: OpenAttempt,
}
pub type CreateBiReq = CreateRequest<ClientBidiStreamHandle>;
pub type CreateUniReq = CreateRequest<ClientUniSendHandle>;

/// Ownership lasts until transport cleanup. A locally closed session retains only
/// its connection while the WebTransport driver flushes the close capsule.
struct SessionEntry {
    owner_server_id: u64,
    conn: Connection,
    live: Option<SessionState>,
}

struct SessionState {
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
    /// Wakes datagram readers when the session closes, and nothing else.
    ///
    /// Deliberately not `session_metrics.capacity_notify`: that one fires on every
    /// send-capacity release, so a parked reader sharing it would wake and
    /// re-arm proportionally to the send rate on the datagram hot path.
    /// The notifier of `session_metrics.lifecycle`.
    pub datagram_lifecycle_notify: Arc<Notify>,
    /// Sticky lifecycle state closes the lost-wake window around registry
    /// removal. The flag of `session_metrics.lifecycle`.
    pub datagram_lifecycle_closed: Arc<AtomicBool>,
    /// Native-only direct-consume state for accepted bidi streams.
    pub bidi_discard: StreamDiscardState,
    /// Native-only direct-consume state for accepted uni streams.
    pub uni_discard: StreamDiscardState,
    /// Effective limits for this session (captured from owning server).
    pub limits: crate::limits::Limits,
    /// Whether the request arrived as 0-RTT early data (replayable) and, if
    /// so, whether the accept-loop watcher has seen the handshake confirm.
    pub zero_rtt: ZeroRttState,
}

/// Whether a session arrived as 0-RTT early data, and whether its handshake
/// has confirmed since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZeroRtt {
    Off,
    Early,
    Confirmed,
}

/// How a session's request arrived: the only states a session starts in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrival {
    Ordinary,
    /// As 0-RTT early data, which a peer can replay.
    EarlyData,
}

/// A session's [`ZeroRtt`], shared with the task that confirms the handshake
/// and with the JS handle, which outlives the registry entry.
#[derive(Clone)]
pub struct ZeroRttState(Arc<std::sync::atomic::AtomicU8>);

impl ZeroRttState {
    const OFF: u8 = 0;
    const EARLY: u8 = 1;
    const CONFIRMED: u8 = 2;

    pub(crate) fn new(arrival: Arrival) -> Self {
        let state = match arrival {
            Arrival::Ordinary => Self::OFF,
            Arrival::EarlyData => Self::EARLY,
        };
        Self(Arc::new(std::sync::atomic::AtomicU8::new(state)))
    }

    pub fn get(&self) -> ZeroRtt {
        match self.0.load(Ordering::Acquire) {
            Self::EARLY => ZeroRtt::Early,
            Self::CONFIRMED => ZeroRtt::Confirmed,
            _ => ZeroRtt::Off,
        }
    }

    /// The handshake confirmed: `Early` becomes `Confirmed`, `Off` stays.
    pub(crate) fn confirm(&self) {
        let _ = self.0.compare_exchange(
            Self::EARLY,
            Self::CONFIRMED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
}

static REGISTRY: Lazy<DashMap<String, SessionEntry>> = Lazy::new(DashMap::new);

pub(crate) fn release_empty_shards() {
    crate::native_memory::release_empty_shards(&REGISTRY);
}

fn with_live<T>(id: &str, f: impl FnOnce(&SessionEntry, &SessionState) -> T) -> Option<T> {
    let entry = REGISTRY.get(id)?;
    Some(f(&entry, entry.live.as_ref()?))
}

mod closing;
mod datagram_capacity;
mod datagram_slot;
mod discard;
mod lifecycle;
mod ops;
mod send_line;

pub use closing::wait_for_owner_closes;
pub use datagram_capacity::{DatagramCapacity, DatagramCapacityError, reserve_datagram_capacity};
pub(crate) use datagram_slot::TRANSPORT_ZERO_COPY_MIN_PAYLOAD;
pub use datagram_slot::{DatagramReservation, DatagramSlot};
#[cfg(test)]
use datagram_slot::{TRANSPORT_DATAGRAM_BACKING_ESTIMATE, retains_transport_buffer};
pub use discard::StreamDiscardState;
pub use lifecycle::{
    SessionLifecycle, abort_session, close_all, close_all_for_owner, close_session, drain_session,
    get_session_metrics, reap_session, remove, send_goaway,
};
pub(crate) use ops::stream_driver_state;
pub use ops::{
    DatagramReadState, DatagramSendState, InsertedSession, SessionHandles, StreamAcceptState,
    enable_bidi_discard, enable_uni_discard, get, get_datagram_read_state, get_datagram_send_state,
    get_datagram_send_state_for_owner, get_limits, get_stream_accept_state,
    get_stream_capacity_notify, insert, owner_entry_count, owner_of, owner_quic_aggregate,
    zero_rtt_state,
};
pub use send_line::{DatagramSendLine, SendLinePlace};

#[cfg(test)]
#[path = "session_registry_tests.rs"]
mod tests;

//! Session registry insertion and lookup operations.

use super::*;

pub fn owner_of(session_id: &str) -> Option<u64> {
    with_live(session_id, |entry, _| entry.owner_server_id)
}

/// Sum quinn transport counters over the sessions this server currently owns,
/// and fold each one's receive-buffer evictions into the server's
/// `datagrams_dropped_transport_buffer`.
///
/// One registry pass, `conn.stats()` per entry (a cheap copy of quinn's own
/// counter struct). The sums cover LIVE sessions only — see
/// [`crate::metrics::QuicAggregate`] for why they are a boundary sample rather
/// than a lifetime total. The evictions are a lifetime total: each session's
/// end folds them one last time.
pub fn owner_quic_aggregate(owner_server_id: u64) -> crate::metrics::QuicAggregate {
    let mut agg = crate::metrics::QuicAggregate::default();
    for entry in REGISTRY.iter() {
        let Some(state) = &entry.live else { continue };
        if entry.owner_server_id != owner_server_id {
            continue;
        }
        let stats = entry.conn.quic_connection().stats();
        state.metrics.fold_transport_buffer_drops(
            &state.session_metrics.datagrams_evicted_counted,
            stats.datagrams_dropped,
        );
        agg.accumulate(&stats);
    }
    agg
}

/// Count both live sessions and connections retained to flush an application close.
pub fn owner_entry_count(owner_server_id: u64) -> usize {
    REGISTRY
        .iter()
        .filter(|entry| entry.value().owner_server_id == owner_server_id)
        .count()
}

/// Insert a new session into the registry.
/// Returns the bounded channel endpoints plus session metrics and the datagram
/// capacity notifier captured by the ingress task before any teardown race.
/// Caller must spawn: dgram forward, bidi accept forward, uni accept forward, create_bi handler, create_uni handler.
#[allow(clippy::type_complexity)]
pub fn insert(
    session_id: String,
    owner_server_id: u64,
    conn: Connection,
    metrics: Arc<ServerMetrics>,
    limits: crate::limits::Limits,
    is_0rtt: bool,
) -> (
    mpsc::Sender<DatagramSlot>,
    mpsc::Sender<Box<ClientBidiStreamHandle>>,
    mpsc::Sender<Box<ClientUniRecvHandle>>,
    mpsc::Receiver<CreateBiReq>,
    mpsc::Receiver<CreateUniReq>,
    Arc<SessionMetrics>,
    Arc<Notify>,
) {
    let (dgram_tx, dgram_rx) = mpsc::channel(DGRAM_CHANNEL_CAPACITY);
    let (bidi_accept_tx, bidi_accept_rx) = mpsc::channel(STREAM_ACCEPT_CAPACITY);
    let (uni_accept_tx, uni_accept_rx) = mpsc::channel(STREAM_ACCEPT_CAPACITY);
    let (create_bi_tx, create_bi_rx) = mpsc::channel(64);
    let (create_uni_tx, create_uni_rx) = mpsc::channel(64);
    let session_metrics = Arc::new(SessionMetrics::default());
    let stream_capacity_notify = Arc::new(Notify::new());
    let datagram_capacity_notify = Arc::new(Notify::new());
    let datagram_lifecycle_notify = session_metrics.lifecycle.notifier();
    let datagram_lifecycle_closed = session_metrics.lifecycle.flag();
    let bidi_discard = StreamDiscardState::new(Arc::clone(&datagram_lifecycle_closed));
    let uni_discard = StreamDiscardState::new(Arc::clone(&datagram_lifecycle_closed));
    let state = SessionState {
        dgram_rx: Arc::new(Mutex::new(dgram_rx)),
        metrics,
        session_metrics: Arc::clone(&session_metrics),
        bidi_accept_rx: Arc::new(Mutex::new(bidi_accept_rx)),
        uni_accept_rx: Arc::new(Mutex::new(uni_accept_rx)),
        create_bi_tx,
        create_uni_tx,
        stream_capacity_notify,
        datagram_capacity_notify: Arc::clone(&datagram_capacity_notify),
        datagram_lifecycle_notify,
        datagram_lifecycle_closed,
        bidi_discard,
        uni_discard,
        limits,
        is_0rtt,
        handshake_confirmed: Arc::new(AtomicBool::new(!is_0rtt)),
    };
    REGISTRY.insert(
        session_id,
        SessionEntry {
            owner_server_id,
            conn,
            live: Some(state),
        },
    );
    (
        dgram_tx,
        bidi_accept_tx,
        uni_accept_tx,
        create_bi_rx,
        create_uni_rx,
        session_metrics,
        datagram_capacity_notify,
    )
}

/// 0-RTT status of a session: (is_0rtt, handshake_confirmed flag).
pub fn zero_rtt_state(session_id: &str) -> Option<(bool, Arc<AtomicBool>)> {
    with_live(session_id, |_, entry| {
        (entry.is_0rtt, Arc::clone(&entry.handshake_confirmed))
    })
}

pub fn get_stream_capacity_notify(session_id: &str) -> Option<Arc<Notify>> {
    with_live(session_id, |_, entry| {
        Arc::clone(&entry.stream_capacity_notify)
    })
}

pub fn enable_bidi_discard(session_id: &str) -> Option<StreamDiscardState> {
    with_live(session_id, |_, entry| {
        entry.bidi_discard.enable();
        entry.bidi_discard.clone()
    })
}

pub fn enable_uni_discard(session_id: &str) -> Option<StreamDiscardState> {
    with_live(session_id, |_, entry| {
        entry.uni_discard.enable();
        entry.uni_discard.clone()
    })
}

/// Capture the state needed by every stream loop before publishing Accepted.
pub(crate) fn stream_driver_state(
    session_id: &str,
) -> Option<(Arc<Notify>, StreamDiscardState, StreamDiscardState)> {
    with_live(session_id, |_, state| {
        (
            Arc::clone(&state.stream_capacity_notify),
            state.bidi_discard.clone(),
            state.uni_discard.clone(),
        )
    })
}

/// Everything one datagram send needs from the registry. Resolved once per
/// N-API call — a batch shares the lookup across its elements, and looking it
/// up per element would put a registry hit back on the hot path batching exists
/// to relieve.
pub type DatagramSendState = (
    Connection,
    Arc<ServerMetrics>,
    Arc<SessionMetrics>,
    crate::limits::Limits,
    Arc<Notify>,
    Arc<AtomicBool>,
);

pub fn get_datagram_send_state(session_id: &str) -> Option<DatagramSendState> {
    with_live(session_id, send_state_of)
}

/// Same lookup, but only for a session this server owns.
///
/// The mirror send resolves a caller-supplied list of ids, so an id belonging
/// to another server in the same process — the `__TESTING__` suites and the
/// client pool both create more than one — must not become a send. A foreign
/// id is `None`, which the caller reports as `E_SESSION_CLOSED`: from this
/// server's point of view a session it does not own and a session that is gone
/// are the same thing.
pub fn get_datagram_send_state_for_owner(
    session_id: &str,
    owner_server_id: u64,
) -> Option<DatagramSendState> {
    with_live(session_id, |entry, state| {
        (entry.owner_server_id == owner_server_id).then(|| send_state_of(entry, state))
    })
    .flatten()
}

fn send_state_of(entry: &SessionEntry, state: &SessionState) -> DatagramSendState {
    (
        entry.conn.clone(),
        Arc::clone(&state.metrics),
        Arc::clone(&state.session_metrics),
        state.limits.clone(),
        Arc::clone(&state.datagram_capacity_notify),
        Arc::clone(&state.datagram_lifecycle_closed),
    )
}

pub fn get_limits(session_id: &str) -> Option<crate::limits::Limits> {
    with_live(session_id, |_, entry| entry.limits.clone())
}

/// Look up session state by id. Returns None if not found or session closed.
#[allow(clippy::type_complexity)]
pub fn get(
    session_id: &str,
) -> Option<(
    Connection,
    Arc<Mutex<mpsc::Receiver<DatagramSlot>>>,
    Arc<ServerMetrics>,
    Arc<Mutex<mpsc::Receiver<Box<ClientBidiStreamHandle>>>>,
    Arc<Mutex<mpsc::Receiver<Box<ClientUniRecvHandle>>>>,
    mpsc::Sender<CreateBiReq>,
    mpsc::Sender<CreateUniReq>,
)> {
    with_live(session_id, |entry, state| {
        (
            entry.conn.clone(),
            Arc::clone(&state.dgram_rx),
            Arc::clone(&state.metrics),
            Arc::clone(&state.bidi_accept_rx),
            Arc::clone(&state.uni_accept_rx),
            state.create_bi_tx.clone(),
            state.create_uni_tx.clone(),
        )
    })
}

/// Return the accepted-stream queues plus the close signal used to interrupt
/// a JS accept pull that is parked while the session is being removed.
#[allow(clippy::type_complexity)]
pub fn get_stream_accept_state(
    session_id: &str,
) -> Option<(
    Arc<Mutex<mpsc::Receiver<Box<ClientBidiStreamHandle>>>>,
    Arc<Mutex<mpsc::Receiver<Box<ClientUniRecvHandle>>>>,
    Arc<AtomicBool>,
    Arc<Notify>,
)> {
    with_live(session_id, |_, entry| {
        (
            Arc::clone(&entry.bidi_accept_rx),
            Arc::clone(&entry.uni_accept_rx),
            Arc::clone(&entry.datagram_lifecycle_closed),
            Arc::clone(&entry.datagram_lifecycle_notify),
        )
    })
}

/// Return the datagram queue plus the signals a parked read waits on.
///
/// The sticky flag and the dedicated lifecycle notifier travel together so a
/// reader that captured this state before registry removal still observes the
/// close: the flag is stored with `Release` before the notify fires.
#[allow(clippy::type_complexity)]
pub fn get_datagram_read_state(
    session_id: &str,
) -> Option<(
    Arc<Mutex<mpsc::Receiver<DatagramSlot>>>,
    Arc<AtomicBool>,
    Arc<Notify>,
)> {
    with_live(session_id, |_, entry| {
        (
            Arc::clone(&entry.dgram_rx),
            Arc::clone(&entry.datagram_lifecycle_closed),
            Arc::clone(&entry.datagram_lifecycle_notify),
        )
    })
}

//! Session registry insertion and lookup operations.

use super::*;

/// The ends of a new session's queues that its tasks own, plus the session
/// metrics the ingress task captures before any teardown race.
pub struct InsertedSession {
    pub dgram_tx: mpsc::Sender<DatagramSlot>,
    pub bidi_accept_tx: mpsc::Sender<Box<BidiStream>>,
    pub uni_accept_tx: mpsc::Sender<Box<UniRecvStream>>,
    pub create_bi_rx: mpsc::Receiver<CreateBiReq>,
    pub create_uni_rx: mpsc::Receiver<CreateUniReq>,
    pub session_metrics: Arc<SessionMetrics>,
}

/// Everything one datagram send needs from the registry. Resolved once per
/// N-API call — a batch shares the lookup across its elements, and looking it
/// up per element would put a registry hit back on the hot path batching exists
/// to relieve.
#[derive(Clone)]
pub struct DatagramSendState {
    pub conn: Connection,
    pub metrics: Arc<ServerMetrics>,
    pub session_metrics: Arc<SessionMetrics>,
    pub limits: crate::limits::Limits,
    pub lifecycle_closed: Arc<AtomicBool>,
}

impl DatagramSendState {
    pub fn capacity(&self) -> super::DatagramCapacity<'_> {
        super::DatagramCapacity {
            metrics: &self.metrics,
            session_metrics: &self.session_metrics,
            lifecycle_closed: &self.lifecycle_closed,
            limits: &self.limits,
        }
    }
}

fn send_state_of(entry: &SessionEntry, state: &SessionState) -> DatagramSendState {
    DatagramSendState {
        conn: entry.conn.clone(),
        metrics: Arc::clone(&state.metrics),
        session_metrics: Arc::clone(&state.session_metrics),
        limits: state.limits.clone(),
        lifecycle_closed: Arc::clone(&state.datagram_lifecycle_closed),
    }
}

/// A live session's connection and the senders that open streams on it.
pub struct SessionHandles {
    pub conn: Connection,
    pub metrics: Arc<ServerMetrics>,
    pub create_bi_tx: mpsc::Sender<CreateBiReq>,
    pub create_uni_tx: mpsc::Sender<CreateUniReq>,
}

/// The accepted-stream queues plus the close signal used to interrupt a JS
/// accept pull that is parked while the session is being removed.
///
/// Exception (T5): the queue locks stay `pub` fields. `native` is a cdylib, so
/// this is no Rust API and cannot leak to another crate, and a wrapper would
/// churn every reader of these fields for no change in behaviour. Expires if
/// `native` gains an rlib crate type or a Rust consumer.
pub struct StreamAcceptState {
    pub bidi_rx: Arc<Mutex<mpsc::Receiver<Box<BidiStream>>>>,
    pub uni_rx: Arc<Mutex<mpsc::Receiver<Box<UniRecvStream>>>>,
    pub closed: Arc<AtomicBool>,
    pub closed_notify: Arc<Notify>,
}

/// The datagram queue plus the signals a parked read waits on.
///
/// The sticky flag and the dedicated lifecycle notifier travel together so a
/// reader that captured this state before registry removal still observes the
/// close: the flag is stored with `Release` before the notify fires.
///
/// Exception (T5): `rx` stays a `pub` queue lock for the same reason as
/// [`StreamAcceptState`]; expires under the same condition.
pub struct DatagramReadState {
    pub rx: Arc<Mutex<mpsc::Receiver<DatagramSlot>>>,
    pub closed: Arc<AtomicBool>,
    pub closed_notify: Arc<Notify>,
}

impl SessionRegistry {
    pub fn owner_of(&self, session_id: &str) -> Option<u64> {
        self.with_live(session_id, |entry, _| entry.owner_server_id)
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
    pub fn owner_quic_aggregate(&self, owner_server_id: u64) -> crate::metrics::QuicAggregate {
        let mut agg = crate::metrics::QuicAggregate::default();
        for entry in self.entries.iter() {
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
    pub fn owner_entry_count(&self, owner_server_id: u64) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.value().owner_server_id == owner_server_id)
            .count()
    }

    /// Insert a new session into the registry.
    /// Caller must spawn: dgram forward, bidi accept forward, uni accept forward, create_bi handler, create_uni handler.
    pub fn insert(
        &self,
        session_id: String,
        owner_server_id: u64,
        conn: Connection,
        metrics: Arc<ServerMetrics>,
        limits: crate::limits::Limits,
        arrival: super::Arrival,
    ) -> InsertedSession {
        let (dgram_tx, dgram_rx) = mpsc::channel(DGRAM_CHANNEL_CAPACITY);
        let (bidi_accept_tx, bidi_accept_rx) = mpsc::channel(STREAM_ACCEPT_CAPACITY);
        let (uni_accept_tx, uni_accept_rx) = mpsc::channel(STREAM_ACCEPT_CAPACITY);
        let (create_bi_tx, create_bi_rx) = mpsc::channel(64);
        let (create_uni_tx, create_uni_rx) = mpsc::channel(64);
        let session_metrics = Arc::new(SessionMetrics::default());
        let stream_capacity_notify = Arc::new(Notify::new());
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
            datagram_lifecycle_notify,
            datagram_lifecycle_closed,
            bidi_discard,
            uni_discard,
            limits,
            zero_rtt: ZeroRttState::new(arrival),
        };
        self.entries.insert(
            session_id,
            SessionEntry {
                owner_server_id,
                conn,
                live: Some(state),
            },
        );
        InsertedSession {
            dgram_tx,
            bidi_accept_tx,
            uni_accept_tx,
            create_bi_rx,
            create_uni_rx,
            session_metrics,
        }
    }

    pub fn zero_rtt_state(&self, session_id: &str) -> Option<ZeroRttState> {
        self.with_live(session_id, |_, entry| entry.zero_rtt.clone())
    }

    pub fn get_stream_capacity_notify(&self, session_id: &str) -> Option<Arc<Notify>> {
        self.with_live(session_id, |_, entry| {
            Arc::clone(&entry.stream_capacity_notify)
        })
    }

    pub fn enable_bidi_discard(&self, session_id: &str) -> Option<StreamDiscardState> {
        self.with_live(session_id, |_, entry| {
            entry.bidi_discard.enable();
            entry.bidi_discard.clone()
        })
    }

    pub fn enable_uni_discard(&self, session_id: &str) -> Option<StreamDiscardState> {
        self.with_live(session_id, |_, entry| {
            entry.uni_discard.enable();
            entry.uni_discard.clone()
        })
    }

    /// Capture the state needed by every stream loop before publishing Accepted.
    pub(crate) fn stream_driver_state(
        &self,
        session_id: &str,
    ) -> Option<(Arc<Notify>, StreamDiscardState, StreamDiscardState)> {
        self.with_live(session_id, |_, state| {
            (
                Arc::clone(&state.stream_capacity_notify),
                state.bidi_discard.clone(),
                state.uni_discard.clone(),
            )
        })
    }

    pub fn get_datagram_send_state(&self, session_id: &str) -> Option<DatagramSendState> {
        self.with_live(session_id, send_state_of)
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
        &self,
        session_id: &str,
        owner_server_id: u64,
    ) -> Option<DatagramSendState> {
        self.with_live(session_id, |entry, state| {
            (entry.owner_server_id == owner_server_id).then(|| send_state_of(entry, state))
        })
        .flatten()
    }

    pub fn get_limits(&self, session_id: &str) -> Option<crate::limits::Limits> {
        self.with_live(session_id, |_, entry| entry.limits.clone())
    }

    /// Look up session state by id. Returns None if not found or session closed.
    pub fn get(&self, session_id: &str) -> Option<SessionHandles> {
        self.with_live(session_id, |entry, state| SessionHandles {
            conn: entry.conn.clone(),
            metrics: Arc::clone(&state.metrics),
            create_bi_tx: state.create_bi_tx.clone(),
            create_uni_tx: state.create_uni_tx.clone(),
        })
    }

    pub fn get_stream_accept_state(&self, session_id: &str) -> Option<StreamAcceptState> {
        self.with_live(session_id, |_, entry| StreamAcceptState {
            bidi_rx: Arc::clone(&entry.bidi_accept_rx),
            uni_rx: Arc::clone(&entry.uni_accept_rx),
            closed: Arc::clone(&entry.datagram_lifecycle_closed),
            closed_notify: Arc::clone(&entry.datagram_lifecycle_notify),
        })
    }

    pub fn get_datagram_read_state(&self, session_id: &str) -> Option<DatagramReadState> {
        self.with_live(session_id, |_, entry| DatagramReadState {
            rx: Arc::clone(&entry.dgram_rx),
            closed: Arc::clone(&entry.datagram_lifecycle_closed),
            closed_notify: Arc::clone(&entry.datagram_lifecycle_notify),
        })
    }
}

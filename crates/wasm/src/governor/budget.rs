//! Global and per-session byte/stream/handshake governor types and admission.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Bidi,
    Uni,
}

impl StreamKind {
    /// The kind a `bidi` flag names, for the bindgen boundary and the
    /// peer-stream state that still carries the QUIC direction as a flag.
    pub fn from_bidi(bidi: bool) -> Self {
        if bidi {
            Self::Bidi
        } else {
            Self::Uni
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GovernorSnapshot {
    pub sessions_active: usize,
    pub handshakes_in_flight: usize,
    pub streams_active_global: usize,
    pub queued_bytes_global: usize,
    pub queued_bytes_for_stream: usize,
    pub host_tokens_active: usize,
    /// Admissions refused at a handshake, session or stream cap (native's
    /// `limitExceededCount`).
    pub limit_exceeded_count: u64,
    /// Inbound datagrams dropped because they did not fit the queued-byte
    /// budget or the event queue, or were larger than `maxDatagramSize` (the
    /// connection stays up).
    pub datagrams_dropped_count: u64,
    /// The share of `datagrams_dropped_count` larger than `maxDatagramSize`
    /// (native's `datagramsDroppedTooLarge`).
    pub datagrams_dropped_too_large_count: u64,
    /// The share of `datagrams_dropped_count` quinn evicted from a full
    /// receive buffer, as of the endpoint's last eviction count.
    pub datagrams_dropped_transport_buffer_count: u64,
}

#[derive(Clone)]
pub struct Governor {
    pub(super) inner: Rc<RefCell<GovernorInner>>,
}

/// A charge against the governor, released on drop unless it was handed on.
pub struct Reservation {
    /// `None` only once the charge has been released or transferred.
    pub(super) armed: Option<Armed>,
}

/// The governor a live reservation charged and what it holds there.
pub(super) struct Armed {
    pub(super) inner: Rc<RefCell<GovernorInner>>,
    pub(super) kind: ReservationKind,
}

#[derive(Clone, Debug)]
pub(super) struct HostToken {
    pub(super) kind: ReservationKind,
}

#[derive(Clone, Debug)]
pub(super) enum ReservationKind {
    Handshake,
    Session {
        conn: u32,
    },
    Stream {
        conn: u32,
        session_id: u64,
        kind: StreamKind,
    },
    QueuedBytes {
        conn: u32,
        session_id: u64,
        stream: Option<u32>,
        bytes: usize,
    },
}

#[derive(Debug)]
pub(super) struct GovernorInner {
    pub(super) limits: WasmLimits,
    pub(super) sessions_active: usize,
    pub(super) handshakes_in_flight: usize,
    pub(super) streams_active_global: usize,
    /// Keyed by (connection, WebTransport session id), like the byte budget:
    /// each session has its own stream caps, as on native.
    pub(super) streams_bidi_per_session: HashMap<(u32, u64), usize>,
    pub(super) streams_uni_per_session: HashMap<(u32, u64), usize>,
    pub(super) queued_bytes_global: usize,
    /// Keyed by (connection, WebTransport session id): like native, each
    /// session has its own `maxQueuedBytesPerSession`, so sibling sessions on
    /// one connection never share a budget.
    pub(super) queued_bytes_per_session: HashMap<(u32, u64), usize>,
    pub(super) queued_bytes_per_stream: HashMap<(u32, u32), usize>,
    pub(super) next_host_token: u32,
    pub(super) host_token_ceiling: u32,
    pub(super) host_tokens: HashMap<u32, HostToken>,
    pub(super) limit_exceeded_count: u64,
    pub(super) datagrams_dropped_count: u64,
    pub(super) datagrams_dropped_too_large_count: u64,
    pub(super) datagrams_dropped_transport_buffer_count: u64,
}

impl Governor {
    // Exception (T2, proposal-p4 4.73): `build` and PeerRateLimiter::new also
    // validate these limits. Each public constructor guards its own input,
    // since tests call them directly; a validated-limits type would churn
    // every caller for a construction-time cost. Expires with a third
    // constructor taking the same limits or a validated-options type.
    pub fn new(limits: WasmLimits) -> Result<Self, String> {
        limits.validate()?;
        Ok(Self {
            inner: Rc::new(RefCell::new(GovernorInner {
                limits,
                sessions_active: 0,
                handshakes_in_flight: 0,
                streams_active_global: 0,
                streams_bidi_per_session: HashMap::new(),
                streams_uni_per_session: HashMap::new(),
                queued_bytes_global: 0,
                queued_bytes_per_session: HashMap::new(),
                queued_bytes_per_stream: HashMap::new(),
                next_host_token: 1,
                host_token_ceiling: u32::MAX,
                host_tokens: HashMap::new(),
                limit_exceeded_count: 0,
                datagrams_dropped_count: 0,
                datagrams_dropped_too_large_count: 0,
                datagrams_dropped_transport_buffer_count: 0,
            })),
        })
    }

    pub fn limits(&self) -> WasmLimits {
        self.inner.borrow().limits.clone()
    }

    pub fn reserve_handshake(&self) -> Result<Reservation, Cow<'static, str>> {
        let mut inner = self.inner.borrow_mut();
        if inner.handshakes_in_flight >= inner.limits.max_handshakes_in_flight {
            inner.count_limit_exceeded();
            return Err("E_LIMIT_EXCEEDED: maxHandshakesInFlight reached".into());
        }
        inner.handshakes_in_flight += 1;
        Ok(Reservation::new(
            self.inner.clone(),
            ReservationKind::Handshake,
        ))
    }

    pub fn reserve_session(&self, conn: u32) -> Result<Reservation, Cow<'static, str>> {
        let mut inner = self.inner.borrow_mut();
        if inner.sessions_active >= inner.limits.max_sessions {
            inner.count_limit_exceeded();
            return Err("E_LIMIT_EXCEEDED: maxSessions reached".into());
        }
        inner.sessions_active += 1;
        Ok(Reservation::new(
            self.inner.clone(),
            ReservationKind::Session { conn },
        ))
    }

    /// Charge `bytes` of one inbound event of WebTransport session
    /// `session_id` on `conn` (and of `stream`, for stream data) against the
    /// stream, session and global budgets.
    pub fn reserve_event_bytes(
        &self,
        conn: u32,
        session_id: u64,
        stream: Option<u32>,
        bytes: usize,
    ) -> Result<Reservation, Cow<'static, str>> {
        let mut inner = self.inner.borrow_mut();
        let next_global = inner
            .queued_bytes_global
            .checked_add(bytes)
            .ok_or(Cow::Borrowed("E_QUEUE_FULL: queued byte counter overflow"))?;
        if next_global > inner.limits.max_queued_bytes_global {
            return Err("E_QUEUE_FULL: maxQueuedBytesGlobal reached".into());
        }
        let session_current = inner
            .queued_bytes_per_session
            .get(&(conn, session_id))
            .copied()
            .unwrap_or(0);
        let next_session = session_current.checked_add(bytes).ok_or(Cow::Borrowed(
            "E_QUEUE_FULL: session queued byte counter overflow",
        ))?;
        if next_session > inner.limits.max_queued_bytes_per_session {
            return Err("E_QUEUE_FULL: maxQueuedBytesPerSession reached".into());
        }
        if let Some(stream_id) = stream {
            let key = (conn, stream_id);
            let stream_current = inner
                .queued_bytes_per_stream
                .get(&key)
                .copied()
                .unwrap_or(0);
            let next_stream = stream_current.checked_add(bytes).ok_or(Cow::Borrowed(
                "E_QUEUE_FULL: stream queued byte counter overflow",
            ))?;
            if next_stream > inner.limits.max_queued_bytes_per_stream {
                return Err("E_QUEUE_FULL: maxQueuedBytesPerStream reached".into());
            }
            inner.queued_bytes_per_stream.insert(key, next_stream);
        }
        inner.queued_bytes_global = next_global;
        inner
            .queued_bytes_per_session
            .insert((conn, session_id), next_session);
        Ok(Reservation::new(
            self.inner.clone(),
            ReservationKind::QueuedBytes {
                conn,
                session_id,
                stream,
                bytes,
            },
        ))
    }

    /// Remaining reliable-event capacity for one session/stream. Callers
    /// use this before consuming QUIC stream bytes so a full host queue applies
    /// backpressure instead of forcing `reserve_event_bytes` to drop data.
    pub fn available_event_bytes(&self, conn: u32, session_id: u64, stream: Option<u32>) -> usize {
        let inner = self.inner.borrow();
        let global = inner
            .limits
            .max_queued_bytes_global
            .saturating_sub(inner.queued_bytes_global);
        let session = inner.limits.max_queued_bytes_per_session.saturating_sub(
            inner
                .queued_bytes_per_session
                .get(&(conn, session_id))
                .copied()
                .unwrap_or(0),
        );
        let stream = stream.map_or(usize::MAX, |stream| {
            inner.limits.max_queued_bytes_per_stream.saturating_sub(
                inner
                    .queued_bytes_per_stream
                    .get(&(conn, stream))
                    .copied()
                    .unwrap_or(0),
            )
        });
        global.min(session).min(stream)
    }

    /// Remaining global capacity: what is left for an event whose session is
    /// not known until it has been read (an inbound QUIC datagram).
    pub fn available_global_event_bytes(&self) -> usize {
        let inner = self.inner.borrow();
        inner
            .limits
            .max_queued_bytes_global
            .saturating_sub(inner.queued_bytes_global)
    }

    /// Whether one more datagram of `maxDatagramSize` would overflow this
    /// session's queued-byte budget: the point at which a server stops pulling
    /// datagrams from QUIC, as native does. A budget smaller than
    /// `maxDatagramSize` never stops the pull.
    pub fn session_datagram_ingest_full(&self, conn: u32, session_id: u64) -> bool {
        let inner = self.inner.borrow();
        let budget = inner.limits.max_queued_bytes_per_session;
        let next = inner.limits.max_datagram_size;
        if next > budget {
            return false;
        }
        let queued = inner
            .queued_bytes_per_session
            .get(&(conn, session_id))
            .copied()
            .unwrap_or(0);
        queued.saturating_add(next) > budget
    }

    /// Bytes currently charged to one WebTransport session.
    pub fn session_queued_bytes(&self, conn: u32, session_id: u64) -> usize {
        self.inner
            .borrow()
            .queued_bytes_per_session
            .get(&(conn, session_id))
            .copied()
            .unwrap_or(0)
    }
}

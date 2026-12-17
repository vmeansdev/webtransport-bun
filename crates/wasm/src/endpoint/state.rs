//! Per-connection and per-stream internal endpoint state types.

use super::*;

/// A peer-accepted stream being classified and read.
pub(super) struct InStream {
    /// First varint on the stream: H3 stream/frame type. None until decoded.
    pub(super) kind: Option<u64>,
    pub(super) is_bidi: bool,
    /// For WT streams: whether the session-id varint has been consumed.
    pub(super) sid_read: bool,
    /// WT session id (CONNECT stream id) once the sid varint is read.
    pub(super) wt_session_id: Option<u64>,
    /// WT stream handle once classified as a WebTransport stream.
    pub(super) handle: Option<u32>,
    /// Server request/CONNECT stream passed admission (cap + rate limit).
    pub(super) connect_admitted: bool,
    /// HTTP request HEADERS have been decoded, including declined requests.
    pub(super) request_headers_seen: bool,
    pub(super) buf: FrameBuf,
}

/// The credit we grant the peer on one session, and whether that peer has
/// shown it runs session flow control (sent any flow-control capsule on it).
pub(super) struct RecvRecord {
    pub(super) flow: crate::flow_control::RecvFlow,
    pub(super) peer_sent_capsule: bool,
}

/// Give back the credit of one peer stream on `session_id`. A session without a
/// record (single-session endpoint, or already ended) has nothing to give back.
pub(super) fn release_recv_credit(
    recv_flow: &mut HashMap<StreamId, RecvRecord>,
    session_id: u64,
    bidi: bool,
) {
    if let Some(rec) = recv_flow
        .iter_mut()
        .find_map(|(sid, rec)| (u64::from(*sid) == session_id).then_some(rec))
    {
        rec.flow.note_released(bidi);
    }
}

/// Protocol bytes (and an optional trailing FIN) that did not fit in the
/// send window when written. They go out ahead of any later byte on the same
/// stream, so a blocked protocol write is delayed, never truncated.
#[derive(Default)]
pub(super) struct PendingOut {
    pub(super) buf: Vec<u8>,
    pub(super) fin: bool,
}

/// Cap on queued protocol bytes per stream. Protocol writes are a few bytes
/// each; a connection that stays blocked past this is peer-induced load.
pub(super) const MAX_PENDING_PROTOCOL_BYTES: usize = 64 * 1024;

/// Client secondary CONNECT awaiting a 200 response.
pub(super) struct PendingClientConnect {
    pub(super) rx: FrameBuf,
    pub(super) deadline: Option<Instant>,
}

/// Who opened a primary CONNECT stream: this endpoint (client) or the peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConnectOrigin {
    SelfOpened,
    PeerOpened,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PrimaryConnect {
    pub(super) stream: StreamId,
    pub(super) origin: ConnectOrigin,
}

/// The primary WebTransport session of a connection. Its CONNECT stream id is
/// the session id for datagrams and streams.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Primary {
    /// No CONNECT stream yet.
    #[default]
    Unopened,
    /// Client CONNECT sent, awaiting its 2xx.
    Pending(PrimaryConnect),
    Live(PrimaryConnect),
    /// Closed, refused or torn down, so Closed is emitted exactly once for the
    /// connection teardown path. `established` records whether the handshake
    /// had produced a session first: a connection that never carried one is
    /// on the handshake deadline, one that did is on the idle grace period.
    Closed {
        connect: Option<PrimaryConnect>,
        established: bool,
    },
}

impl Primary {
    pub(super) fn connect(self) -> Option<PrimaryConnect> {
        match self {
            Self::Unopened => None,
            Self::Pending(connect) | Self::Live(connect) => Some(connect),
            Self::Closed { connect, .. } => connect,
        }
    }

    pub(super) fn stream(self) -> Option<StreamId> {
        self.connect().map(|connect| connect.stream)
    }

    pub(super) fn is_self_opened(self) -> bool {
        self.connect()
            .is_some_and(|connect| connect.origin == ConnectOrigin::SelfOpened)
    }

    /// The live primary's stream, if any.
    pub(super) fn live_stream(self) -> Option<StreamId> {
        match self {
            Self::Live(connect) => Some(connect.stream),
            Self::Unopened | Self::Pending(_) | Self::Closed { .. } => None,
        }
    }

    /// A session has been established on this connection at some point.
    pub(super) fn established(self) -> bool {
        match self {
            Self::Live(_) => true,
            Self::Closed { established, .. } => established,
            Self::Unopened | Self::Pending(_) => false,
        }
    }

    pub(super) fn is_closed(self) -> bool {
        matches!(self, Self::Closed { .. })
    }

    /// Still on the way to its first session: nothing established or closed.
    pub(super) fn awaiting_establish(self) -> bool {
        matches!(self, Self::Unopened | Self::Pending(_))
    }

    /// Record the client's own CONNECT stream.
    pub(super) fn open(&mut self, stream: StreamId) {
        let connect = PrimaryConnect {
            stream,
            origin: ConnectOrigin::SelfOpened,
        };
        *self = match *self {
            Self::Unopened | Self::Pending(_) => Self::Pending(connect),
            Self::Live(_) => Self::Live(connect),
            Self::Closed { established, .. } => Self::Closed {
                connect: Some(connect),
                established,
            },
        };
    }

    /// The client's CONNECT got its 2xx.
    pub(super) fn establish(&mut self) {
        *self = match *self {
            Self::Pending(connect) => Self::Live(connect),
            Self::Closed { connect, .. } => Self::Closed {
                connect,
                established: true,
            },
            other @ (Self::Unopened | Self::Live(_)) => other,
        };
    }

    /// A peer's CONNECT accepted as the primary session.
    pub(super) fn accept(&mut self, stream: StreamId) {
        *self = Self::Live(PrimaryConnect {
            stream,
            origin: ConnectOrigin::PeerOpened,
        });
    }

    pub(super) fn close(&mut self) {
        *self = match *self {
            Self::Unopened => Self::Closed {
                connect: None,
                established: false,
            },
            Self::Pending(connect) => Self::Closed {
                connect: Some(connect),
                established: false,
            },
            Self::Live(connect) => Self::Closed {
                connect: Some(connect),
                established: true,
            },
            closed @ Self::Closed { .. } => closed,
        };
    }
}

#[cfg(test)]
impl Primary {
    /// A live primary whose CONNECT the peer opened.
    pub(super) fn live_accepted(stream: StreamId) -> Self {
        Self::Live(PrimaryConnect {
            stream,
            origin: ConnectOrigin::PeerOpened,
        })
    }

    /// A live primary on a CONNECT this endpoint opened.
    pub(super) fn live_opened(stream: StreamId) -> Self {
        Self::Live(PrimaryConnect {
            stream,
            origin: ConnectOrigin::SelfOpened,
        })
    }

    /// A client CONNECT of our own still awaiting its 2xx.
    pub(super) fn pending_opened(stream: StreamId) -> Self {
        Self::Pending(PrimaryConnect {
            stream,
            origin: ConnectOrigin::SelfOpened,
        })
    }
}

#[derive(Default)]
pub(super) struct Session {
    /// Protocol bytes waiting for send credit, per QUIC send stream.
    pub(super) pending_out: HashMap<StreamId, PendingOut>,
    pub(super) authority: String,
    /// A complete SETTINGS frame arrived, even when its payload failed decoding.
    pub(super) settings_received: bool,
    pub(super) peer_settings: Option<h3::PeerSettings>,
    pub(super) control_send_stream: Option<StreamId>,
    pub(super) primary: Primary,
    /// Additional established CONNECT stream ids (multi-session). Together with
    /// the live primary these are the WT sessions on this QUIC connection.
    pub(super) extra_sessions: HashSet<StreamId>,
    /// CONNECT streams of sessions we closed, whose receive half is stopped
    /// once the peer acknowledges our close capsule and FIN. Sending the
    /// STOP_SENDING with the capsule makes Chromium report a lost connection
    /// instead of the close code.
    pub(super) connect_stop_after_fin_ack: HashSet<StreamId>,
    /// Client: secondary CONNECTs awaiting SETTINGS/200 (keyed by stream id).
    pub(super) pending_client_connects: HashMap<StreamId, PendingClientConnect>,
    /// Deadline by which the connection must have carried a session. Before
    /// the first session is established it bounds a handshake that would
    /// otherwise hang forever because QUIC keep-alives defeat the idle timeout
    /// (failure). Once a session has existed it is re-armed to the grace
    /// period whenever the last session ends and disarmed by the next one
    /// (clean close). Cleared while any session is live.
    pub(super) connect_deadline: Option<Instant>,
    pub(super) connect_rx: FrameBuf,
    pub(super) control_rx: FrameBuf,
    /// Inbound QPACK encoder-stream bytes awaiting instruction parse.
    pub(super) qpack_encoder_rx: Vec<u8>,
    /// Inbound QPACK decoder-stream bytes (peer ACKs / ICI).
    pub(super) qpack_decoder_rx: Vec<u8>,
    /// Our outbound QPACK decoder stream (for section acks / ICI).
    pub(super) qpack_decoder_send: Option<StreamId>,
    /// Our outbound QPACK encoder stream (capacity / inserts).
    pub(super) qpack_encoder_send: Option<StreamId>,
    /// Decoder-side dynamic QPACK table (matches advertised SETTINGS; default 0).
    pub(super) qpack_decoder: h3::QpackDecoder,
    /// Encoder-side dynamic QPACK table for outbound HEADERS when capacity > 0.
    pub(super) qpack_encoder: h3::QpackEncoder,
    /// Header streams currently waiting on QPACK inserts (Blocked). Counted
    /// against SETTINGS_QPACK_BLOCKED_STREAMS.
    pub(super) qpack_blocked_streams: HashSet<StreamId>,
    /// Peer-accepted streams (uni + bidi) being classified/read.
    pub(super) in_streams: HashMap<StreamId, InStream>,
    /// Session capsules (§6) arriving on an established CONNECT stream, keyed by
    /// that stream id. Handles capsules fragmented across DATA frames.
    pub(super) capsules: HashMap<StreamId, crate::capsule::CapsuleAssembler>,
    /// What the peer lets us send on each live session, keyed by the CONNECT
    /// stream id like `capsules`. A session without a record is not limited.
    pub(super) flow: HashMap<StreamId, crate::flow_control::SendFlow>,
    /// What we grant the peer on each live session, keyed like `flow`. Exists
    /// only when local `wt_max_sessions > 1`; a missing record means flow
    /// control does nothing for that session.
    pub(super) recv_flow: HashMap<StreamId, RecvRecord>,
    /// Client secondary CONNECT streams after their 200: undecoded H3 frame
    /// bytes. Unlike the primary/server paths these have no other rx buffer.
    pub(super) extra_rx: HashMap<StreamId, FrameBuf>,
    /// Self-opened bidi WT streams: id -> handle (inbound is raw WT data).
    pub(super) self_bidi: HashMap<StreamId, u32>,
    /// Inbound datagrams the endpoint dropped per live session (over the
    /// ingress rate or the queued-byte budget), keyed by session id, for
    /// `getStats().datagrams.droppedIncoming`.
    pub(super) datagrams_dropped: HashMap<u64, u64>,
    /// How much of quinn's receive-buffer eviction count for this connection
    /// the governor already has; see `count_datagram_evictions`.
    pub(super) datagrams_evicted_counted: u64,
}

impl Session {
    /// Count of live + pending WebTransport sessions on this QUIC connection.
    /// Pending client CONNECTs count toward `SETTINGS_WT_MAX_SESSIONS` so
    /// callers cannot open unbounded secondary streams while waiting on 200.
    pub(super) fn active_wt_count(&self) -> usize {
        usize::from(self.primary.live_stream().is_some())
            + self.extra_sessions.len()
            + self.pending_client_connects.len()
    }

    pub(super) fn is_wt_connect(&self, id: StreamId) -> bool {
        self.primary.stream() == Some(id) || self.extra_sessions.contains(&id)
    }

    pub(super) fn all_connect_streams(&self) -> impl Iterator<Item = StreamId> + '_ {
        self.primary
            .stream()
            .into_iter()
            .chain(self.extra_sessions.iter().copied())
    }

    /// CONNECT streams whose WT session is still live. A closed primary drops
    /// out while its extra sessions (and the QUIC connection) keep running, so
    /// inbound streams naming the dead session are rejected rather than
    /// demuxed onto it.
    pub(super) fn live_connect_streams(&self) -> impl Iterator<Item = StreamId> + '_ {
        self.primary
            .stream()
            .filter(|_| !self.primary.is_closed())
            .into_iter()
            .chain(self.extra_sessions.iter().copied())
    }

    /// Resolve a session id for operations that need a working session
    /// (datagrams, streams, drain): established and not yet closed. A closed
    /// primary or a CONNECT still awaiting its answer does not resolve.
    pub(super) fn resolve_wt_session(&self, session_id: u64) -> Option<StreamId> {
        self.primary
            .live_stream()
            .into_iter()
            .chain(self.extra_sessions.iter().copied())
            .find(|sid| u64::from(*sid) == session_id)
    }

    /// Resolve a session id that may still be closed or aborted: a live
    /// session, or a CONNECT that has not been answered yet. A session that
    /// already ended resolves to nothing, so closing it twice is a no-op.
    pub(super) fn resolve_closable_session(&self, session_id: u64) -> Option<StreamId> {
        self.live_connect_streams()
            .chain(self.pending_client_connects.keys().copied())
            .find(|sid| u64::from(*sid) == session_id)
    }

    /// Resolve a datagram quarter-session-id to its CONNECT stream (session id).
    pub(super) fn session_for_qsid(&self, qsid: u64) -> Option<StreamId> {
        self.live_connect_streams()
            .find(|sid| u64::from(*sid) / 4 == qsid)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PeerStreamClass {
    Control,
    ServerConnect,
    QpackEncoder,
    QpackDecoder,
    WebTransport,
    Ignore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConnectStatusKind {
    Success,
    Interim,
    Failure,
}

#[derive(Default)]
pub(super) struct CapacityWaitQueue {
    pub(super) order: VecDeque<u32>,
    pub(super) present: HashSet<u32>,
}

impl CapacityWaitQueue {
    pub(super) fn enqueue(&mut self, conn: u32) {
        if self.present.insert(conn) {
            self.order.push_back(conn);
        }
    }

    pub(super) fn pop_front(&mut self) -> Option<u32> {
        let conn = self.order.pop_front()?;
        self.present.remove(&conn);
        Some(conn)
    }

    pub(super) fn len(&self) -> usize {
        self.order.len()
    }
}

/// Result of trying to read one H3 frame header from a buffer.
pub(super) enum FrameHdr {
    /// This type is forbidden here, even if its length has not arrived.
    Unexpected,
    /// Not enough bytes buffered yet — wait for more.
    Incomplete,
    /// Advertised length exceeds `MAX_H3_FRAME_SIZE`; the connection must close.
    TooLarge,
    Ready {
        header: usize,
        total: usize,
        ftype: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadOutcome {
    /// Stream still open; more data may follow.
    Open,
    /// FIN reached and all data drained.
    Finished,
    /// Peer reset its send half with this error code.
    Reset(u64),
}

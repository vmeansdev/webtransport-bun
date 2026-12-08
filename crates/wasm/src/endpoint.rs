//! Sans-IO WebTransport endpoint: quinn-proto QUIC + a minimal H3/WT session
//! layer. JS owns UDP, timers, and event pumping; this type is pure protocol.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use bytes::{Bytes, BytesMut};
use quinn_proto::{
    ClientConfig, Connection, ConnectionHandle, DatagramEvent, Dir, Endpoint, EndpointConfig,
    EndpointEvent, Event as QuicEvent, IdleTimeout, SendDatagramError, ServerConfig, StreamEvent,
    StreamId, VarInt,
};
use web_time::Instant;

use crate::congestion::CongestionControlMode;
use crate::event::WtEvent;
use crate::governor::{
    Governor, PeerRateLimiter, RateLimitDimension, RateLimitSnapshot, Reservation, StreamKind,
    WasmLimits, WasmRateLimits,
};
use crate::h3;
use crate::spike;
use crate::ticket_store::{
    configure_client_early_data, configure_server_early_data, InMemoryTicketStore,
};

/// Opt-in process-local shared ticket store for Bun loopback client+server
/// (`shareProcess0RttTicketStore: true`). Default is per-endpoint isolation.
fn shared_0rtt_ticket_store() -> Arc<InMemoryTicketStore> {
    static STORE: OnceLock<Arc<InMemoryTicketStore>> = OnceLock::new();
    STORE
        .get_or_init(|| Arc::new(InMemoryTicketStore::new(256)))
        .clone()
}

/// TLS SNI / ticket-store key from a WebTransport authority.
///
/// Strips a trailing `:port` (including bracketed IPv6). Quinn `connect` and
/// ticket hydrate/dump must use the same host so 0-RTT tickets key correctly
/// for non-localhost authorities.
pub(crate) fn tls_server_name_from_authority(authority: &str) -> Option<String> {
    let authority = authority.trim();
    if authority.is_empty() {
        return None;
    }
    let host = if let Some(rest) = authority.strip_prefix('[') {
        match rest.find(']') {
            Some(end) => &rest[..end],
            None => authority,
        }
    } else if let Some((h, port)) = authority.rsplit_once(':') {
        if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            h
        } else {
            authority
        }
    } else {
        authority
    };
    let host = host.trim();
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

#[cfg(test)]
pub(crate) fn shared_0rtt_client_ticket_count(server_name: &str) -> usize {
    let Some(host) = tls_server_name_from_authority(server_name) else {
        return 0;
    };
    shared_0rtt_ticket_store().client_ticket_count(&host)
}

fn ticket_store_for_0rtt(share_process: bool) -> Arc<InMemoryTicketStore> {
    if share_process {
        shared_0rtt_ticket_store()
    } else {
        Arc::new(InMemoryTicketStore::new(256))
    }
}

/// Process-shared client crypto for `shareProcess0RttTicketStore`. A fresh
/// endpoint offers 0-RTT from tickets a prior endpoint minted only with the
/// same crypto config (rustls resumes only into a compatible config), so it is
/// shared; the transport is each endpoint's own, built from its limits.
fn shared_0rtt_accept_any_client_crypto(
) -> Result<Arc<quinn_proto::crypto::rustls::QuicClientConfig>, String> {
    static CRYPTO: OnceLock<Arc<quinn_proto::crypto::rustls::QuicClientConfig>> = OnceLock::new();
    if let Some(crypto) = CRYPTO.get() {
        return Ok(Arc::clone(crypto));
    }
    let mut crypto = spike::client_crypto()
        .map_err(|error| format!("E_INTERNAL: client crypto config: {error}"))?;
    configure_client_early_data(&mut crypto, true, shared_0rtt_ticket_store());
    let qcc = quinn_proto::crypto::rustls::QuicClientConfig::try_from(crypto)
        .map_err(|error| format!("E_INTERNAL: invalid QUIC client config: {error}"))?;
    Ok(Arc::clone(CRYPTO.get_or_init(|| Arc::new(qcc))))
}

/// A peer-accepted stream being classified and read.
struct InStream {
    /// First varint on the stream: H3 stream/frame type. None until decoded.
    kind: Option<u64>,
    is_bidi: bool,
    /// For WT streams: whether the session-id varint has been consumed.
    sid_read: bool,
    /// WT session id (CONNECT stream id) once the sid varint is read.
    wt_session_id: Option<u64>,
    /// WT stream handle once classified as a WebTransport stream.
    handle: Option<u32>,
    /// Server request/CONNECT stream passed admission (cap + rate limit).
    connect_admitted: bool,
    buf: Vec<u8>,
}

/// The credit we grant the peer on one session, and whether that peer has
/// shown it runs session flow control (sent any flow-control capsule on it).
struct RecvRecord {
    flow: crate::flow_control::RecvFlow,
    peer_sent_capsule: bool,
}

/// Give back the credit of one peer stream on `session_id`. A session without a
/// record (single-session endpoint, or already ended) has nothing to give back.
fn release_recv_credit(recv_flow: &mut HashMap<StreamId, RecvRecord>, session_id: u64, bidi: bool) {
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
struct PendingOut {
    buf: Vec<u8>,
    fin: bool,
}

/// Cap on queued protocol bytes per stream. Protocol writes are a few bytes
/// each; a connection that stays blocked past this is peer-induced load.
const MAX_PENDING_PROTOCOL_BYTES: usize = 64 * 1024;

/// `send_datagram` refused a payload because the queued-byte budget cannot fit
/// it right now. The host parks a server send on it and fails a client send.
pub(crate) const DATAGRAM_BUDGET_FULL: &str = "E_WOULD_BLOCK: datagram byte budget full";

/// Client secondary CONNECT awaiting a 200 response.
struct PendingClientConnect {
    rx: Vec<u8>,
    deadline: Option<Instant>,
}

#[derive(Default)]
struct Session {
    /// Protocol bytes waiting for send credit, per QUIC send stream.
    pending_out: HashMap<StreamId, PendingOut>,
    authority: String,
    peer_settings: Option<h3::PeerSettings>,
    control_send_stream: Option<StreamId>,
    /// Primary CONNECT bidi stream id (client: self-opened; server: first
    /// accepted). Session id for datagrams/streams is this stream's id.
    connect_stream: Option<StreamId>,
    /// Additional established CONNECT stream ids (multi-session). Together with
    /// `connect_stream` these are the live WT sessions on this QUIC connection.
    extra_sessions: HashSet<StreamId>,
    /// CONNECT streams of sessions we closed, whose receive half is stopped
    /// once the peer acknowledges our close capsule and FIN. Sending the
    /// STOP_SENDING with the capsule makes Chromium report a lost connection
    /// instead of the close code.
    connect_stop_after_fin_ack: HashSet<StreamId>,
    /// Client: secondary CONNECTs awaiting SETTINGS/200 (keyed by stream id).
    pending_client_connects: HashMap<StreamId, PendingClientConnect>,
    /// True when we (client) opened the primary CONNECT stream ourselves.
    connect_self_opened: bool,
    established: bool,
    /// Set once the *primary* WT session has been closed (graceful CONNECT-stream
    /// end), so Closed is emitted exactly once for the connection teardown path.
    connect_closed: bool,
    /// Deadline by which the connection must have carried a session. Before
    /// the first session is established it bounds a handshake that would
    /// otherwise hang forever because QUIC keep-alives defeat the idle timeout
    /// (failure). Once a session has existed it is re-armed to the grace
    /// period whenever the last session ends and disarmed by the next one
    /// (clean close). Cleared while any session is live.
    connect_deadline: Option<Instant>,
    connect_rx: Vec<u8>,
    control_rx: Vec<u8>,
    /// Inbound QPACK encoder-stream bytes awaiting instruction parse.
    qpack_encoder_rx: Vec<u8>,
    /// Inbound QPACK decoder-stream bytes (peer ACKs / ICI).
    qpack_decoder_rx: Vec<u8>,
    /// Our outbound QPACK decoder stream (for section acks / ICI).
    qpack_decoder_send: Option<StreamId>,
    /// Our outbound QPACK encoder stream (capacity / inserts).
    qpack_encoder_send: Option<StreamId>,
    /// Decoder-side dynamic QPACK table (matches advertised SETTINGS; default 0).
    qpack_decoder: h3::QpackDecoder,
    /// Encoder-side dynamic QPACK table for outbound HEADERS when capacity > 0.
    qpack_encoder: h3::QpackEncoder,
    /// Header streams currently waiting on QPACK inserts (Blocked). Counted
    /// against SETTINGS_QPACK_BLOCKED_STREAMS.
    qpack_blocked_streams: HashSet<StreamId>,
    /// Stream id → Required Insert Count for sections we emitted (section-ack → KRC).
    pending_section_ric: HashMap<u64, u64>,
    /// Peer-accepted streams (uni + bidi) being classified/read.
    in_streams: HashMap<StreamId, InStream>,
    /// Session capsules (§6) arriving on an established CONNECT stream, keyed by
    /// that stream id. Handles capsules fragmented across DATA frames.
    capsules: HashMap<StreamId, crate::capsule::CapsuleAssembler>,
    /// What the peer lets us send on each live session, keyed by the CONNECT
    /// stream id like `capsules`. A session without a record is not limited.
    flow: HashMap<StreamId, crate::flow_control::SendFlow>,
    /// What we grant the peer on each live session, keyed like `flow`. Exists
    /// only when local `wt_max_sessions > 1`; a missing record means flow
    /// control does nothing for that session.
    recv_flow: HashMap<StreamId, RecvRecord>,
    /// Client secondary CONNECT streams after their 200: undecoded H3 frame
    /// bytes. Unlike the primary/server paths these have no other rx buffer.
    extra_rx: HashMap<StreamId, Vec<u8>>,
    /// Self-opened bidi WT streams: id -> handle (inbound is raw WT data).
    self_bidi: HashMap<StreamId, u32>,
    /// Inbound datagrams the endpoint dropped per live session (over the
    /// ingress rate or the queued-byte budget), keyed by session id, for
    /// `getStats().datagrams.droppedIncoming`.
    datagrams_dropped: HashMap<u64, u64>,
}

impl Session {
    /// Count of live + pending WebTransport sessions on this QUIC connection.
    /// Pending client CONNECTs count toward `SETTINGS_WT_MAX_SESSIONS` so
    /// callers cannot open unbounded secondary streams while waiting on 200.
    fn active_wt_count(&self) -> usize {
        let primary = if primary_wt_session_live(
            self.established,
            self.connect_closed,
            self.connect_stream.is_some(),
        ) {
            1
        } else {
            0
        };
        primary + self.extra_sessions.len() + self.pending_client_connects.len()
    }

    fn is_wt_connect(&self, id: StreamId) -> bool {
        self.connect_stream == Some(id) || self.extra_sessions.contains(&id)
    }

    fn all_connect_streams(&self) -> impl Iterator<Item = StreamId> + '_ {
        self.connect_stream
            .into_iter()
            .chain(self.extra_sessions.iter().copied())
    }

    /// CONNECT streams whose WT session is still live. A closed primary drops
    /// out while its extra sessions (and the QUIC connection) keep running, so
    /// inbound streams naming the dead session are rejected rather than
    /// demuxed onto it.
    fn live_connect_streams(&self) -> impl Iterator<Item = StreamId> + '_ {
        self.connect_stream
            .filter(|_| !self.connect_closed)
            .into_iter()
            .chain(self.extra_sessions.iter().copied())
    }

    /// Resolve a session id for operations that need a working session
    /// (datagrams, streams, drain): established and not yet closed. A closed
    /// primary or a CONNECT still awaiting its answer does not resolve.
    fn resolve_wt_session(&self, session_id: u64) -> Option<StreamId> {
        self.connect_stream
            .filter(|_| self.established && !self.connect_closed)
            .into_iter()
            .chain(self.extra_sessions.iter().copied())
            .find(|sid| u64::from(*sid) == session_id)
    }

    /// Resolve a session id that may still be closed or aborted: a live
    /// session, or a CONNECT that has not been answered yet. A session that
    /// already ended resolves to nothing, so closing it twice is a no-op.
    fn resolve_closable_session(&self, session_id: u64) -> Option<StreamId> {
        self.live_connect_streams()
            .chain(self.pending_client_connects.keys().copied())
            .find(|sid| u64::from(*sid) == session_id)
    }

    /// Resolve a datagram quarter-session-id to its CONNECT stream (session id).
    fn session_for_qsid(&self, qsid: u64) -> Option<StreamId> {
        self.live_connect_streams()
            .find(|sid| u64::from(*sid) / 4 == qsid)
    }
}

pub struct WtEndpoint {
    inner: Endpoint,
    is_server: bool,
    peer_addr: SocketAddr,
    conns: HashMap<ConnectionHandle, Connection>,
    /// Connections already torn down that quinn still holds in its closing or
    /// draining period (RFC 9000 §10.2). Nothing else of theirs is kept; they
    /// stay only so a packet the peer sent before it saw our close is answered
    /// with the close again rather than a stateless reset, which a peer that
    /// processes both before reporting reads as "connection reset" instead of
    /// the close code. Retired when quinn reports them drained (three PTOs),
    /// or at once, oldest first, past `maxSessions + maxHandshakesInFlight`
    /// of them (every connection the endpoint could hold open at once), so a
    /// burst of closes cannot keep more than that for three PTOs.
    closing: HashMap<ConnectionHandle, Connection>,
    /// When each `closing` entry started closing, as a sequence number: the
    /// lowest is the one retired early.
    closing_seq: HashMap<ConnectionHandle, u64>,
    next_closing_seq: u64,
    sessions: HashMap<ConnectionHandle, Session>,
    handle_to_id: HashMap<ConnectionHandle, u32>,
    id_to_handle: HashMap<u32, ConnectionHandle>,
    next_id: u32,
    /// WT stream handle -> (connection, quinn stream id).
    stream_index: HashMap<u32, (ConnectionHandle, StreamId)>,
    /// Reverse of `stream_index`: (connection, quinn stream id) -> handle, so
    /// resolving a StreamId to its WT handle is O(1) (kept in sync via
    /// `index_insert`/`index_remove`).
    rev_index: HashMap<(ConnectionHandle, StreamId), u32>,
    /// WT stream handle -> session_id (for session-scoped teardown).
    stream_sessions: HashMap<u32, u64>,
    /// Connections the engine closed itself (`close_conn_protocol_error`,
    /// `fail_session_before_establish`). quinn never reports those back as
    /// `ConnectionLost::LocallyClosed`, so `reap_locally_closed` retires them
    /// at the end of the next public call. Membership is also what keeps
    /// `ConnectionClosed` from being emitted twice.
    locally_closed: HashSet<ConnectionHandle>,
    /// Latest caller-supplied time, for engine-initiated closes that have no
    /// `now` of their own.
    last_now: Instant,
    /// Per-connection `drive` calls, so tests can assert which connections a
    /// packet or timer touched.
    #[cfg(test)]
    drive_counts: HashMap<ConnectionHandle, u64>,
    /// WT stream handles the consumer paused: their recv data stays in quinn's
    /// buffer (exerting QUIC flow control on the sender) until resumed.
    paused: HashSet<u32>,
    /// Per-handle completion bits (HALF_RECV/HALF_SEND). A stream's index
    /// entry is released only when BOTH halves are done, so bidi streams do
    /// not leak and uni streams release as soon as their single half ends.
    half_done: HashMap<u32, u8>,
    next_stream: u32,
    events: VecDeque<WtEvent>,
    event_reservations: VecDeque<Option<Reservation>>,
    /// The server's QUIC config, kept so its transport can be rebuilt when
    /// `wt_max_sessions` changes.
    server_config: Option<ServerConfig>,
    client_config: Option<ClientConfig>,
    /// What the QUIC transport is built from; `None` when it is not ours to
    /// rebuild (the shared accept-any 0-RTT client config).
    transport_settings: Option<TransportSettings>,
    endpoint_tx: Vec<(Vec<u8>, SocketAddr)>,
    /// Scratch for quinn's stateless responses (retry / version negotiation).
    /// Reused across `recv` calls; cleared on entry, never read before use.
    stateless_resp: Vec<u8>,
    governor: Governor,
    rate_limiter: PeerRateLimiter,
    handshake_reservations: HashMap<ConnectionHandle, Reservation>,
    session_reservations: HashMap<ConnectionHandle, Reservation>,
    stream_reservations: HashMap<u32, Reservation>,
    capacity_waiters: CapacityWaitQueue,
    handshake_timeout_ms: u64,
    idle_timeout_ms: u64,
    /// SETTINGS_WT_MAX_SESSIONS advertised and enforced per QUIC connection.
    /// Default is ≥ 2 for multi-session proof; clamped to
    /// `1..=WT_MAX_SESSIONS_HARD_CAP`. Independent of governor `maxSessions`
    /// (global concurrent admission).
    wt_max_sessions: u64,
    /// Test-only: extra (id, value) pairs appended to our SETTINGS.
    #[cfg(test)]
    test_extra_settings: Vec<(u64, u64)>,
    /// Opt-in QUIC TLS 1.3 early data (0-RTT). When true, client/server rustls
    /// configs accept/offer early data with an [`InMemoryTicketStore`].
    enable_0rtt: bool,
    /// Hot-path ticket store when `enable_0rtt` (shared or per-endpoint).
    /// Retained so JS can dump/hydrate opaque client tickets across endpoints.
    ticket_store: Option<Arc<InMemoryTicketStore>>,
    /// Remaining local drive rounds after Connected so NewSessionTicket can
    /// be emitted/consumed (mirrors the unit-harness 64-iteration flush).
    nst_flush_remaining: HashMap<ConnectionHandle, u8>,
    /// Cumulative SessionClosed events (extra-session or timed-out CONNECT).
    session_closed_count: u64,
    /// Local QPACK SETTINGS (advertised + decoder bound). Default disabled (0).
    qpack_settings: h3::QpackLocalSettings,
    last_error: Option<Cow<'static, str>>,
    /// Live TLS resolver when the server was built with rotatable certs.
    tls_resolver: Option<crate::server_tls::LiveServerCertResolver>,
}

fn clamp_varint_to_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Remap an outbound WebTransport application error code onto its QUIC
/// stream-error code per draft §4.4. The image is always < 2^62, so the VarInt
/// conversion never fails; `VarInt::MAX` is an unreachable safety fallback.
fn remap_wt_app_error(code: u32) -> VarInt {
    VarInt::from_u64(crate::wt_error::remap_application_error(code)).unwrap_or(VarInt::MAX)
}

/// The application code behind a peer's RESET_STREAM / STOP_SENDING on a WT
/// stream (§4.4 inverse), or `None` for `WT_SESSION_GONE`: the peer's session
/// ended under the stream, which is not a stream error. The session-close
/// sweep reports such a stream as `E_SESSION_CLOSED`, as native does. Any
/// other code outside the WT application range passes through clamped to
/// u32, matching native's `stream_fault::peer_app_code`.
fn classify_peer_stream_code(value: u64) -> Option<u32> {
    if value == u64::from(crate::wt_error::WT_SESSION_GONE) {
        return None;
    }
    Some(
        crate::wt_error::unmap_application_error(value)
            .unwrap_or_else(|| clamp_varint_to_u32(value)),
    )
}

/// Default SETTINGS_WT_MAX_SESSIONS (≥ 2 for multi-session proof). JS bridge
/// may override via optional `wtMaxSessions`; otherwise this Rust default applies.
const WT_MAX_SESSIONS_DEFAULT: u64 = 2;
/// Hard upper bound for per-connection WT sessions (DoS / resource cap).
const WT_MAX_SESSIONS_HARD_CAP: u64 = 256;

/// Credit we grant by capsule when a session is established (all three
/// capsules, on every session, whenever local `wt_max_sessions > 1`). Safari on
/// macOS 26 waits for it before opening any stream; no browser objects to it.
/// The stream limits start at the configured per-session stream caps and are
/// replenished as the peer's streams finish (`RecvFlow`). The data limit is the
/// largest value the draft allows (2^62-1) and stays there: quinn-proto does
/// not expose the final size of a stream the peer resets, so a real data
/// window would drift. Measured in
/// `.scratch/wasm-flow-control/evidence-2026-12-06.md`.
const GRANT_MAX_DATA: u64 = (1 << 62) - 1;

/// The initial limits of a true multi-session peer: both sides allow more than
/// one session and the peer announced the draft-13 max-sessions codepoint, so
/// its `WT_INITIAL_MAX_*` SETTINGS are authoritative. The draft-07 codepoint
/// alone does not count: an older build of this engine sends it and never
/// grants credit.
fn true_multi_session_limits(
    local_max_sessions: u64,
    peer: &h3::PeerSettings,
) -> Option<crate::flow_control::InitialLimits> {
    (local_max_sessions > 1 && peer.max_sessions_d13 > 1).then_some(
        crate::flow_control::InitialLimits {
            streams_bidi: peer.wt_initial_max_streams_bidi,
            streams_uni: peer.wt_initial_max_streams_uni,
            data: peer.wt_initial_max_data,
        },
    )
}

/// Native's per-session stream ceiling and the headroom it adds to the QUIC
/// stream limit for HTTP/3's own streams (`crates/native/src/limits.rs`).
const QUIC_STREAMS_PER_SESSION_CEILING: u64 = 65_536;
const QUIC_STREAM_HEADROOM: u64 = 16;

/// Concurrent peer streams of one type QUIC lets a connection open: what
/// native allows its one session (the cap plus headroom) for each session the
/// connection may carry, at most native's per-connection ceiling. Never below
/// what the per-session caps admit, so those caps, not QUIC, refuse streams.
fn quic_stream_concurrency(per_session_cap: usize, max_sessions: u64) -> VarInt {
    let per_session =
        (per_session_cap as u64).min(QUIC_STREAMS_PER_SESSION_CEILING) + QUIC_STREAM_HEADROOM;
    let total = per_session
        .saturating_mul(max_sessions)
        .min(QUIC_STREAMS_PER_SESSION_CEILING + QUIC_STREAM_HEADROOM);
    VarInt::from_u64(total).unwrap_or(VarInt::MAX)
}

const QUIC_VARINT_MAX: u64 = (1 << 62) - 1;

/// Smallest QUIC stream window: HTTP/3's own streams (the CONNECT request,
/// SETTINGS, QPACK) share the windows with stream data and must always fit,
/// or a tiny byte budget would stall the handshake.
const MIN_QUIC_STREAM_WINDOW: u64 = 16 * 1024;

fn quic_stream_window(limits: &WasmLimits) -> u64 {
    (limits.max_queued_bytes_per_stream as u64)
        .max(limits.max_datagram_size as u64)
        .clamp(MIN_QUIC_STREAM_WINDOW, QUIC_VARINT_MAX)
}

/// The inputs of the endpoint's QUIC transport config.
#[derive(Clone, Copy)]
struct TransportSettings {
    idle_timeout: IdleTimeout,
    /// `None` on a server, as native: a server that pinged would keep every
    /// quiet client open and its `idleTimeoutMs` would never fire.
    keep_alive_ms: Option<u64>,
    congestion_control: CongestionControlMode,
    streams_bidi: usize,
    streams_uni: usize,
    /// QUIC window of one stream, as native derives it: the per-stream byte
    /// budget, never below one datagram or [`MIN_QUIC_STREAM_WINDOW`].
    stream_window: u64,
    /// Native's connection windows for its one session: the per-session byte
    /// budget, never below one stream window.
    session_window: u64,
}

impl TransportSettings {
    // Without an idle timeout a dead peer is NEVER detected and readers hang
    // forever. A client's keep-alives stop its own healthy-but-quiet session
    // from idling out; a server sends none, so its idle timeout ends a quiet
    // session the client pings more slowly than that. Timeouts surface through
    // `next_timeout_ms`, which the JS driver already schedules.
    fn build(&self, max_sessions: u64) -> Arc<quinn_proto::TransportConfig> {
        let mut tc = quinn_proto::TransportConfig::default();
        tc.max_idle_timeout(Some(self.idle_timeout));
        tc.keep_alive_interval(self.keep_alive_ms.map(std::time::Duration::from_millis));
        tc.max_concurrent_bidi_streams(quic_stream_concurrency(self.streams_bidi, max_sessions));
        tc.max_concurrent_uni_streams(quic_stream_concurrency(self.streams_uni, max_sessions));
        // Bytes the peer may send before we read them, and bytes we may have
        // written that the peer has not acknowledged, are bounded by the byte
        // budgets as on native, per session the connection may carry.
        let connection_window = self
            .session_window
            .saturating_mul(max_sessions)
            .min(QUIC_VARINT_MAX);
        tc.stream_receive_window(VarInt::from_u64(self.stream_window).unwrap_or(VarInt::MAX));
        tc.receive_window(VarInt::from_u64(connection_window).unwrap_or(VarInt::MAX));
        tc.send_window(connection_window);
        self.congestion_control.apply(&mut tc);
        Arc::new(tc)
    }
}

fn clamp_wt_max_sessions(value: u64) -> u64 {
    value.clamp(1, WT_MAX_SESSIONS_HARD_CAP)
}

/// Whether the primary CONNECT session still counts as live.
fn primary_wt_session_live(
    established: bool,
    connect_closed: bool,
    has_connect_stream: bool,
) -> bool {
    established && !connect_closed && has_connect_stream
}

/// Client sessions awaiting CONNECT answers contribute a deadline.
fn should_track_connect_deadline(established: bool, connect_closed: bool) -> bool {
    !established && !connect_closed
}

/// Pick the sooner of two deadlines (used by `next_timeout_ms`).
fn sooner_deadline(current: Option<Instant>, candidate: Instant) -> Option<Instant> {
    Some(match current {
        Some(s) if s <= candidate => s,
        _ => candidate,
    })
}

/// Push a buffered UDP payload only when both a destination and bytes exist.
fn push_transmit_if_ready(
    out: &mut Vec<(Vec<u8>, SocketAddr)>,
    buf: Vec<u8>,
    dest: Option<SocketAddr>,
) {
    if let Some(destination) = dest {
        if !buf.is_empty() {
            out.push((buf, destination));
        }
    }
}

/// Backpressure when the byte budget is exhausted and the stream made no
/// progress (still open). Shared by peer-accepted and self-bidi read pumps.
fn should_backpressure_zero_progress_read(
    read_limit: usize,
    made_progress: bool,
    outcome_open: bool,
) -> bool {
    read_limit == 0 && !made_progress && outcome_open
}

/// Emit StreamData when there is payload or a FIN/terminal signal.
fn should_emit_stream_payload(payload_empty: bool, finished: bool) -> bool {
    !payload_empty || finished
}

/// Emit a self-bidi chunk when bytes arrived or the half finished.
fn should_emit_self_bidi_chunk(made_progress: bool, finished: bool) -> bool {
    made_progress || finished
}

/// Convert a soonest-deadline instant into the JS-facing timeout ms value.
fn next_timeout_value(now: Instant, soonest: Option<Instant>) -> f64 {
    match soonest {
        Some(t) if t > now => (t - now).as_secs_f64() * 1000.0,
        Some(_) => 0.0,
        None => -1.0,
    }
}

/// Client CONNECT deadline has elapsed without establish/close.
fn connect_deadline_expired(
    established: bool,
    connect_closed: bool,
    deadline: Option<Instant>,
    now: Instant,
) -> bool {
    !established && !connect_closed && deadline.is_some_and(|d| d <= now)
}

/// A connection that finished its handshake and has no session left
/// (live or awaiting its answer) is on the grace-period deadline.
fn session_less_after_handshake(established: bool, live_sessions: usize) -> bool {
    established && live_sessions == 0
}

/// The grace period of a session-less connection has run out.
fn idle_deadline_expired(
    established: bool,
    live_sessions: usize,
    deadline: Option<Instant>,
    now: Instant,
) -> bool {
    session_less_after_handshake(established, live_sessions) && deadline.is_some_and(|d| d <= now)
}

/// Whether an outbound datagram exceeds local and/or negotiated size caps.
fn datagram_payload_exceeds_caps(
    payload_len: usize,
    local_limit: usize,
    negotiated: Option<usize>,
) -> bool {
    payload_len > local_limit || negotiated.is_some_and(|max| payload_len > max)
}

/// Stop pumping a stream once it is no longer open or made no progress.
fn should_stop_read_batch(outcome_open: bool, made_progress: bool) -> bool {
    !outcome_open || !made_progress
}

/// Wait when a read needs host event slots that are currently unavailable.
fn should_wait_for_event_slots(required_slots: usize, has_capacity: bool) -> bool {
    required_slots != 0 && !has_capacity
}

/// Rejected WT bidi streams need their local send half reset as well.
fn should_reset_send_on_wt_reject(bidi: bool) -> bool {
    bidi
}

/// SETTINGS_QPACK_BLOCKED_STREAMS = 0 forbids waiting on encoder inserts.
fn qpack_blocking_forbidden(max_blocked_streams: u64) -> bool {
    max_blocked_streams == 0
}

/// Record a Blocked header stream, or close the connection when over the
/// advertised SETTINGS_QPACK_BLOCKED_STREAMS cap (including max=0).
/// When `stream_id` is `None` (primary CONNECT not yet indexed), only the
/// max=0 fail-closed check applies.
fn note_qpack_header_blocked(
    sessions: &mut HashMap<ConnectionHandle, Session>,
    h: ConnectionHandle,
    stream_id: Option<StreamId>,
) -> Result<(), &'static [u8]> {
    let Some(s) = sessions.get_mut(&h) else {
        return Ok(());
    };
    let max_blocked = s.qpack_decoder.max_blocked_streams();
    if qpack_blocking_forbidden(max_blocked) {
        return Err(b"QPACK blocked streams not permitted");
    }
    let Some(stream_id) = stream_id else {
        return Ok(());
    };
    let max = usize::try_from(max_blocked).unwrap_or(usize::MAX);
    let already = s.qpack_blocked_streams.contains(&stream_id);
    if !already && s.qpack_blocked_streams.len() >= max {
        return Err(b"QPACK blocked stream limit exceeded");
    }
    s.qpack_blocked_streams.insert(stream_id);
    Ok(())
}

fn clear_qpack_header_blocked(
    sessions: &mut HashMap<ConnectionHandle, Session>,
    h: ConnectionHandle,
    stream_id: StreamId,
) {
    if let Some(s) = sessions.get_mut(&h) {
        s.qpack_blocked_streams.remove(&stream_id);
    }
}

/// Pure decision helper for capacity / admission style guards (unit-tested).
fn endpoint_guard_decision(
    is_server: bool,
    rate_limited: bool,
    queue_full: bool,
    established: bool,
) -> u8 {
    if rate_limited {
        1
    } else if queue_full {
        2
    } else if is_server {
        if established {
            3
        } else {
            4
        }
    } else if established {
        5
    } else {
        6
    }
}

/// Whether a quinn read chunk carried application bytes.
fn chunk_carries_payload(byte_len: usize) -> bool {
    byte_len != 0
}

/// How many pending host events a read of this classified stream may enqueue.
fn required_slots_for_in_stream(kind: Option<u64>, is_bidi: bool, has_handle: bool) -> usize {
    match kind {
        Some(h3::stream_type::CONTROL)
        | Some(h3::stream_type::QPACK_ENCODER)
        | Some(h3::stream_type::QPACK_DECODER) => 0,
        Some(h3::frame::HEADERS) if is_bidi => 0,
        Some(h3::stream_type::WT_UNI) | Some(h3::frame::WT_BIDI) if has_handle => 1,
        Some(h3::stream_type::WT_UNI) | Some(h3::frame::WT_BIDI) => 2,
        Some(_) => 0,
        None => 2,
    }
}

/// Close code reported for a QUIC idle timeout, with the bare reason
/// `E_SESSION_IDLE_TIMEOUT`: the same pair the native engine reports.
const IDLE_TIMEOUT_CLOSE_CODE: u32 = 3990;

/// Close code for a session refused over `maxSessions`, with reason
/// `E_LIMIT_EXCEEDED`: the pair the native server sends.
const LIMIT_EXCEEDED_CLOSE_CODE: u32 = 3992;

/// What a lost connection reports: an optional last error, the close code,
/// and the close reason its sessions see.
type ConnectionLost = (Option<String>, u32, String);

/// Map a quinn connection-loss reason to what the Closed event reports. The
/// reason is the peer's own for an application close, as on native, and the
/// error otherwise. `None` means the Closed event was already emitted by a
/// local close.
fn connection_lost_signal(reason: &quinn_proto::ConnectionError) -> Option<ConnectionLost> {
    let with_detail = |(error, code): (Option<String>, u32)| {
        let detail = error.clone().unwrap_or_default();
        (error, code, detail)
    };
    match reason {
        quinn_proto::ConnectionError::LocallyClosed => None,
        quinn_proto::ConnectionError::ApplicationClosed(app) => {
            let code = u64::from(app.error_code).try_into().unwrap_or(u32::MAX);
            if code == LIMIT_EXCEEDED_CLOSE_CODE {
                return Some(with_detail((
                    Some(format!(
                        "E_LIMIT_EXCEEDED: server refused the session (code {code})"
                    )),
                    code,
                )));
            }
            Some((
                None,
                code,
                String::from_utf8_lossy(&app.reason).into_owned(),
            ))
        }
        // A server at an admission cap (native: maxHandshakesInFlight; wasm:
        // handshake rate or maxHandshakesInFlight) refuses the connection.
        // Covered end-to-end only, like the TLS arm below.
        quinn_proto::ConnectionError::ConnectionClosed(close)
            if close.error_code == quinn_proto::TransportErrorCode::CONNECTION_REFUSED =>
        {
            Some(with_detail((
                Some(
                    "E_LIMIT_EXCEEDED: server refused the connection (admission limit; retry with backoff)"
                        .to_string(),
                ),
                0,
            )))
        }
        quinn_proto::ConnectionError::TimedOut => Some(with_detail((
            Some("E_SESSION_IDLE_TIMEOUT".to_string()),
            IDLE_TIMEOUT_CLOSE_CODE,
        ))),
        // A rejected certificate arrives as a QUIC CRYPTO_ERROR carrying the
        // TLS alert. Without this it is indistinguishable from any other
        // transport loss: close code 0 and no diagnostic, which is exactly how
        // a bad `caPem`/pin set fails.
        _ => Some(with_detail((tls_alert_error(reason), 0))),
    }
}

/// QUIC wraps a TLS alert as CRYPTO_ERROR, i.e. `0x100 + alert` (RFC 9001 §4.8).
fn tls_alert_error(reason: &quinn_proto::ConnectionError) -> Option<String> {
    const CRYPTO_ERROR: std::ops::Range<u64> = 0x100..0x200;
    let code = match reason {
        quinn_proto::ConnectionError::TransportError(error) => u64::from(error.code),
        // Covered end-to-end only (the peer rejecting our cert): quinn's
        // `frame::ConnectionClose` is not publicly constructible, so this arm
        // cannot be reached from a unit test.
        quinn_proto::ConnectionError::ConnectionClosed(close) => u64::from(close.error_code),
        _ => return None,
    };
    if !CRYPTO_ERROR.contains(&code) {
        return None;
    }
    Some(format!(
        "E_TLS: handshake failed with TLS alert {}",
        code - CRYPTO_ERROR.start
    ))
}

/// Classify the first H3/WT stream-type varint for peer-accepted streams.
fn classify_peer_stream_kind(kind: u64, is_bidi: bool) -> PeerStreamClass {
    match kind {
        h3::stream_type::CONTROL => PeerStreamClass::Control,
        h3::frame::HEADERS if is_bidi => PeerStreamClass::ServerConnect,
        h3::stream_type::QPACK_ENCODER => PeerStreamClass::QpackEncoder,
        h3::stream_type::QPACK_DECODER => PeerStreamClass::QpackDecoder,
        h3::stream_type::WT_UNI | h3::frame::WT_BIDI => PeerStreamClass::WebTransport,
        _ => PeerStreamClass::Ignore,
    }
}

/// Count server request streams that are admitted but not yet latched as WT sessions.
fn count_unlatched_connect_streams(session: &Session) -> usize {
    session
        .in_streams
        .iter()
        .filter(|(id, st)| {
            st.connect_admitted
                && st.is_bidi
                && st.kind == Some(h3::frame::HEADERS)
                && !session.is_wt_connect(**id)
        })
        .count()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PeerStreamClass {
    Control,
    ServerConnect,
    QpackEncoder,
    QpackDecoder,
    WebTransport,
    Ignore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectStatusKind {
    Success,
    Interim,
    Failure,
}

fn classify_connect_status(status: Option<u16>) -> ConnectStatusKind {
    match status {
        Some(200..=299) => ConnectStatusKind::Success,
        Some(100..=199) => ConnectStatusKind::Interim,
        _ => ConnectStatusKind::Failure,
    }
}

/// Why a CONNECT that was answered with a failure status failed. A 429 is a
/// server's handshake rate limit (native and wasm servers both send it), which
/// a native client reports as `E_RATE_LIMITED` too.
fn connect_rejected_detail(status: Option<u16>) -> String {
    match status {
        Some(429) => {
            "E_RATE_LIMITED: server rejected WebTransport session request (status 429)".to_string()
        }
        Some(status) => {
            format!("E_SESSION_CLOSED: WebTransport CONNECT rejected with status {status}")
        }
        None => "E_SESSION_CLOSED: WebTransport CONNECT response had no valid status".to_string(),
    }
}

fn headers_are_webtransport_connect(headers: &[h3::HeaderField]) -> bool {
    headers
        .iter()
        .any(|(k, v)| k == ":method" && v == "CONNECT")
        && headers
            .iter()
            .any(|(k, v)| k == ":protocol" && v == "webtransport")
}
/// Stream-half completion bits for `WtEndpoint::half_done`.
const HALF_RECV: u8 = 1;
const HALF_SEND: u8 = 2;
/// Set on a peer stream that was counted against its session's stream credit;
/// its credit is given back when both halves are done.
const STREAM_COUNTED: u8 = 4;
/// Client keep-alive ping cadence — well under the idle timeout so a healthy
/// client session never idles out on its own timer.
const KEEP_ALIVE_INTERVAL_MS: u64 = 3_000;

/// Maximum size of a single buffered H3 control/CONNECT/HEADERS frame. A peer
/// advertising a larger frame length is closed with H3_EXCESSIVE_LOAD rather
/// than allowed to force unbounded per-connection buffering (memory-exhaustion
/// DoS). Also keeps the `flen as usize` cast safe on wasm32 (32-bit usize): the
/// length is checked against this cap (well below u32::MAX) before the cast.
const MAX_H3_FRAME_SIZE: u64 = 1 << 20; // 1 MiB
/// Bound non-application protocol parsing work per read batch.
const PROTOCOL_READ_CHUNK: usize = 64 * 1024;
/// Starting capacity for a read batch's scratch buffer. Sized to absorb the
/// usual multi-chunk read without regrowing, while staying far below the read
/// limits so a large budget cannot turn into a large speculative allocation.
const PROTOCOL_READ_BUF_CAP: usize = 4 * 1024;
const DATA_READ_BUF_CAP: usize = 16 * 1024;
/// Prevent one busy connection from monopolizing a host pump.
const MAX_READ_BATCHES_PER_PUMP: usize = 64;
/// Prevent one capacity change from waking every blocked connection at once.
const MAX_WAITERS_WOKEN_PER_CAPACITY_CHANGE: usize = 64;
/// H3_EXCESSIVE_LOAD (RFC 9114 §8.1).
const H3_EXCESSIVE_LOAD: u32 = 0x0107;

/// H3_INTERNAL_ERROR (RFC 9114 §8.1): used when the endpoint itself can no
/// longer service a connection (e.g. host reservation token space exhausted)
/// and fails closed instead of silently dropping payloads.
const H3_INTERNAL_ERROR: u32 = 0x0102;
/// H3_MESSAGE_ERROR (RFC 9114 §8.1): a malformed capsule on a CONNECT stream.
const H3_MESSAGE_ERROR: u32 = 0x010e;
/// QPACK_DECOMPRESSION_FAILED (RFC 9204 §7.4).
const QPACK_DECOMPRESSION_FAILED: u32 = 0x0200;
/// QPACK_ENCODER_STREAM_ERROR (RFC 9204 §7.4).
const QPACK_ENCODER_STREAM_ERROR: u32 = 0x0201;
/// QPACK_DECODER_STREAM_ERROR (RFC 9204 §7.4).
const QPACK_DECODER_STREAM_ERROR: u32 = 0x0202;
const MAX_PENDING_EVENTS: usize = 65_536;

#[derive(Default)]
struct CapacityWaitQueue {
    order: VecDeque<u32>,
    present: HashSet<u32>,
}

impl CapacityWaitQueue {
    fn enqueue(&mut self, conn: u32) {
        if self.present.insert(conn) {
            self.order.push_back(conn);
        }
    }

    fn pop_front(&mut self) -> Option<u32> {
        let conn = self.order.pop_front()?;
        self.present.remove(&conn);
        Some(conn)
    }

    fn len(&self) -> usize {
        self.order.len()
    }
}

/// Result of trying to read one H3 frame header from a buffer.
enum FrameHdr {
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

impl WtEndpoint {
    fn datagram_event_charge(data: &[u8]) -> usize {
        data.len().max(1)
    }

    fn stream_event_charge(data: &[u8], fin: bool) -> usize {
        if data.is_empty() && fin {
            0
        } else {
            data.len().max(1)
        }
    }

    /// Test/dev constructor. CLIENT endpoints built this way accept ANY server
    /// certificate — production clients must use [`Self::new_client_pinned`].
    pub fn new(is_server: bool, _addr: SocketAddr, peer_addr: SocketAddr) -> Result<Self, String> {
        Self::new_with_limits_and_rate_limits(
            is_server,
            _addr,
            peer_addr,
            WasmLimits::default(),
            WasmRateLimits::default(),
        )
    }

    pub fn new_with_limits(
        is_server: bool,
        _addr: SocketAddr,
        peer_addr: SocketAddr,
        limits: WasmLimits,
    ) -> Result<Self, String> {
        Self::new_with_limits_and_rate_limits(
            is_server,
            _addr,
            peer_addr,
            limits,
            WasmRateLimits::default(),
        )
    }

    pub fn new_with_limits_and_rate_limits(
        is_server: bool,
        _addr: SocketAddr,
        peer_addr: SocketAddr,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
    ) -> Result<Self, String> {
        Self::new_with_limits_rate_limits_and_0rtt(
            is_server,
            _addr,
            peer_addr,
            limits,
            rate_limits,
            false,
        )
    }

    /// Same as [`Self::new_with_limits_and_rate_limits`] with opt-in 0-RTT.
    pub fn new_with_limits_rate_limits_and_0rtt(
        is_server: bool,
        _addr: SocketAddr,
        peer_addr: SocketAddr,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
    ) -> Result<Self, String> {
        Self::new_with_limits_rate_limits_0rtt_and_ticket_share(
            is_server,
            _addr,
            peer_addr,
            limits,
            rate_limits,
            enable_0rtt,
            false,
        )
    }

    /// Opt-in 0-RTT with optional process-shared ticket store (loopback only).
    pub fn new_with_limits_rate_limits_0rtt_and_ticket_share(
        is_server: bool,
        _addr: SocketAddr,
        peer_addr: SocketAddr,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
    ) -> Result<Self, String> {
        Self::new_with_limits_rate_limits_0rtt_ticket_share_and_cc(
            is_server,
            _addr,
            peer_addr,
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            CongestionControlMode::Default,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_limits_rate_limits_0rtt_ticket_share_and_cc(
        is_server: bool,
        _addr: SocketAddr,
        peer_addr: SocketAddr,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        congestion_control: CongestionControlMode,
    ) -> Result<Self, String> {
        if is_server {
            let (cfg, _cert_der, resolver) = spike::server_crypto_with_resolver()?;
            let mut ep = Self::build(
                true,
                peer_addr,
                Some(cfg),
                None,
                limits,
                rate_limits,
                enable_0rtt,
                share_process_0rtt_ticket_store,
                congestion_control,
            )?;
            ep.tls_resolver = Some(resolver);
            Ok(ep)
        } else {
            Self::build(
                false,
                peer_addr,
                None,
                None,
                limits,
                rate_limits,
                enable_0rtt,
                share_process_0rtt_ticket_store,
                congestion_control,
            )
        }
    }

    /// Production client: pins the server certificate by SHA-256 of its DER
    /// (the browser's `serverCertificateHashes` trust model). The handshake
    /// fails unless the server presents a cert matching one of `hashes`.
    pub fn new_client_pinned(peer_addr: SocketAddr, hashes: Vec<[u8; 32]>) -> Result<Self, String> {
        Self::new_client_pinned_with_limits_and_rate_limits(
            peer_addr,
            hashes,
            WasmLimits::default(),
            WasmRateLimits::default(),
        )
    }

    pub fn new_client_pinned_with_limits(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        limits: WasmLimits,
    ) -> Result<Self, String> {
        Self::new_client_pinned_with_limits_and_rate_limits(
            peer_addr,
            hashes,
            limits,
            WasmRateLimits::default(),
        )
    }

    pub fn new_client_pinned_with_limits_and_rate_limits(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
    ) -> Result<Self, String> {
        Self::new_client_pinned_with_limits_rate_limits_and_0rtt(
            peer_addr,
            hashes,
            limits,
            rate_limits,
            false,
        )
    }

    /// Pinned client with opt-in 0-RTT / early data.
    pub fn new_client_pinned_with_limits_rate_limits_and_0rtt(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
    ) -> Result<Self, String> {
        Self::new_client_pinned_with_limits_rate_limits_0rtt_and_ticket_share(
            peer_addr,
            hashes,
            limits,
            rate_limits,
            enable_0rtt,
            false,
        )
    }

    pub fn new_client_pinned_with_limits_rate_limits_0rtt_and_ticket_share(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
    ) -> Result<Self, String> {
        Self::new_client_pinned_with_limits_rate_limits_0rtt_ticket_share_and_cc(
            peer_addr,
            hashes,
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            CongestionControlMode::Default,
        )
    }

    pub fn new_client_pinned_with_limits_rate_limits_0rtt_ticket_share_and_cc(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        congestion_control: CongestionControlMode,
    ) -> Result<Self, String> {
        Self::new_client_with_trust(
            peer_addr,
            crate::verify::ClientTrust::Pinned(hashes),
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            congestion_control,
        )
    }

    /// Client endpoint under an explicit trust model: hash pinning (the
    /// default) or verification against caller-supplied CA roots.
    pub fn new_client_with_trust(
        peer_addr: SocketAddr,
        trust: crate::verify::ClientTrust,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        congestion_control: CongestionControlMode,
    ) -> Result<Self, String> {
        let crypto = crate::verify::client_crypto(trust)?;
        Self::build(
            false,
            peer_addr,
            None,
            Some(crypto),
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            congestion_control,
        )
    }

    /// Build a server endpoint with a freshly generated P-256 cert; returns the
    /// endpoint and the base64 SHA-256 of the cert DER for `serverCertificateHashes`.
    pub fn new_with_generated_cert(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_limits(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            WasmLimits::default(),
        )
    }

    pub fn new_with_generated_cert_with_limits(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        limits: WasmLimits,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_limits_and_rate_limits(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            limits,
            WasmRateLimits::default(),
        )
    }

    pub fn new_with_generated_cert_with_limits_and_rate_limits(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_limits_rate_limits_and_0rtt(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            limits,
            rate_limits,
            false,
        )
    }

    /// Generated-cert server with opt-in 0-RTT / early data.
    pub fn new_with_generated_cert_with_limits_rate_limits_and_0rtt(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_limits_rate_limits_0rtt_and_ticket_share(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            limits,
            rate_limits,
            enable_0rtt,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_generated_cert_with_limits_rate_limits_0rtt_and_ticket_share(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_limits_rate_limits_0rtt_ticket_share_and_cc(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            CongestionControlMode::Default,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_generated_cert_with_limits_rate_limits_0rtt_ticket_share_and_cc(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        congestion_control: CongestionControlMode,
    ) -> Result<(Self, String), String> {
        let gen = crate::cert::generate(common_name, validity_days, not_before_unix)?;
        let hash = crate::cert::sha256_base64(&gen.cert_der);
        let (cfg, resolver) =
            crate::server_tls::server_config_with_live_resolver(gen.cert_der, gen.key_der)?;
        let mut ep = Self::build(
            true,
            peer_addr,
            Some(cfg),
            None,
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            congestion_control,
        )?;
        ep.tls_resolver = Some(resolver);
        Ok((ep, hash))
    }

    /// Server endpoint with caller-supplied PEM cert/key (atomic; no generate-then-rotate).
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_pem_cert_with_limits_rate_limits_0rtt_ticket_share_and_cc(
        peer_addr: SocketAddr,
        cert_pem: &str,
        key_pem: &str,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        congestion_control: CongestionControlMode,
    ) -> Result<(Self, String), String> {
        let key = crate::server_tls::certified_key_from_pem(cert_pem, key_pem)?;
        let hash = crate::server_tls::LiveServerCertResolver::new(
            Some(Arc::clone(&key)),
            crate::server_tls::UnknownSniPolicy::Reject,
        )
        .default_cert_hash_base64()
        .ok_or_else(|| "E_TLS: default cert hash missing after PEM parse".to_string())?;
        let (cfg, resolver) = crate::server_tls::server_config_with_live_resolver_key(key)?;
        let mut ep = Self::build(
            true,
            peer_addr,
            Some(cfg),
            None,
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            congestion_control,
        )?;
        ep.tls_resolver = Some(resolver);
        Ok((ep, hash))
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        is_server: bool,
        peer_addr: SocketAddr,
        server_cfg: Option<rustls::ServerConfig>,
        client_crypto: Option<rustls::ClientConfig>,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        congestion_control: CongestionControlMode,
    ) -> Result<Self, String> {
        limits.validate()?;
        rate_limits.validate()?;
        let governor = Governor::new(limits.clone())?;
        let rate_limiter = PeerRateLimiter::new(rate_limits, &limits)?;
        let handshake_timeout_ms = limits.handshake_timeout_ms;
        let idle_timeout_ms = limits.idle_timeout_ms;
        let ep_cfg = Arc::new(EndpointConfig::default());
        let transport_settings = TransportSettings {
            idle_timeout: IdleTimeout::try_from(std::time::Duration::from_millis(idle_timeout_ms))
                .map_err(|_| "E_INTERNAL: idleTimeoutMs exceeds QUIC varint range".to_string())?,
            keep_alive_ms: (!is_server)
                .then(|| KEEP_ALIVE_INTERVAL_MS.min((idle_timeout_ms / 3).max(1))),
            congestion_control,
            streams_bidi: limits.max_streams_per_session_bidi,
            streams_uni: limits.max_streams_per_session_uni,
            stream_window: quic_stream_window(&limits),
            session_window: (limits.max_queued_bytes_per_session as u64)
                .max(quic_stream_window(&limits))
                .min(QUIC_VARINT_MAX),
        };
        let transport = transport_settings.build(WT_MAX_SESSIONS_DEFAULT);
        let ticket_store = if enable_0rtt {
            Some(ticket_store_for_0rtt(share_process_0rtt_ticket_store))
        } else {
            None
        };
        let (inner, server_config, client_config, transport_settings) = if is_server {
            let mut cfg =
                server_cfg.ok_or_else(|| "E_INTERNAL: server config required".to_string())?;
            let store = ticket_store
                .clone()
                .unwrap_or_else(|| Arc::new(InMemoryTicketStore::new(1)));
            configure_server_early_data(&mut cfg, enable_0rtt, store);
            let qsc = quinn_proto::crypto::rustls::QuicServerConfig::try_from(cfg)
                .map_err(|error| format!("E_INTERNAL: invalid QUIC server config: {error}"))?;
            let mut server_config = ServerConfig::with_crypto(Arc::new(qsc));
            server_config.transport = transport;
            (
                Endpoint::new(ep_cfg, Some(Arc::new(server_config.clone())), true, None),
                Some(server_config),
                None,
                Some(transport_settings),
            )
        } else {
            let crypto =
                if enable_0rtt && share_process_0rtt_ticket_store && client_crypto.is_none() {
                    shared_0rtt_accept_any_client_crypto()?
                } else {
                    // Clone pinned/accept-any crypto so verifier Arcs stay shared across
                    // endpoints (required for rustls compatible_config after hydrate).
                    let mut crypto = match client_crypto {
                        Some(crypto) => crypto,
                        None => spike::client_crypto().map_err(|error| {
                            format!("E_INTERNAL: client crypto config: {error}")
                        })?,
                    };
                    let store = ticket_store
                        .clone()
                        .unwrap_or_else(|| Arc::new(InMemoryTicketStore::new(1)));
                    configure_client_early_data(&mut crypto, enable_0rtt, store);
                    Arc::new(
                        quinn_proto::crypto::rustls::QuicClientConfig::try_from(crypto).map_err(
                            |error| format!("E_INTERNAL: invalid QUIC client config: {error}"),
                        )?,
                    )
                };
            let mut client_config = ClientConfig::new(crypto);
            client_config.transport_config(transport);
            (
                Endpoint::new(ep_cfg, None, true, None),
                None,
                Some(client_config),
                Some(transport_settings),
            )
        };
        Ok(Self {
            inner,
            is_server,
            peer_addr,
            conns: HashMap::new(),
            closing: HashMap::new(),
            closing_seq: HashMap::new(),
            next_closing_seq: 0,
            sessions: HashMap::new(),
            handle_to_id: HashMap::new(),
            id_to_handle: HashMap::new(),
            next_id: 1,
            stream_index: HashMap::new(),
            rev_index: HashMap::new(),
            stream_sessions: HashMap::new(),
            locally_closed: HashSet::new(),
            last_now: Instant::now(),
            #[cfg(test)]
            drive_counts: HashMap::new(),
            paused: HashSet::new(),
            half_done: HashMap::new(),
            next_stream: 1,
            events: VecDeque::new(),
            event_reservations: VecDeque::new(),
            server_config,
            client_config,
            transport_settings,
            endpoint_tx: Vec::new(),
            stateless_resp: Vec::new(),
            governor,
            rate_limiter,
            handshake_reservations: HashMap::new(),
            session_reservations: HashMap::new(),
            stream_reservations: HashMap::new(),
            capacity_waiters: CapacityWaitQueue::default(),
            handshake_timeout_ms,
            idle_timeout_ms,
            wt_max_sessions: WT_MAX_SESSIONS_DEFAULT,
            #[cfg(test)]
            test_extra_settings: Vec::new(),
            enable_0rtt,
            ticket_store,
            nst_flush_remaining: HashMap::new(),
            session_closed_count: 0,
            qpack_settings: h3::QpackLocalSettings::disabled(),
            last_error: None,
            tls_resolver: None,
        })
    }

    /// Client: start a QUIC connection to the peer. Returns the connection id,
    /// or -1 if this is a server endpoint or quinn rejects the connect params
    /// (never panics — a wasm panic would poison the whole registry).
    pub fn connect(&mut self, authority: &str) -> i64 {
        let Some(cfg) = self.client_config.clone() else {
            self.set_last_error("E_INTERNAL: client config unavailable");
            return -1;
        };
        let now = Instant::now();
        let (handshake, session_reservation) = match self.admit_new_connection() {
            Ok(pair) => pair,
            Err(err) => {
                self.set_last_error(err);
                return -1;
            }
        };
        let Some(server_name) = tls_server_name_from_authority(authority) else {
            self.set_last_error("E_INVALID_ARGUMENT: empty authority host");
            return -1;
        };
        let (handle, conn) = match self.inner.connect(now, cfg, self.peer_addr, &server_name) {
            Ok(pair) => pair,
            Err(_) => {
                self.set_last_error("E_INTERNAL: quic connect rejected");
                return -1;
            }
        };
        let id = match self.register(handle) {
            Ok(id) => id,
            Err(err) => {
                self.set_last_error(err);
                return -1;
            }
        };
        self.conns.insert(handle, conn);
        let enc_cap = usize::try_from(self.qpack_settings.max_table_capacity).unwrap_or(0);
        let mut session = Session {
            qpack_decoder: h3::QpackDecoder::new(&self.qpack_settings),
            qpack_encoder: h3::QpackEncoder::awaiting_peer(enc_cap),
            ..Session::default()
        };
        authority.clone_into(&mut session.authority);
        session.connect_deadline =
            Some(now + std::time::Duration::from_millis(self.handshake_timeout_ms));
        self.sessions.insert(handle, session);
        self.handshake_reservations.insert(handle, handshake);
        self.session_reservations
            .insert(handle, session_reservation);
        i64::from(id)
    }

    fn register(&mut self, handle: ConnectionHandle) -> Result<u32, String> {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| "E_LIMIT_EXCEEDED: connection id space exhausted".to_string())?;
        self.handle_to_id.insert(handle, id);
        self.id_to_handle.insert(id, handle);
        Ok(id)
    }

    pub(crate) fn set_last_error(&mut self, error: impl Into<Cow<'static, str>>) {
        self.last_error = Some(error.into());
    }

    pub fn take_last_error(&mut self) -> Option<String> {
        self.last_error.take().map(String::from)
    }

    /// Configure SETTINGS_WT_MAX_SESSIONS (per QUIC connection). Clamped to
    /// `1..=WT_MAX_SESSIONS_HARD_CAP`. Must be called before the peer handshake
    /// completes so the control preamble advertises the intended value.
    pub fn set_wt_max_sessions(&mut self, max_sessions: u64) {
        self.wt_max_sessions = clamp_wt_max_sessions(max_sessions);
        let Some(settings) = &self.transport_settings else {
            return;
        };
        let transport = settings.build(self.wt_max_sessions);
        if let Some(server_config) = &mut self.server_config {
            server_config.transport = transport;
            self.inner
                .set_server_config(Some(Arc::new(server_config.clone())));
        } else if let Some(client_config) = &mut self.client_config {
            client_config.transport_config(transport);
        }
    }

    /// Test-only: extra (id, value) pairs appended to our SETTINGS. Must be
    /// set before the connection is made.
    #[cfg(test)]
    pub fn set_test_extra_settings(&mut self, pairs: Vec<(u64, u64)>) {
        self.test_extra_settings = pairs;
    }

    /// Test-only: write one varint-valued capsule on an established session's
    /// CONNECT stream. Returns false when the session does not resolve.
    #[cfg(test)]
    pub fn send_test_session_capsule(
        &mut self,
        conn_id: u32,
        session_id: u64,
        kind: u64,
        value: u64,
    ) -> bool {
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            return false;
        };
        let Some(sid) = self
            .sessions
            .get(&h)
            .and_then(|s| s.resolve_wt_session(session_id))
        else {
            return false;
        };
        let frame = crate::capsule::varint_capsule_data_frame(kind, value);
        self.write_protocol(h, sid, &frame, false);
        true
    }

    pub fn wt_max_sessions(&self) -> u64 {
        self.wt_max_sessions
    }

    /// Whether this endpoint was built with `enable0Rtt` / early data enabled.
    pub fn enable_0rtt(&self) -> bool {
        self.enable_0rtt
    }

    /// Quinn connection counters for W3C `getStats()` (JSON), with the
    /// inbound datagrams the endpoint dropped for `session_id`. quinn-proto
    /// counts no lost or expired datagrams, so those members are absent.
    pub fn connection_stats_json(&self, conn_id: u32, session_id: u64) -> String {
        let Some(handle) = self.id_to_handle.get(&conn_id) else {
            return serde_json::json!({ "error": "E_SESSION_CLOSED: unknown connection" })
                .to_string();
        };
        let Some(conn) = self.conns.get(handle) else {
            return serde_json::json!({ "error": "E_SESSION_CLOSED: connection gone" }).to_string();
        };
        let stats = conn.stats();
        let dropped_incoming = self
            .sessions
            .get(handle)
            .and_then(|s| s.datagrams_dropped.get(&session_id))
            .copied()
            .unwrap_or(0);
        serde_json::json!({
            "bytesSent": stats.udp_tx.bytes,
            "bytesReceived": stats.udp_rx.bytes,
            "packetsSent": stats.udp_tx.datagrams,
            "packetsReceived": stats.udp_rx.datagrams,
            "smoothedRttMs": stats.path.rtt.as_secs_f64() * 1000.0,
            "datagrams": { "droppedIncoming": dropped_incoming }
        })
        .to_string()
    }

    /// Remote address of a live connection for the session `peer` accessor (JSON).
    pub fn connection_peer_json(&self, conn_id: u32) -> String {
        let Some(handle) = self.id_to_handle.get(&conn_id) else {
            return serde_json::json!({ "error": "E_SESSION_CLOSED: unknown connection" })
                .to_string();
        };
        let Some(conn) = self.conns.get(handle) else {
            return serde_json::json!({ "error": "E_SESSION_CLOSED: connection gone" }).to_string();
        };
        let addr = conn.remote_address();
        serde_json::json!({
            "ip": addr.ip().to_string(),
            "port": addr.port(),
        })
        .to_string()
    }

    pub fn tls_snapshot_json(&self) -> String {
        match &self.tls_resolver {
            Some(r) => r.snapshot_json(),
            None => serde_json::json!({
                "unknownSniPolicy": "reject",
                "defaultCertPresent": self.is_server,
                "sniServerNames": [],
                "sniCertSelections": 0,
                "defaultCertSelections": 0,
                "unknownSniRejectedCount": 0,
            })
            .to_string(),
        }
    }

    pub fn update_tls_json(&self, config_json: &str) -> String {
        let Some(resolver) = &self.tls_resolver else {
            return serde_json::json!({
                "error": "E_UNSUPPORTED_ARGUMENT: live TLS resolver unavailable on this endpoint"
            })
            .to_string();
        };
        let parsed: serde_json::Value = match serde_json::from_str(config_json) {
            Ok(v) => v,
            Err(e) => {
                return serde_json::json!({ "error": format!("E_INVALID_ARGUMENT: config json: {e}") })
                    .to_string()
            }
        };

        // Validate every field before mutating the live resolver (fail-closed).
        let default_ck = match (
            parsed.get("certPem").and_then(|v| v.as_str()),
            parsed.get("keyPem").and_then(|v| v.as_str()),
        ) {
            (Some(cert), Some(key)) => match crate::server_tls::certified_key_from_pem(cert, key) {
                Ok(ck) => Some(ck),
                Err(e) => return serde_json::json!({ "error": e }).to_string(),
            },
            (None, None) => None,
            _ => return serde_json::json!({
                "error": "E_INVALID_ARGUMENT: certPem and keyPem must both be set or both omitted"
            })
            .to_string(),
        };
        let next_policy =
            if let Some(policy) = parsed.get("unknownSniPolicy").and_then(|v| v.as_str()) {
                match crate::server_tls::UnknownSniPolicy::parse(Some(policy)) {
                    Ok(p) => Some(p),
                    Err(e) => return serde_json::json!({ "error": e }).to_string(),
                }
            } else {
                None
            };
        let next_sni = if parsed.get("sni").and_then(|v| v.as_array()).is_some() {
            let mapped = match parse_sni_entries(parsed.get("sni")) {
                Ok(v) => v,
                Err(e) => return serde_json::json!({ "error": e }).to_string(),
            };
            if mapped.len() > crate::server_tls::MAX_SNI_ENTRIES {
                return serde_json::json!({
                    "error": format!(
                        "E_LIMIT_EXCEEDED: sni map exceeds the {} entry cap",
                        crate::server_tls::MAX_SNI_ENTRIES
                    )
                })
                .to_string();
            }
            Some(mapped)
        } else {
            None
        };

        // Incremental map edits. Validated here so a bad PEM or an over-cap
        // insert leaves the live resolver untouched.
        let next_upserts = match parse_sni_entries(parsed.get("sniUpsert")) {
            Ok(v) => v,
            Err(e) => return serde_json::json!({ "error": e }).to_string(),
        };
        let next_removals = match parsed.get("sniRemove") {
            None => Vec::new(),
            Some(serde_json::Value::Array(names)) => {
                let mut out = Vec::with_capacity(names.len());
                for name in names {
                    let Some(n) = name.as_str() else {
                        return serde_json::json!({
                            "error": "E_INVALID_ARGUMENT: sniRemove entries must be strings"
                        })
                        .to_string();
                    };
                    match crate::server_tls::normalize_sni_name(n) {
                        Ok(normalized) => out.push(normalized),
                        Err(detail) => {
                            return serde_json::json!({
                                "error": format!("E_INVALID_ARGUMENT: {detail}")
                            })
                            .to_string()
                        }
                    }
                }
                out
            }
            Some(_) => {
                return serde_json::json!({ "error": "E_INVALID_ARGUMENT: sniRemove must be an array" })
                    .to_string()
            }
        };

        // A removal must name an entry that exists once the whole-map
        // replacement (if any) is in place, matching native `removeSniCert`.
        // Checked before anything is applied so a refusal changes nothing.
        if !next_removals.is_empty() {
            let known: Vec<String> = match &next_sni {
                Some(mapped) => mapped.iter().map(|(n, _)| n.clone()).collect(),
                None => resolver.sni_names(),
            };
            if let Some(unknown) = next_removals.iter().find(|r| !known.contains(r)) {
                return serde_json::json!({
                    "error": format!("E_INVALID_ARGUMENT: unknown serverName entry: {unknown}")
                })
                .to_string();
            }
        }

        // Simulate the resulting name set before touching anything, so an
        // over-cap batch is rejected wholesale rather than half-applied. Order
        // matches application order: replace, then remove, then upsert.
        if !next_upserts.is_empty() {
            let mut names: Vec<String> = match &next_sni {
                Some(mapped) => mapped.iter().map(|(n, _)| n.clone()).collect(),
                None => resolver.sni_names(),
            };
            names.retain(|n| !next_removals.contains(n));
            for (name, _) in &next_upserts {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
            if names.len() > crate::server_tls::MAX_SNI_ENTRIES {
                return serde_json::json!({
                    "error": format!(
                        "E_LIMIT_EXCEEDED: sni map would exceed the {} entry cap",
                        crate::server_tls::MAX_SNI_ENTRIES
                    )
                })
                .to_string();
            }
        }

        let mut default_cert_rotated = false;
        if let Some(ck) = default_ck {
            resolver.replace_default(ck);
            default_cert_rotated = true;
        }
        if let Some(p) = next_policy {
            resolver.set_unknown_policy(p);
        }
        if let Some(mapped) = next_sni {
            resolver.set_sni(mapped);
        }
        let mut sni_removed = 0u64;
        // Names are already normalized and validated, so neither call can fail.
        for name in &next_removals {
            if resolver.remove_sni(name) == Ok(true) {
                sni_removed += 1;
            }
        }
        let sni_upserted = next_upserts.len() as u64;
        for (name, ck) in next_upserts {
            let _ = resolver.upsert_sni(&name, ck);
        }
        // Pin clients trust a specific cert hash; when the default cert just
        // changed, hand back the new hash so the caller can redistribute it
        // out-of-band instead of silently breaking existing pinned clients.
        let mut result = serde_json::json!({ "ok": true });
        if default_cert_rotated {
            result["defaultCertHashBase64"] =
                serde_json::json!(resolver.default_cert_hash_base64());
        }
        if sni_upserted > 0 {
            result["sniUpserted"] = serde_json::json!(sni_upserted);
        }
        if !next_removals.is_empty() {
            result["sniRemoved"] = serde_json::json!(sni_removed);
        }
        result.to_string()
    }

    /// Drain client TLS tickets for `server_name` into an opaque vault blob.
    pub fn dump_client_ticket(&self, server_name: &str) -> Option<Vec<u8>> {
        let host = tls_server_name_from_authority(server_name)?;
        self.ticket_store
            .as_ref()
            .and_then(|store| store.export_client_tickets(&host))
    }

    /// Hydrate client TLS tickets from an opaque vault blob before connect.
    pub fn import_client_ticket(&self, server_name: &str, blob: &[u8]) -> bool {
        let Some(host) = tls_server_name_from_authority(server_name) else {
            return false;
        };
        self.ticket_store
            .as_ref()
            .is_some_and(|store| store.import_client_tickets(&host, blob))
    }

    /// Local QPACK SETTINGS (advertised and used to bound the decoder).
    pub fn qpack_settings(&self) -> h3::QpackLocalSettings {
        self.qpack_settings
    }

    /// Configure local QPACK SETTINGS before the peer handshake completes.
    /// Non-zero capacity is only safe once decoder-stream ACK emit is wired
    /// (always true on this build).
    pub fn set_qpack_settings(&mut self, settings: h3::QpackLocalSettings) {
        self.qpack_settings = settings;
    }

    /// Client: whether the connection currently has 0-RTT keys (ticket present).
    /// Does not imply the peer accepted early data.
    pub fn conn_has_0rtt(&self, conn_id: u32) -> bool {
        self.id_to_handle
            .get(&conn_id)
            .and_then(|h| self.conns.get(h))
            .is_some_and(|c| c.has_0rtt())
    }

    /// Client: whether the peer accepted 0-RTT data for this connection.
    pub fn conn_accepted_0rtt(&self, conn_id: u32) -> bool {
        self.id_to_handle
            .get(&conn_id)
            .and_then(|h| self.conns.get(h))
            .is_some_and(|c| c.accepted_0rtt())
    }

    pub fn release_host_token(&mut self, token: u32) -> bool {
        let Some((_conn, _stream)) = self.governor.release_host_token_with_context(token) else {
            return false;
        };
        self.resume_waiting_after_capacity_change();
        self.reap_locally_closed(self.last_now);
        true
    }

    fn enqueue_capacity_waiter(&mut self, h: ConnectionHandle) {
        if let Some(&conn) = self.handle_to_id.get(&h) {
            self.capacity_waiters.enqueue(conn);
        }
    }

    fn resume_waiting_after_capacity_change(&mut self) {
        if self.capacity_waiters.len() == 0 {
            return;
        }
        let now = Instant::now();
        for _ in 0..MAX_WAITERS_WOKEN_PER_CAPACITY_CHANGE {
            let Some(conn) = self.capacity_waiters.pop_front() else {
                break;
            };
            let Some(&handle) = self.id_to_handle.get(&conn) else {
                continue;
            };
            self.drain_datagrams(handle, now);
            self.read_streams(handle, now);
            if self.events.len() >= MAX_PENDING_EVENTS {
                break;
            }
        }
    }

    fn has_event_slot_capacity(&self, slots: usize) -> bool {
        self.events.len().saturating_add(slots) <= MAX_PENDING_EVENTS
    }

    fn required_event_slots_for_read(&self, h: ConnectionHandle, id: StreamId) -> usize {
        if self
            .sessions
            .get(&h)
            .and_then(|s| s.self_bidi.get(&id))
            .is_some()
        {
            return 1;
        }
        let Some(session) = self.sessions.get(&h) else {
            return 0;
        };
        let Some(stream) = session.in_streams.get(&id) else {
            return 0;
        };
        required_slots_for_in_stream(stream.kind, stream.is_bidi, stream.handle.is_some())
    }

    pub fn governor_snapshot_json(&self) -> String {
        let snapshot = self.governor.snapshot(0, None);
        let rate_limit_snapshot: RateLimitSnapshot = self.rate_limiter.snapshot();
        let wt_sessions_active: u64 = self
            .sessions
            .values()
            .map(|s| s.active_wt_count() as u64)
            .sum();
        serde_json::json!({
            "sessionsActive": snapshot.sessions_active,
            "handshakesInFlight": snapshot.handshakes_in_flight,
            "streamsActiveGlobal": snapshot.streams_active_global,
            "queuedBytesGlobal": snapshot.queued_bytes_global,
            "hostTokensActive": snapshot.host_tokens_active,
            "rateLimitBucketCount": rate_limit_snapshot.bucket_count,
            "rateLimitPrefixBucketCount": rate_limit_snapshot.prefix_bucket_count,
            "rateLimitedHandshakeCount": rate_limit_snapshot.rate_limited_handshake_count,
            "rateLimitedStreamOpenCount": rate_limit_snapshot.rate_limited_stream_open_count,
            "rateLimitedDatagramIngressCount": rate_limit_snapshot.rate_limited_datagram_ingress_count,
            "rateLimitedByPrefixCount": rate_limit_snapshot.rate_limited_by_prefix_count,
            "limitExceededCount": snapshot.limit_exceeded_count,
            "datagramsDroppedCount": snapshot.datagrams_dropped_count,
            "datagramsDroppedTooLargeCount": snapshot.datagrams_dropped_too_large_count,
            "handshakeTimeoutMs": self.handshake_timeout_ms,
            "idleTimeoutMs": self.idle_timeout_ms,
            "wtSessionsActive": wt_sessions_active,
            "sessionClosedCount": self.session_closed_count,
        })
        .to_string()
    }

    fn push_session_closed(
        &mut self,
        conn: u32,
        session_id: u64,
        code: u32,
        reason: String,
        detail: String,
    ) {
        self.session_closed_count = self.session_closed_count.saturating_add(1);
        self.push_event(WtEvent::SessionClosed {
            conn,
            session_id,
            code,
            reason,
            detail,
        });
    }

    /// The configured peer address (single-server target for clients, or the
    /// fallback source for callers that cannot supply a real datagram source).
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    /// Feed an inbound UDP datagram into the QUIC endpoint. `source` is the real
    /// remote address the datagram came from; quinn-proto routes by it.
    pub fn recv(&mut self, now: Instant, source: SocketAddr, data: &[u8]) {
        self.note_now(now);
        self.recv_datagram(now, source, data);
        self.reap_locally_closed(now);
    }

    fn recv_datagram(&mut self, now: Instant, source: SocketAddr, data: &[u8]) {
        self.stateless_resp.clear();
        let buf = BytesMut::from(data);
        // Drive only the connection this packet belongs to — quinn names it —
        // rather than every connection on a multi-client endpoint.
        let mut affected: Option<ConnectionHandle> = None;
        if let Some(ev) = self
            .inner
            .handle(now, source, None, None, buf, &mut self.stateless_resp)
        {
            match ev {
                DatagramEvent::NewConnection(incoming) => {
                    let mut accept_buf = Vec::new();
                    let handshake = match self.admit_handshake() {
                        Ok(handshake) => handshake,
                        Err(err) => {
                            self.set_last_error(err);
                            let transmit = self.inner.refuse(incoming, &mut accept_buf);
                            self.endpoint_tx.push((accept_buf, transmit.destination));
                            return;
                        }
                    };
                    // The session slot is taken at the CONNECT, as native
                    // counts it (parse_server_connect).
                    match self.inner.accept(incoming, now, &mut accept_buf, None) {
                        Ok((handle, conn)) => {
                            let id = match self.register(handle) {
                                Ok(id) => id,
                                Err(err) => {
                                    self.set_last_error(err);
                                    return;
                                }
                            };
                            self.conns.insert(handle, conn);
                            let enc_cap = usize::try_from(self.qpack_settings.max_table_capacity)
                                .unwrap_or(0);
                            let mut wt_session = Session {
                                qpack_decoder: h3::QpackDecoder::new(&self.qpack_settings),
                                qpack_encoder: h3::QpackEncoder::awaiting_peer(enc_cap),
                                ..Session::default()
                            };
                            // Bound QUIC-accept → first WT CONNECT: keep-alives
                            // defeat idle timeout, so without this deadline a
                            // CONNECT-less peer can pin handshake/session
                            // reservations until maxHandshakesInFlight exhausts.
                            wt_session.connect_deadline = Some(
                                now + std::time::Duration::from_millis(self.handshake_timeout_ms),
                            );
                            self.sessions.insert(handle, wt_session);
                            if self.is_server {
                                if let Err(err) =
                                    self.rate_limiter.attach_connection(id, source, now)
                                {
                                    self.set_last_error(err.clone());
                                    self.close_conn_with_detail(id, 0, b"rate limited", err, now);
                                    return;
                                }
                            }
                            self.handshake_reservations.insert(handle, handshake);
                            affected = Some(handle);
                        }
                        Err(err) => {
                            // Deliver the rejection (CONNECTION_CLOSE / retry) so
                            // the client fails fast instead of timing out.
                            push_transmit_if_ready(
                                &mut self.endpoint_tx,
                                accept_buf,
                                err.response.map(|t| t.destination),
                            );
                        }
                    }
                }
                DatagramEvent::ConnectionEvent(handle, ce) => {
                    if let Some(conn) = self.conns.get_mut(&handle) {
                        conn.handle_event(ce);
                        affected = Some(handle);
                    } else if let Some(conn) = self.closing.get_mut(&handle) {
                        conn.handle_event(ce);
                        self.service_closing(handle, now);
                    }
                }
                DatagramEvent::Response(t) => {
                    push_transmit_if_ready(
                        &mut self.endpoint_tx,
                        self.stateless_resp.clone(),
                        Some(t.destination),
                    );
                }
            }
        }
        // Everything quinn did not attribute to a connection (stateless
        // reset, version negotiation, refused Initial, unknown CID, dropped
        // packet) is fully handled above: any response is already queued in
        // `endpoint_tx`, and no other connection's state changed. Driving the
        // rest would make each junk datagram cost O(live connections).
        if let Some(h) = affected {
            self.drive(h, now);
        }
    }

    /// Write protocol-level bytes (never application payload) to a send stream.
    /// Whatever the send window does not take is queued and flushed ahead of any
    /// later byte on that stream; `fin` is applied only once everything queued
    /// has been written.
    fn write_protocol(&mut self, h: ConnectionHandle, sid: StreamId, bytes: &[u8], fin: bool) {
        let queued = self
            .sessions
            .get(&h)
            .is_some_and(|s| s.pending_out.contains_key(&sid));
        let mut written = 0;
        if !queued {
            let Some(conn) = self.conns.get_mut(&h) else {
                return;
            };
            let mut send = conn.send_stream(sid);
            match send.write(bytes) {
                Ok(n) => written = n,
                Err(quinn_proto::WriteError::Blocked) => {}
                Err(_) => return,
            }
            if written == bytes.len() {
                if fin {
                    let _ = send.finish();
                }
                return;
            }
        }
        let Some(session) = self.sessions.get_mut(&h) else {
            return;
        };
        let pending = session.pending_out.entry(sid).or_default();
        pending.buf.extend_from_slice(&bytes[written..]);
        pending.fin |= fin;
        if pending.buf.len() > MAX_PENDING_PROTOCOL_BYTES {
            session.pending_out.remove(&sid);
            self.set_last_error("E_LIMIT_EXCEEDED: protocol write backlog");
            self.close_conn_local(
                h,
                H3_EXCESSIVE_LOAD,
                b"protocol write backlog",
                "E_LIMIT_EXCEEDED: protocol write backlog".into(),
            );
            return;
        }
        if queued {
            self.flush_pending(h, sid);
        }
    }

    /// FIN a send stream, after any queued protocol bytes.
    fn finish_protocol(&mut self, h: ConnectionHandle, sid: StreamId) {
        if let Some(pending) = self
            .sessions
            .get_mut(&h)
            .and_then(|s| s.pending_out.get_mut(&sid))
        {
            pending.fin = true;
            self.flush_pending(h, sid);
        } else if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.send_stream(sid).finish();
        }
    }

    /// Push as much of a stream's queued protocol bytes (and FIN) as the send
    /// window now allows.
    fn flush_pending(&mut self, h: ConnectionHandle, sid: StreamId) {
        let Some(mut pending) = self
            .sessions
            .get_mut(&h)
            .and_then(|s| s.pending_out.remove(&sid))
        else {
            return;
        };
        let Some(conn) = self.conns.get_mut(&h) else {
            return;
        };
        let mut send = conn.send_stream(sid);
        if !pending.buf.is_empty() {
            match send.write(&pending.buf) {
                Ok(n) => {
                    pending.buf.drain(..n);
                }
                Err(quinn_proto::WriteError::Blocked) => {}
                // Stream reset/stopped: nothing left to deliver.
                Err(_) => return,
            }
        }
        if pending.buf.is_empty() {
            if pending.fin {
                let _ = send.finish();
            }
            return;
        }
        if let Some(s) = self.sessions.get_mut(&h) {
            s.pending_out.insert(sid, pending);
        }
    }

    fn flush_all_pending(&mut self, h: ConnectionHandle) {
        let sids: Vec<StreamId> = self
            .sessions
            .get(&h)
            .map(|s| s.pending_out.keys().copied().collect())
            .unwrap_or_default();
        for sid in sids {
            self.flush_pending(h, sid);
        }
    }

    fn drive_all(&mut self, now: Instant) {
        let handles: Vec<ConnectionHandle> = self.conns.keys().copied().collect();
        for h in handles {
            self.drive(h, now);
        }
    }

    fn try_push_event(&mut self, ev: WtEvent) -> Result<(), Cow<'static, str>> {
        if self.events.len() >= MAX_PENDING_EVENTS {
            return Err("E_QUEUE_FULL: event queue item cap reached".into());
        }
        let reservation = match &ev {
            WtEvent::Datagram {
                conn,
                session_id,
                data,
            } => self
                .governor
                .reserve_event_bytes(*conn, *session_id, None, Self::datagram_event_charge(data))
                .map(Some),
            WtEvent::StreamData {
                conn,
                stream,
                fin,
                data,
            } => match self.stream_sessions.get(stream) {
                Some(&session_id) => self
                    .governor
                    .reserve_event_bytes(
                        *conn,
                        session_id,
                        Some(*stream),
                        Self::stream_event_charge(data, *fin),
                    )
                    .map(Some),
                None => Err("E_INTERNAL: stream data for a stream without a session".into()),
            },
            _ => Ok(None),
        };
        match reservation {
            Ok(host_reservation) => {
                self.events.push_back(ev);
                self.event_reservations.push_back(host_reservation);
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn push_event(&mut self, ev: WtEvent) {
        if let Err(err) = self.try_push_event(ev) {
            self.set_last_error(err);
        }
    }

    fn drive(&mut self, h: ConnectionHandle, now: Instant) {
        #[cfg(test)]
        {
            *self.drive_counts.entry(h).or_default() += 1;
        }
        loop {
            let ev = match self.conns.get_mut(&h) {
                Some(c) => c.poll(),
                None => return,
            };
            let Some(ev) = ev else { break };
            match ev {
                QuicEvent::Connected => {
                    let Some(&id) = self.handle_to_id.get(&h) else {
                        return;
                    };
                    self.push_event(WtEvent::Connected { conn: id });
                    self.on_connected(h);
                    if self.enable_0rtt {
                        // Match ticket_store unit harness: keep polling after
                        // Connected so NewSessionTicket can land in the store.
                        self.nst_flush_remaining.insert(h, 64);
                    }
                }
                QuicEvent::Stream(StreamEvent::Opened { dir }) => {
                    self.accept_streams(h, dir);
                }
                // quinn's Readable is edge-triggered and not reliably emitted for
                // freshly accepted streams here, so reads are driven by the scan
                // below rather than by this event.
                QuicEvent::Stream(StreamEvent::Readable { .. }) => {}
                QuicEvent::Stream(StreamEvent::Stopped { id, error_code }) => {
                    // Peer STOP_SENDING on OUR send half: writes will fail from
                    // now on. The recv half (if any) is untouched — this is NOT
                    // an inbound reset.
                    self.on_stream_stopped(
                        h,
                        id,
                        classify_peer_stream_code(error_code.into_inner()),
                    );
                }
                QuicEvent::Stream(StreamEvent::Finished { id }) => {
                    // The peer acknowledged our FIN, so it has the close
                    // capsule: release the receive half of that CONNECT stream.
                    let closing = self
                        .sessions
                        .get_mut(&h)
                        .is_some_and(|s| s.connect_stop_after_fin_ack.remove(&id));
                    if closing {
                        if let Some(conn) = self.conns.get_mut(&h) {
                            let _ = conn.recv_stream(id).stop(VarInt::from_u32(0));
                        }
                    }
                }
                QuicEvent::DatagramReceived => {
                    self.drain_datagrams(h, now);
                }
                QuicEvent::ConnectionLost { reason } => {
                    self.on_connection_lost(h, reason, now);
                    return;
                }
                _ => {}
            }
        }
        self.accept_streams(h, Dir::Uni);
        self.accept_streams(h, Dir::Bi);
        // Drain datagrams BEFORE reading streams: read_streams may end the
        // session (CONNECT-stream FIN -> Closed), and a final datagram must be
        // surfaced ahead of that Closed rather than after it.
        self.drain_datagrams(h, now);
        self.read_streams(h, now);
        self.flush_all_pending(h);
        self.emit_flow_grants(h);
        self.refresh_idle_deadline(h);
    }

    /// Keep the session-less grace deadline in step with the session count:
    /// armed one handshake timeout after the last session ended, disarmed the
    /// moment a session (or a CONNECT awaiting its answer) exists again. Only
    /// connections that already completed a handshake take part; before that
    /// the original CONNECT deadline applies. A session-less connection holds
    /// no `maxSessions` slot while it lingers, as native frees the slot when
    /// the session closes; a later CONNECT on it takes one again.
    fn refresh_idle_deadline(&mut self, h: ConnectionHandle) {
        let grace = std::time::Duration::from_millis(self.handshake_timeout_ms);
        let now = self.last_now;
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        if !s.established {
            return;
        }
        if session_less_after_handshake(s.established, s.active_wt_count()) {
            s.connect_deadline.get_or_insert(now + grace);
            self.session_reservations.remove(&h);
        } else {
            s.connect_deadline = None;
        }
    }

    /// Tear down one connection after quinn reports `ConnectionLost`.
    fn on_connection_lost(
        &mut self,
        h: ConnectionHandle,
        reason: quinn_proto::ConnectionError,
        now: Instant,
    ) {
        let Some(&id) = self.handle_to_id.get(&h) else {
            return;
        };
        // Surface any recv data/FIN buffered at loss time BEFORE tearing down —
        // otherwise a final payload that arrives in the same packet as
        // CONNECTION_CLOSE (or on a paused stream) is silently dropped. Unpause
        // only THIS connection's streams so a final drain runs.
        let unpause: Vec<u32> = self
            .stream_index
            .iter()
            .filter(|(_, &(sh, _))| sh == h)
            .map(|(&handle, _)| handle)
            .collect();
        for handle in unpause {
            self.paused.remove(&handle);
        }
        self.read_streams(h, now);
        // Surface the peer's application close code; an idle timeout reports
        // 3990 and other transport-level losses 0. A locally initiated close
        // already emitted its Closed event in `close_conn`, so don't emit a
        // second one.
        if let Some((error, code, detail)) = connection_lost_signal(&reason) {
            if let Some(error) = error {
                self.set_last_error(error);
            }
            self.push_event(WtEvent::ConnectionClosed {
                conn: id,
                code,
                detail,
            });
        }
        // Flush any final frames (e.g. our own CONNECTION_CLOSE) before the
        // connection state is dropped.
        self.flush_conn_transmits(h, now);
        self.cleanup_connection(h, now);
    }

    /// The local connect path's mirrored budgets.
    fn admit_new_connection(&mut self) -> Result<(Reservation, Reservation), String> {
        let handshake = self.admit_handshake()?;
        let session = self.governor.reserve_session(0)?;
        Ok((handshake, session))
    }

    /// `maxHandshakesInFlight`: a refusal here is a QUIC CONNECTION_REFUSED,
    /// before any TLS work, as on native. The handshake rate is checked at the
    /// CONNECT instead (see `parse_server_connect`).
    fn admit_handshake(&mut self) -> Result<Reservation, String> {
        Ok(self.governor.reserve_handshake()?)
    }

    /// Drop all per-connection state so a multi-client server does not leak.
    fn cleanup_connection(&mut self, h: ConnectionHandle, now: Instant) {
        self.locally_closed.remove(&h);
        if let Some(conn) = self.conns.remove(&h) {
            // quinn's Endpoint only forgets a connection (CID index, slab slot)
            // once it is told the connection drained.
            if conn.is_closed() && !conn.is_drained() {
                // Closing or draining: let quinn finish that period (see
                // `closing`).
                self.closing.insert(h, conn);
                self.closing_seq.insert(h, self.next_closing_seq);
                self.next_closing_seq += 1;
                self.service_closing(h, now);
                self.bound_closing();
            } else {
                self.retire_quinn_connection(h, conn);
            }
        }
        self.sessions.remove(&h);
        self.handshake_reservations.remove(&h);
        self.session_reservations.remove(&h);
        if let Some(id) = self.handle_to_id.remove(&h) {
            self.id_to_handle.remove(&id);
            self.rate_limiter.release_connection(id, now);
        }
        let paused = &mut self.paused;
        let half_done = &mut self.half_done;
        let rev_index = &mut self.rev_index;
        let stream_reservations = &mut self.stream_reservations;
        let stream_sessions = &mut self.stream_sessions;
        self.stream_index.retain(|handle, &mut (sh, sid)| {
            if sh == h {
                stream_sessions.remove(handle);
                paused.remove(handle);
                half_done.remove(handle);
                rev_index.remove(&(sh, sid));
                stream_reservations.remove(handle);
                false
            } else {
                true
            }
        });
    }

    fn note_now(&mut self, now: Instant) {
        if now > self.last_now {
            self.last_now = now;
        }
    }

    /// Retire every connection the engine closed itself. Flushes first so the
    /// CONNECTION_CLOSE frame lands in the caller's output, then drops all
    /// per-connection state. Each public entry point that can run the engine
    /// calls this on its way out.
    /// Forward a connection's endpoint events and make sure quinn's endpoint
    /// forgets it (CID index, slab slot), exactly once: the `Some` guard stops a
    /// repeat from hitting a reused slot. The returned ConnectionEvent has no
    /// recipient any more.
    fn retire_quinn_connection(&mut self, h: ConnectionHandle, mut conn: Connection) {
        let mut drained = false;
        while let Some(ev) = conn.poll_endpoint_events() {
            drained = ev.is_drained();
            let _ = self.inner.handle_event(h, ev);
            if drained {
                break;
            }
        }
        if !drained {
            let _ = self.inner.handle_event(h, EndpointEvent::drained());
        }
    }

    /// Send what a closing connection queued (its CONNECTION_CLOSE, repeated
    /// for each packet the peer still sends) and retire it once quinn reports
    /// it drained.
    fn service_closing(&mut self, h: ConnectionHandle, now: Instant) {
        let Some(conn) = self.closing.get_mut(&h) else {
            return;
        };
        drain_conn_transmits(conn, now, &mut self.endpoint_tx);
        while conn.poll().is_some() {}
        if conn.is_drained() {
            self.retire_closing(h);
        }
    }

    fn retire_closing(&mut self, h: ConnectionHandle) {
        self.closing_seq.remove(&h);
        if let Some(conn) = self.closing.remove(&h) {
            self.retire_quinn_connection(h, conn);
        }
    }

    /// Hold at most `maxSessions + maxHandshakesInFlight` closing connections,
    /// retiring the oldest first. A retired one no longer repeats its close,
    /// so a late peer packet gets a stateless reset instead.
    fn bound_closing(&mut self) {
        let limits = self.governor.limits();
        let cap = limits
            .max_sessions
            .saturating_add(limits.max_handshakes_in_flight);
        while self.closing.len() > cap {
            let Some(oldest) = self
                .closing_seq
                .iter()
                .min_by_key(|(_, seq)| **seq)
                .map(|(h, _)| *h)
            else {
                break;
            };
            self.retire_closing(oldest);
        }
    }

    /// Retire every closing connection at once (endpoint shutdown).
    fn retire_all_closing(&mut self) {
        self.closing_seq.clear();
        let closing: Vec<(ConnectionHandle, Connection)> = self.closing.drain().collect();
        for (h, conn) in closing {
            self.retire_quinn_connection(h, conn);
        }
    }

    fn reap_locally_closed(&mut self, now: Instant) {
        if self.locally_closed.is_empty() {
            return;
        }
        let handles: Vec<ConnectionHandle> = self.locally_closed.iter().copied().collect();
        for h in handles {
            self.flush_conn_transmits(h, now);
            self.cleanup_connection(h, now);
        }
    }

    /// Close ONE connection with an application code + reason: the peer gets a
    /// CONNECTION_CLOSE frame (surfaced via `poll_transmits`) and the local
    /// side gets its Closed event. Other connections on the endpoint are
    /// untouched.
    pub fn close_conn(&mut self, conn_id: u32, code: u32, reason: &[u8], now: Instant) {
        self.close_conn_with_detail(conn_id, code, reason, String::new(), now);
    }

    /// `close_conn` for a close the engine itself decided on: `detail` is the
    /// diagnostic carried by the `ConnectionClosed` event.
    fn close_conn_with_detail(
        &mut self,
        conn_id: u32,
        code: u32,
        reason: &[u8],
        detail: String,
        now: Instant,
    ) {
        self.note_now(now);
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            return;
        };
        if let Some(c) = self.conns.get_mut(&h) {
            c.close(now, VarInt::from_u32(code), Bytes::copy_from_slice(reason));
        }
        self.push_event(WtEvent::ConnectionClosed {
            conn: conn_id,
            code,
            detail,
        });
        // Flush the CONNECTION_CLOSE frame, then drop the engine's state; quinn
        // keeps only the connection itself through its closing period (see
        // `closing`), so a late packet from the peer gets the close again.
        self.flush_conn_transmits(h, now);
        self.cleanup_connection(h, now);
    }

    /// Close every connection (endpoint shutdown). Callers should pump
    /// transmits afterwards so the CONNECTION_CLOSE frames reach the wire.
    pub fn close_all(&mut self, code: u32, reason: &[u8], now: Instant) {
        let ids: Vec<u32> = self.id_to_handle.keys().copied().collect();
        for id in ids {
            self.close_conn(id, code, reason, now);
        }
        // Each close frame is in `endpoint_tx` already; a shut-down endpoint
        // answers nothing more.
        self.retire_all_closing();
        self.rate_limiter.clear();
    }

    /// Drain a single connection's pending transmits into `endpoint_tx` (used
    /// on the close path, where the connection is about to be dropped).
    fn flush_conn_transmits(&mut self, h: ConnectionHandle, now: Instant) {
        if let Some(conn) = self.conns.get_mut(&h) {
            drain_conn_transmits(conn, now, &mut self.endpoint_tx);
        }
    }

    /// Open our control stream + QPACK streams, and (client) the CONNECT stream.
    fn on_connected(&mut self, h: ConnectionHandle) {
        let Some(conn) = self.conns.get_mut(&h) else {
            return;
        };
        if let Some(ctrl) = conn.streams().open(Dir::Uni) {
            let preamble =
                h3::encode_control_preamble_with(self.wt_max_sessions, &self.qpack_settings);
            #[cfg(test)]
            let preamble = h3::append_settings(preamble, &self.test_extra_settings);
            self.write_protocol(h, ctrl, &preamble, false);
            if let Some(s) = self.sessions.get_mut(&h) {
                s.control_send_stream = Some(ctrl);
            }
        }
        for st in [
            h3::stream_type::QPACK_ENCODER,
            h3::stream_type::QPACK_DECODER,
        ] {
            let Some(conn) = self.conns.get_mut(&h) else {
                return;
            };
            if let Some(id) = conn.streams().open(Dir::Uni) {
                let mut b = Vec::new();
                crate::varint::encode(st, &mut b);
                self.write_protocol(h, id, &b, false);
                if let Some(s) = self.sessions.get_mut(&h) {
                    if st == h3::stream_type::QPACK_DECODER {
                        s.qpack_decoder_send = Some(id);
                    } else if st == h3::stream_type::QPACK_ENCODER {
                        s.qpack_encoder_send = Some(id);
                    }
                }
            }
        }
        if !self.is_server {
            if let Some(bidi) = self
                .conns
                .get_mut(&h)
                .and_then(|c| c.streams().open(Dir::Bi))
            {
                let authority = self
                    .sessions
                    .get(&h)
                    .map(|s| s.authority.clone())
                    .unwrap_or_default();
                let encoded = self
                    .sessions
                    .get_mut(&h)
                    .and_then(|s| {
                        h3::encode_connect_request_with(&mut s.qpack_encoder, &authority, "/").ok()
                    })
                    .unwrap_or_else(|| h3::EncodedHeaders {
                        headers_frame: h3::encode_connect_request(&authority, "/"),
                        encoder_stream: Vec::new(),
                        ric: 0,
                    });
                self.write_encoded_headers(h, bidi, encoded);
                if let Some(s) = self.sessions.get_mut(&h) {
                    s.connect_stream = Some(bidi);
                    s.connect_self_opened = true;
                }
            }
        }
    }

    fn accept_streams(&mut self, h: ConnectionHandle, dir: Dir) {
        loop {
            let id = match self.conns.get_mut(&h) {
                Some(c) => c.streams().accept(dir),
                None => return,
            };
            let Some(id) = id else { break };
            if let Some(s) = self.sessions.get_mut(&h) {
                s.in_streams.entry(id).or_insert(InStream {
                    kind: None,
                    is_bidi: dir == Dir::Bi,
                    sid_read: false,
                    wt_session_id: None,
                    handle: None,
                    connect_admitted: false,
                    buf: Vec::new(),
                });
            }
        }
    }

    /// Read every non-paused readable stream on a connection. CONNECT streams
    /// are processed LAST: a FIN on the primary ends the connection session
    /// (emitting Closed), and any WT stream data co-arriving in the same flight
    /// must be surfaced first so a final payload is not dropped behind Closed.
    fn read_streams(&mut self, h: ConnectionHandle, now: Instant) {
        let connect_ids: HashSet<StreamId> = self
            .sessions
            .get(&h)
            .map(|s| s.all_connect_streams().collect())
            .unwrap_or_default();
        let ids: Vec<StreamId> = {
            let Some(s) = self.sessions.get(&h) else {
                return;
            };
            let mut ids: Vec<StreamId> = s
                .in_streams
                .iter()
                .filter(|(id, st)| {
                    !connect_ids.contains(id)
                        && st.handle.is_none_or(|hd| !self.paused.contains(&hd))
                })
                .map(|(id, _)| *id)
                .collect();
            ids.extend(
                s.self_bidi
                    .iter()
                    .filter(|(id, hd)| !connect_ids.contains(id) && !self.paused.contains(hd))
                    .map(|(id, _)| *id),
            );
            ids.extend(s.pending_client_connects.keys().copied());
            ids
        };
        for id in ids {
            self.read_one(h, id, now);
        }
        // CONNECT streams last (server: in in_streams; client: self-opened).
        for cid in connect_ids {
            self.read_one(h, cid, now);
        }
    }

    /// Read and route one readable stream, dispatching by its category
    /// (peer-accepted control/qpack/CONNECT/WT, client self-opened CONNECT, or
    /// self-opened bidi WT reply half).
    fn read_one(&mut self, h: ConnectionHandle, id: StreamId, now: Instant) {
        // Client's self-opened primary CONNECT stream.
        let is_connect_self = self
            .sessions
            .get(&h)
            .map(|s| s.connect_self_opened && s.connect_stream == Some(id))
            .unwrap_or(false);
        if is_connect_self {
            let mut final_outcome = ReadOutcome::Open;
            for _ in 0..MAX_READ_BATCHES_PER_PUMP {
                let mut data = Vec::with_capacity(PROTOCOL_READ_CHUNK.min(PROTOCOL_READ_BUF_CAP));
                let outcome =
                    read_stream(self.conns.get_mut(&h), id, &mut data, PROTOCOL_READ_CHUNK);
                let made_progress = !data.is_empty();
                if made_progress {
                    if let Some(s) = self.sessions.get_mut(&h) {
                        s.connect_rx.extend_from_slice(&data);
                    }
                    self.parse_client_connect(h);
                }
                final_outcome = outcome;
                if should_stop_read_batch(outcome == ReadOutcome::Open, made_progress) {
                    break;
                }
            }
            // The peer FINning/resetting the CONNECT stream ends the WT session
            // (graceful close) even though the QUIC connection stays alive.
            if matches!(final_outcome, ReadOutcome::Finished | ReadOutcome::Reset(_)) {
                self.on_connect_stream_ended(h, id, true);
            }
            return;
        }

        // Client secondary CONNECT awaiting 200.
        let is_pending = self
            .sessions
            .get(&h)
            .is_some_and(|s| s.pending_client_connects.contains_key(&id));
        if is_pending {
            let mut final_outcome = ReadOutcome::Open;
            for _ in 0..MAX_READ_BATCHES_PER_PUMP {
                let mut data = Vec::with_capacity(PROTOCOL_READ_CHUNK.min(PROTOCOL_READ_BUF_CAP));
                let outcome =
                    read_stream(self.conns.get_mut(&h), id, &mut data, PROTOCOL_READ_CHUNK);
                let made_progress = !data.is_empty();
                if made_progress {
                    if let Some(pending) = self
                        .sessions
                        .get_mut(&h)
                        .and_then(|s| s.pending_client_connects.get_mut(&id))
                    {
                        pending.rx.extend_from_slice(&data);
                    }
                    self.parse_pending_client_connect(h, id);
                }
                final_outcome = outcome;
                if should_stop_read_batch(outcome == ReadOutcome::Open, made_progress) {
                    break;
                }
            }
            if matches!(final_outcome, ReadOutcome::Finished | ReadOutcome::Reset(_)) {
                // Only emit SessionClosed if this CONNECT was still pending
                // (Failure path already closed + reset/stop'd).
                let closed_pending = self
                    .sessions
                    .get_mut(&h)
                    .and_then(|s| s.pending_client_connects.remove(&id))
                    .is_some();
                if closed_pending {
                    if let Some(&conn) = self.handle_to_id.get(&h) {
                        self.push_session_closed(
                            conn,
                            u64::from(id),
                            0,
                            String::new(),
                            "E_SESSION_CLOSED: CONNECT ended before a response".into(),
                        );
                    }
                }
                // The 200 and the peer's FIN arrived together: the CONNECT is
                // an established session by now, and its end is processed
                // like any other (a close capsule already handled it).
                let promoted = self
                    .sessions
                    .get(&h)
                    .is_some_and(|s| s.extra_sessions.contains(&id));
                if promoted {
                    self.on_connect_stream_ended(h, id, false);
                }
            }
            return;
        }

        // Client secondary CONNECT already latched into extra_sessions.
        let is_extra_self = self
            .sessions
            .get(&h)
            .is_some_and(|s| s.connect_self_opened && s.extra_sessions.contains(&id));
        if is_extra_self {
            let mut final_outcome = ReadOutcome::Open;
            for _ in 0..MAX_READ_BATCHES_PER_PUMP {
                let mut data = Vec::with_capacity(PROTOCOL_READ_CHUNK.min(PROTOCOL_READ_BUF_CAP));
                let outcome =
                    read_stream(self.conns.get_mut(&h), id, &mut data, PROTOCOL_READ_CHUNK);
                let made_progress = !data.is_empty();
                if made_progress {
                    if let Some(s) = self.sessions.get_mut(&h) {
                        s.extra_rx.entry(id).or_default().extend_from_slice(&data);
                    }
                    self.parse_extra_connect_capsules(h, id);
                }
                final_outcome = outcome;
                if should_stop_read_batch(outcome == ReadOutcome::Open, made_progress) {
                    break;
                }
            }
            if matches!(final_outcome, ReadOutcome::Finished | ReadOutcome::Reset(_)) {
                self.on_connect_stream_ended(h, id, false);
            }
            return;
        }

        // Peer-accepted streams (control / qpack / CONNECT / WT).
        let in_stream = self
            .sessions
            .get(&h)
            .map(|s| s.in_streams.contains_key(&id))
            .unwrap_or(false);
        if in_stream {
            let required_slots = self.required_event_slots_for_read(h, id);
            let is_connect_stream = self
                .sessions
                .get(&h)
                .map(|s| s.is_wt_connect(id))
                .unwrap_or(false);
            let is_primary_connect = self
                .sessions
                .get(&h)
                .map(|s| s.connect_stream == Some(id))
                .unwrap_or(false);
            let mut final_outcome = ReadOutcome::Open;
            for _ in 0..MAX_READ_BATCHES_PER_PUMP {
                if should_wait_for_event_slots(
                    required_slots,
                    self.has_event_slot_capacity(required_slots),
                ) {
                    self.set_last_error("E_QUEUE_FULL: event queue item cap reached");
                    self.enqueue_capacity_waiter(h);
                    return;
                }
                let read_limit = self.in_stream_read_limit(h, id);
                let mut data = Vec::with_capacity(read_limit.min(DATA_READ_BUF_CAP));
                let outcome = read_stream(self.conns.get_mut(&h), id, &mut data, read_limit);
                let made_progress = !data.is_empty();
                if should_backpressure_zero_progress_read(
                    read_limit,
                    made_progress,
                    outcome == ReadOutcome::Open,
                ) {
                    self.enqueue_capacity_waiter(h);
                    return;
                }
                self.process_in_stream(h, id, &data, outcome == ReadOutcome::Finished, now);
                final_outcome = outcome;
                if should_stop_read_batch(outcome == ReadOutcome::Open, made_progress) {
                    break;
                }
            }
            match final_outcome {
                ReadOutcome::Finished => {
                    self.release_unattributed_stream(h, id);
                    self.retire_in_stream(h, id);
                }
                ReadOutcome::Reset(code) => {
                    if let Some(code) = classify_peer_stream_code(code) {
                        self.emit_stream_reset(h, id, code);
                    }
                    self.release_unattributed_stream(h, id);
                    self.retire_in_stream(h, id);
                }
                ReadOutcome::Open => {}
            }
            // Primary CONNECT end tears down the QUIC connection session.
            // Extra-session CONNECT end only retires that WT session.
            if is_connect_stream
                && matches!(final_outcome, ReadOutcome::Finished | ReadOutcome::Reset(_))
            {
                self.on_connect_stream_ended(h, id, is_primary_connect);
            }
            return;
        }

        // Self-opened bidi WT stream (peer's reply half).
        let handle = self
            .sessions
            .get(&h)
            .and_then(|s| s.self_bidi.get(&id).copied());
        if let Some(handle) = handle {
            let Some(&conn) = self.handle_to_id.get(&h) else {
                return;
            };
            let mut final_outcome = ReadOutcome::Open;
            for _ in 0..MAX_READ_BATCHES_PER_PUMP {
                if !self.has_event_slot_capacity(1) {
                    self.set_last_error("E_QUEUE_FULL: event queue item cap reached");
                    self.enqueue_capacity_waiter(h);
                    return;
                }
                let read_limit = self.stream_bytes_available(conn, handle);
                let mut data = Vec::with_capacity(read_limit.min(DATA_READ_BUF_CAP));
                let outcome = read_stream(self.conns.get_mut(&h), id, &mut data, read_limit);
                let made_progress = !data.is_empty();
                if should_backpressure_zero_progress_read(
                    read_limit,
                    made_progress,
                    outcome == ReadOutcome::Open,
                ) {
                    self.enqueue_capacity_waiter(h);
                    return;
                }
                let finished = outcome == ReadOutcome::Finished;
                if should_emit_self_bidi_chunk(made_progress, finished) {
                    self.push_event(WtEvent::StreamData {
                        conn,
                        stream: handle,
                        fin: finished,
                        data,
                    });
                }
                final_outcome = outcome;
                if should_stop_read_batch(outcome == ReadOutcome::Open, made_progress) {
                    break;
                }
            }
            self.on_self_bidi_read_outcome(h, id, handle, conn, final_outcome);
        }
    }

    fn on_self_bidi_read_outcome(
        &mut self,
        h: ConnectionHandle,
        id: StreamId,
        handle: u32,
        conn: u32,
        outcome: ReadOutcome,
    ) {
        match outcome {
            ReadOutcome::Finished => {
                if let Some(s) = self.sessions.get_mut(&h) {
                    s.self_bidi.remove(&id);
                }
                self.paused.remove(&handle);
                self.mark_stream_half_done(handle, HALF_RECV);
            }
            ReadOutcome::Reset(code) => {
                if let Some(code) = classify_peer_stream_code(code) {
                    self.push_event(WtEvent::StreamReset {
                        conn,
                        stream: handle,
                        code,
                    });
                }
                if let Some(s) = self.sessions.get_mut(&h) {
                    s.self_bidi.remove(&id);
                }
                self.paused.remove(&handle);
                self.mark_stream_half_done(handle, HALF_RECV);
            }
            ReadOutcome::Open => {}
        }
    }

    /// A CONNECT stream ended (FIN or reset). On an established session that is
    /// a peer-initiated close that carried no `WT_CLOSE_SESSION` capsule, so the
    /// session ends with code 0 and the QUIC connection survives. A primary
    /// CONNECT that ends *before* it was answered is a handshake failure and
    /// still fails the whole connection, so `ready` rejects.
    fn on_connect_stream_ended(
        &mut self,
        h: ConnectionHandle,
        id: StreamId,
        is_primary_connect: bool,
    ) {
        let established = self
            .sessions
            .get(&h)
            .map(|s| s.established)
            .unwrap_or(false);
        if is_primary_connect && !established {
            self.fail_session_before_establish(
                h,
                "E_SESSION_CLOSED: CONNECT ended before a response".into(),
            );
            return;
        }
        self.end_wt_session(h, id, 0, String::new(), String::new());
    }

    /// Decide whether an inbound QUIC datagram payload should be delivered to
    /// the host for this session (quarter-session-id demux).
    fn datagram_payload_for_session(session: &Session, dg: &[u8]) -> Option<(u64, Vec<u8>)> {
        let (qsid, payload) = h3::unwrap_datagram(dg)?;
        let sid = session.session_for_qsid(qsid)?;
        Some((u64::from(sid), payload.to_vec()))
    }

    /// Maximum bytes this peer-accepted stream may consume right now. Stream
    /// type/session-id varints are classified one byte at a time so even a
    /// caller-configured one-byte queue limit cannot accidentally pull an
    /// unaccounted application payload into the parser buffer.
    fn in_stream_read_limit(&self, h: ConnectionHandle, id: StreamId) -> usize {
        let Some(session) = self.sessions.get(&h) else {
            return 0;
        };
        let Some(stream) = session.in_streams.get(&id) else {
            return 0;
        };
        let Some(kind) = stream.kind else {
            return 1;
        };
        if matches!(kind, h3::stream_type::WT_UNI | h3::frame::WT_BIDI) {
            if !stream.sid_read {
                return 1;
            }
            let Some(handle) = stream.handle else {
                return 0;
            };
            let Some(&conn) = self.handle_to_id.get(&h) else {
                return 0;
            };
            return self.stream_bytes_available(conn, handle);
        }
        PROTOCOL_READ_CHUNK
    }

    /// What stream `handle` may queue for the host right now: the least of
    /// its own, its session's and the global budget. A stream always has a
    /// session by the time it has a handle; one without reads nothing.
    fn stream_bytes_available(&self, conn: u32, handle: u32) -> usize {
        self.stream_sessions.get(&handle).map_or(0, |&session_id| {
            self.governor
                .available_event_bytes(conn, session_id, Some(handle))
        })
    }

    /// A peer stream that ended before its session id was read cannot be
    /// attributed to a session, yet the peer counted it against one. Count it as
    /// opened and released on every live session of the connection so the two
    /// views do not drift (a deliberate over-grant; the governor still caps
    /// concurrency). Only streams that are WebTransport streams, or whose type
    /// is still unknown, qualify; control, QPACK and CONNECT streams do not.
    fn release_unattributed_stream(&mut self, h: ConnectionHandle, id: StreamId) {
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        let Some(st) = s.in_streams.get(&id) else {
            return;
        };
        if st.sid_read || st.handle.is_some() {
            return;
        }
        let may_be_wt = st.kind.is_none_or(|kind| {
            matches!(
                classify_peer_stream_kind(kind, st.is_bidi),
                PeerStreamClass::WebTransport
            )
        });
        if !may_be_wt {
            return;
        }
        let bidi = st.is_bidi;
        for rec in s.recv_flow.values_mut() {
            rec.flow.note_peer_opened(bidi);
            rec.flow.note_released(bidi);
        }
    }

    /// Write the newest `WT_MAX_STREAMS` limit for every live session that is
    /// due one. A session whose CONNECT stream has queued bytes keeps its grant
    /// due (it carries the newest value later); nothing is written for a
    /// session that no longer resolves.
    fn emit_flow_grants(&mut self, h: ConnectionHandle) {
        use crate::capsule::{flow_capsule_data_frame, FlowCapsule};
        let mut grants: Vec<(StreamId, FlowCapsule, u64)> = Vec::new();
        if let Some(s) = self.sessions.get_mut(&h) {
            let live: Vec<StreamId> = s
                .recv_flow
                .keys()
                .copied()
                .filter(|sid| {
                    s.resolve_wt_session(u64::from(*sid)).is_some()
                        && !s.pending_out.contains_key(sid)
                })
                .collect();
            for sid in live {
                let Some(rec) = s.recv_flow.get_mut(&sid) else {
                    continue;
                };
                if let Some(limit) = rec.flow.take_due_grant(true) {
                    grants.push((sid, FlowCapsule::MaxStreamsBidi, limit));
                }
                if let Some(limit) = rec.flow.take_due_grant(false) {
                    grants.push((sid, FlowCapsule::MaxStreamsUni, limit));
                }
            }
        }
        for (sid, kind, limit) in grants {
            self.write_protocol(h, sid, &flow_capsule_data_frame(kind, limit), false);
        }
    }

    /// Drop the read-side state of a finished/reset peer-accepted stream so it
    /// is no longer polled. Recv-only (uni) WT streams also release their
    /// write-side index entry — there is nothing left to address.
    fn retire_in_stream(&mut self, h: ConnectionHandle, id: StreamId) {
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        if let Some(st) = s.in_streams.remove(&id) {
            if let Some(hd) = st.handle {
                self.paused.remove(&hd);
                self.mark_stream_half_done(hd, HALF_RECV);
            }
        }
    }

    /// Record that one half of a WT stream is done; when both halves are done
    /// the handle's index/pause/tracking state is released. Uni streams have
    /// their missing half pre-marked at registration, so they release on their
    /// single half's completion.
    /// A handle that is no longer indexed was already released: nothing to do.
    fn mark_stream_half_done(&mut self, handle: u32, bit: u8) {
        if !self.stream_index.contains_key(&handle) {
            return;
        }
        let bits = self.half_done.entry(handle).or_insert(0);
        *bits |= bit;
        if *bits & (HALF_RECV | HALF_SEND) == HALF_RECV | HALF_SEND {
            let counted = *bits & STREAM_COUNTED != 0;
            self.half_done.remove(&handle);
            if counted {
                self.release_counted_stream(handle);
            }
            self.index_remove(handle);
            self.paused.remove(&handle);
            self.stream_reservations.remove(&handle);
        }
    }

    /// Give the credit of a finished, counted peer stream back to its session.
    /// Must run before `index_remove` erases where the stream lived.
    fn release_counted_stream(&mut self, handle: u32) {
        let Some(&(h, id)) = self.stream_index.get(&handle) else {
            return;
        };
        let Some(&session_id) = self.stream_sessions.get(&handle) else {
            return;
        };
        if let Some(s) = self.sessions.get_mut(&h) {
            release_recv_credit(&mut s.recv_flow, session_id, id.dir() == Dir::Bi);
        }
    }

    /// Insert a WT stream handle <-> (connection, quinn stream id) mapping into
    /// both the forward and reverse indexes, and record its session id.
    fn index_insert(&mut self, handle: u32, h: ConnectionHandle, sid: StreamId, session_id: u64) {
        self.stream_index.insert(handle, (h, sid));
        self.rev_index.insert((h, sid), handle);
        self.stream_sessions.insert(handle, session_id);
    }

    /// Remove a WT stream handle from both indexes.
    fn index_remove(&mut self, handle: u32) {
        if let Some((h, sid)) = self.stream_index.remove(&handle) {
            self.rev_index.remove(&(h, sid));
        }
        self.stream_sessions.remove(&handle);
    }

    /// Resolve a quinn StreamId to the WT stream handle it is surfaced as (O(1)).
    fn stream_handle_for(&self, h: ConnectionHandle, id: StreamId) -> Option<u32> {
        self.sessions
            .get(&h)
            .and_then(|s| {
                s.in_streams
                    .get(&id)
                    .and_then(|st| st.handle)
                    .or_else(|| s.self_bidi.get(&id).copied())
            })
            // Self-opened uni streams have no recv-side entry, only the index.
            .or_else(|| self.rev_index.get(&(h, id)).copied())
    }

    /// A graceful WebTransport session end (FIN/reset on the CONNECT stream)
    /// while the QUIC connection stays alive. Emit Closed once so awaiting
    /// `closed`/`ready` promises settle, and close the QUIC connection so the
    /// session + connection are reclaimed instead of lingering under keep-alive.
    /// Close a connection on a protocol violation (e.g. an oversized H3 frame).
    /// Emits `Closed` and tears down the QUIC connection. Uses graceful lookups
    /// — never panics / never poisons the registry.
    ///
    /// The connection stays in `conns`/`sessions` until `reap_locally_closed`
    /// runs at the end of the public call, because the callers keep using them.
    fn close_conn_protocol_error(&mut self, h: ConnectionHandle, code: u32, reason: &[u8]) {
        let detail = format!("E_PROTOCOL: {}", String::from_utf8_lossy(reason));
        self.close_conn_local(h, code, reason, detail);
    }

    /// `close_conn_protocol_error` with an explicit `ConnectionClosed.detail`
    /// (empty for a quiet close that is not a failure).
    fn close_conn_local(&mut self, h: ConnectionHandle, code: u32, reason: &[u8], detail: String) {
        let known = self.handle_to_id.contains_key(&h) || self.conns.contains_key(&h);
        if known && self.locally_closed.insert(h) {
            if let Some(&id) = self.handle_to_id.get(&h) {
                self.push_event(WtEvent::ConnectionClosed {
                    conn: id,
                    code,
                    detail,
                });
            }
        }
        if let Some(c) = self.conns.get_mut(&h) {
            c.close(
                self.last_now,
                VarInt::from_u32(code),
                Bytes::copy_from_slice(reason),
            );
        }
        self.release_connection_budget(h);
    }

    /// Release this connection's governor byte-budget NOW, without touching
    /// its state machine: quinn owns the connection until it surfaces
    /// `ConnectionLost`, but a burst of error-closes must not pin budget that
    /// admission decisions are made against across that window. Reservations
    /// release exactly once on drop, so the eventual `cleanup_connection` is a
    /// budget no-op. Rate-limiter connection counts are deliberately NOT
    /// released here — the connection still exists until quinn retires it, and
    /// freeing its per-host slot early would over-admit.
    fn release_connection_budget(&mut self, h: ConnectionHandle) {
        self.handshake_reservations.remove(&h);
        self.session_reservations.remove(&h);
        let stream_index = &self.stream_index;
        let stream_reservations = &mut self.stream_reservations;
        for (handle, &(sh, _)) in stream_index.iter() {
            if sh == h {
                stream_reservations.remove(handle);
            }
        }
    }

    /// Feed `WT_CLOSE_SESSION`/`WT_DRAIN_SESSION` capsule bytes (the payload of a
    /// DATA frame on an established CONNECT stream) into that session's
    /// assembler and act on every complete capsule. A malformed capsule is a
    /// protocol error: reset the CONNECT stream per §6.
    fn feed_session_capsules(&mut self, h: ConnectionHandle, sid: StreamId, payload: &[u8]) {
        {
            let Some(s) = self.sessions.get_mut(&h) else {
                return;
            };
            s.capsules.entry(sid).or_default().push(payload);
        }
        loop {
            let popped = match self
                .sessions
                .get_mut(&h)
                .and_then(|s| s.capsules.get_mut(&sid))
            {
                Some(asm) => asm.next(),
                None => return,
            };
            match popped {
                Ok(Some(crate::capsule::Capsule::Close { code, reason })) => {
                    self.end_wt_session(h, sid, code, reason, String::new());
                    return;
                }
                Ok(Some(crate::capsule::Capsule::Drain)) => {
                    let first = self
                        .sessions
                        .get_mut(&h)
                        .and_then(|s| s.capsules.get_mut(&sid))
                        .is_some_and(|asm| asm.note_drain());
                    if let Some(&conn) = self.handle_to_id.get(&h).filter(|_| first) {
                        self.push_event(WtEvent::SessionDraining {
                            conn,
                            session_id: u64::from(sid),
                        });
                    }
                    continue;
                }
                Ok(Some(crate::capsule::Capsule::Flow { kind, value })) => {
                    if let Some(rec) = self
                        .sessions
                        .get_mut(&h)
                        .and_then(|s| s.recv_flow.get_mut(&sid))
                    {
                        rec.peer_sent_capsule = true;
                    }
                    let verdict = self
                        .sessions
                        .get_mut(&h)
                        .and_then(|s| s.flow.get_mut(&sid))
                        .map(|flow| flow.on_capsule(kind, value));
                    if let Some(Err(violation)) = verdict {
                        self.abort_wt_session(
                            h,
                            sid,
                            crate::wt_error::WT_FLOW_CONTROL_ERROR,
                            &format!(
                                "E_PROTOCOL: WebTransport flow control violated: {}",
                                violation.detail()
                            ),
                        );
                        return;
                    }
                    continue;
                }
                Ok(Some(crate::capsule::Capsule::PerStreamFlow)) => {
                    // We never grant per-stream credit; only a peer that runs
                    // session flow control for real can be held to that.
                    let multi_session = self.wt_max_sessions > 1
                        && self
                            .sessions
                            .get(&h)
                            .and_then(|s| s.peer_settings.as_ref())
                            .is_some_and(|peer| peer.max_sessions_d13 > 1);
                    if multi_session {
                        self.abort_wt_session(
                            h,
                            sid,
                            crate::wt_error::WT_FLOW_CONTROL_ERROR,
                            "E_PROTOCOL: WebTransport flow control violated: per-stream flow-control capsule",
                        );
                        return;
                    }
                    continue;
                }
                Ok(None) => return,
                Err(_) => {
                    self.abort_wt_session(
                        h,
                        sid,
                        H3_MESSAGE_ERROR,
                        "E_PROTOCOL: malformed WebTransport capsule",
                    );
                    return;
                }
            }
        }
    }

    /// End one session because the peer broke the protocol on it: reset our
    /// half of its CONNECT stream and stop theirs with `code`, drop whatever we
    /// had queued for it, and close the session locally. The connection and its
    /// other sessions are untouched.
    fn abort_wt_session(&mut self, h: ConnectionHandle, sid: StreamId, code: u32, detail: &str) {
        if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.send_stream(sid).reset(VarInt::from_u32(code));
            let _ = conn.recv_stream(sid).stop(VarInt::from_u32(code));
        }
        if let Some(s) = self.sessions.get_mut(&h) {
            s.pending_out.remove(&sid);
        }
        self.set_last_error(detail.to_string());
        self.end_wt_session(h, sid, code, String::new(), detail.into());
    }

    /// A session just became established (we answered its CONNECT with a 2xx,
    /// or its 2xx arrived): start tracking what the peer lets us send, and
    /// grant the peer credit when we run with more than one session.
    fn on_session_established(&mut self, h: ConnectionHandle, sid: StreamId) {
        let local_max_sessions = self.wt_max_sessions;
        let limits = self.governor.limits();
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        let initial = s
            .peer_settings
            .as_ref()
            .and_then(|peer| true_multi_session_limits(local_max_sessions, peer));
        s.flow
            .insert(sid, crate::flow_control::SendFlow::new(initial));
        if local_max_sessions > 1 {
            use crate::capsule::{flow_capsule_data_frame, FlowCapsule};
            let flow = crate::flow_control::RecvFlow::new(
                limits.max_streams_per_session_bidi as u64,
                limits.max_streams_per_session_uni as u64,
            );
            let grants = [
                (FlowCapsule::MaxStreamsBidi, flow.advertised(true)),
                (FlowCapsule::MaxStreamsUni, flow.advertised(false)),
                (FlowCapsule::MaxData, GRANT_MAX_DATA),
            ];
            s.recv_flow.insert(
                sid,
                RecvRecord {
                    flow,
                    peer_sent_capsule: false,
                },
            );
            for (kind, value) in grants {
                self.write_protocol(h, sid, &flow_capsule_data_frame(kind, value), false);
            }
        }
    }

    /// Retire one established WebTransport session while the QUIC connection
    /// stays up: drop it from the session registry, reset its streams with
    /// `WT_SESSION_GONE`, and emit `SessionClosed` exactly once.
    fn end_wt_session(
        &mut self,
        h: ConnectionHandle,
        sid: StreamId,
        code: u32,
        reason: String,
        detail: String,
    ) {
        let Some(&conn) = self.handle_to_id.get(&h) else {
            return;
        };
        let live = match self.sessions.get_mut(&h) {
            Some(s) => {
                let removed = if s.connect_stream == Some(sid) {
                    let was_live = s.established && !s.connect_closed;
                    s.connect_closed = true;
                    was_live
                } else {
                    s.extra_sessions.remove(&sid)
                };
                s.capsules.remove(&sid);
                s.flow.remove(&sid);
                s.recv_flow.remove(&sid);
                s.extra_rx.remove(&sid);
                s.datagrams_dropped.remove(&u64::from(sid));
                removed
            }
            None => return,
        };
        if !live {
            return;
        }
        self.release_connect_stream(h, sid);
        self.reset_session_streams(h, u64::from(sid));
        self.push_session_closed(conn, u64::from(sid), code, reason, detail);
    }

    /// Release both local halves of an ended session's CONNECT stream: FIN our
    /// send half behind anything still queued, and STOP_SENDING the peer's.
    /// A bidirectional stream only returns its stream credit once both halves
    /// are done, so leaving either open makes every ended session on a pooled
    /// connection permanently consume one of the peer's stream slots.
    fn release_connect_stream(&mut self, h: ConnectionHandle, sid: StreamId) {
        self.finish_protocol(h, sid);
        self.stop_connect_recv(h, sid);
    }

    /// Stop reading an ended session's CONNECT stream and forget its parser
    /// state. Dropping the `in_streams` entry is also what stops a server's
    /// ended CONNECT from counting as an admitted-but-unlatched request.
    fn stop_connect_recv(&mut self, h: ConnectionHandle, sid: StreamId) {
        if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.recv_stream(sid).stop(VarInt::from_u32(0));
        }
        self.retire_in_stream(h, sid);
    }

    /// The primary CONNECT will never be answered — a non-2xx response, a peer
    /// FIN before any response, or an expired handshake deadline. The session
    /// never existed, so this fails the whole QUIC connection (emitting
    /// `ConnectionClosed`) rather than reporting a session close.
    fn fail_session_before_establish(&mut self, h: ConnectionHandle, detail: String) {
        let Some(&id) = self.handle_to_id.get(&h) else {
            return;
        };
        let already = self
            .sessions
            .get(&h)
            .map(|s| s.connect_closed)
            .unwrap_or(true);
        if already {
            return;
        }
        if let Some(s) = self.sessions.get_mut(&h) {
            s.connect_closed = true;
            s.extra_sessions.clear();
        }
        if self.locally_closed.insert(h) {
            self.push_event(WtEvent::ConnectionClosed {
                conn: id,
                code: 0,
                detail,
            });
        }
        // Tear down the QUIC connection too; `reap_locally_closed` retires it
        // at the end of the public call (quinn never reports a local close).
        if let Some(c) = self.conns.get_mut(&h) {
            c.close(self.last_now, VarInt::from_u32(0), Bytes::new());
        }
        self.release_connection_budget(h);
    }

    /// Peer STOP_SENDING on our send half: surface the code (none for
    /// `WT_SESSION_GONE`, see `classify_peer_stream_code`) and retire the send
    /// half. The recv half keeps flowing.
    fn on_stream_stopped(&mut self, h: ConnectionHandle, id: StreamId, code: Option<u32>) {
        if let Some(stream) = self.stream_handle_for(h, id) {
            let Some(&conn) = self.handle_to_id.get(&h) else {
                return;
            };
            if let Some(code) = code {
                self.push_event(WtEvent::StreamStopped { conn, stream, code });
            }
            self.mark_stream_half_done(stream, HALF_SEND);
            return;
        }
        let code = code.unwrap_or(crate::wt_error::WT_SESSION_GONE);
        // No WT stream handle: a bidi request/CONNECT stream whose peer no
        // longer wants our send half (it stopped it when it ended the session).
        // quinn leaves a stopped send half open until the application resets
        // it, which would keep the bidi stream and its credit alive for good.
        if id.dir() != Dir::Bi {
            return;
        }
        if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.send_stream(id).reset(VarInt::from_u32(code));
        }
        if let Some(s) = self.sessions.get_mut(&h) {
            s.pending_out.remove(&id);
        }
    }

    /// Pause reading a WT stream: inbound data stays in quinn's recv buffer,
    /// letting QUIC flow control throttle the sender.
    pub fn stream_pause(&mut self, stream: u32) {
        self.paused.insert(stream);
    }

    /// Resume a paused WT stream and immediately drain what buffered.
    pub fn stream_resume(&mut self, stream: u32) {
        if self.paused.remove(&stream) {
            if let Some(&(h, _)) = self.stream_index.get(&stream) {
                let now = Instant::now();
                self.note_now(now);
                self.read_streams(h, now);
                self.reap_locally_closed(now);
            }
        }
    }

    /// Classify and process bytes on a peer-accepted stream.
    fn process_in_stream(
        &mut self,
        h: ConnectionHandle,
        id: StreamId,
        data: &[u8],
        finished: bool,
        now: Instant,
    ) {
        // Append, decode the leading stream/frame type, and route by kind.
        enum Route {
            Control,
            /// Peer QPACK encoder stream — feed dynamic-table inserts.
            QpackEncoder,
            /// Peer QPACK decoder stream — section acks / ICI.
            QpackDecoder,
            /// A server-side H3 request (CONNECT) stream; parsed per-stream from
            /// its own InStream::buf so concurrent request streams never share a
            /// buffer and cannot interleave.
            ServerConnect {
                id: StreamId,
            },
            Ignore,
            WtData {
                handle: u32,
                payload: Vec<u8>,
                opened: Option<(u32, u64, u32, bool)>,
            },
            RejectWt {
                error: Cow<'static, str>,
                bidi: bool,
                /// Wire code for the RESET_STREAM / STOP_SENDING: raw 0 for a
                /// refused CONNECT request, raw WT_BUFFERED_STREAM_REJECTED for
                /// a WT stream naming no live session (§4.6), WT application
                /// code 0 for one refused over a limit, as the native server
                /// refuses it.
                code: VarInt,
            },
            /// The peer opened a stream past the limit we granted it, and it
            /// runs flow control: the whole session ends.
            FlowViolation {
                session: StreamId,
                bidi: bool,
            },
            None,
        }
        let route = 'route: {
            let Some(s) = self.sessions.get_mut(&h) else {
                return;
            };
            // Snapshot known WT session ids before borrowing `in_streams`
            // mutably — only the once-per-stream read that still has to resolve
            // the session-id varint consults them.
            let known_session_ids: HashSet<u64> =
                if s.in_streams.get(&id).is_some_and(|st| !st.sid_read) {
                    s.live_connect_streams().map(u64::from).collect()
                } else {
                    HashSet::new()
                };
            let unlatched_connects = count_unlatched_connect_streams(s);
            let active_wt = s.active_wt_count();
            let connect_cap = self.wt_max_sessions.max(1) as usize;
            // A peer that negotiated more than one session runs session flow
            // control, so it can be held to the limits we granted.
            let multi_session_peer = self.wt_max_sessions > 1
                && s.peer_settings
                    .as_ref()
                    .is_some_and(|peer| peer.max_sessions_d13 > 1);
            let Some(st) = s.in_streams.get_mut(&id) else {
                return;
            };
            st.buf.extend_from_slice(data);
            if st.kind.is_none() {
                if let Some((k, n)) = crate::varint::decode(&st.buf) {
                    st.kind = Some(k);
                    // A BIDI request stream (CONNECT) has no stream-type prefix —
                    // its first varint IS the HEADERS frame type, so keep it for
                    // the frame parser. Everything else (control/QPACK/WT stream
                    // type, or a uni whose first varint just happens to equal
                    // 0x01 == HEADERS, e.g. H3 PUSH) carries a type prefix we
                    // consume here.
                    if !(k == h3::frame::HEADERS && st.is_bidi) {
                        st.buf.drain(..n);
                    }
                } else {
                    return;
                }
            }
            match st.kind {
                Some(kind) => match classify_peer_stream_kind(kind, st.is_bidi) {
                    PeerStreamClass::Control => {
                        let drained = std::mem::take(&mut st.buf);
                        s.control_rx.extend_from_slice(&drained);
                        Route::Control
                    }
                    PeerStreamClass::ServerConnect => {
                        // Admit once against concurrent unlatched+active WT sessions.
                        // Do not charge Handshake/StreamOpen here — those buckets
                        // gate UDP handshakes and WT stream opens respectively;
                        // CONNECT storms fail closed via the admission cap + RESET.
                        if !st.connect_admitted {
                            let occupied = unlatched_connects + active_wt;
                            if occupied >= connect_cap {
                                st.buf.clear();
                                break 'route Route::RejectWt {
                                    error: "E_LIMIT_EXCEEDED: unlatched CONNECT admission cap"
                                        .into(),
                                    bidi: true,
                                    code: VarInt::from_u32(0),
                                };
                            }
                            st.connect_admitted = true;
                        }
                        if st.buf.len() > MAX_H3_FRAME_SIZE as usize {
                            st.buf.clear();
                            break 'route Route::RejectWt {
                                error: "E_LIMIT_EXCEEDED: CONNECT request buffer exceeded".into(),
                                bidi: true,
                                code: VarInt::from_u32(0),
                            };
                        }
                        Route::ServerConnect { id }
                    }
                    PeerStreamClass::QpackEncoder => {
                        let drained = std::mem::take(&mut st.buf);
                        s.qpack_encoder_rx.extend_from_slice(&drained);
                        Route::QpackEncoder
                    }
                    PeerStreamClass::QpackDecoder => {
                        let drained = std::mem::take(&mut st.buf);
                        s.qpack_decoder_rx.extend_from_slice(&drained);
                        Route::QpackDecoder
                    }
                    PeerStreamClass::WebTransport => {
                        // Consume the session-id varint once, then stream is raw data.
                        // Reject streams that name an unknown / closed WT session.
                        if !st.sid_read {
                            if let Some((sid, n)) = crate::varint::decode(&st.buf) {
                                if !known_session_ids.contains(&sid) {
                                    st.buf.clear();
                                    break 'route Route::RejectWt {
                                        error: "E_SESSION_CLOSED: unknown WebTransport session id"
                                            .into(),
                                        bidi: st.is_bidi,
                                        code: VarInt::from_u32(
                                            crate::wt_error::WT_BUFFERED_STREAM_REJECTED,
                                        ),
                                    };
                                }
                                st.sid_read = true;
                                st.wt_session_id = Some(sid);
                                st.buf.drain(..n);
                                // Count the stream against its session's credit,
                                // once, before any limiter can reject it.
                                let record =
                                    s.recv_flow.iter_mut().find(|(k, _)| u64::from(**k) == sid);
                                if let Some((&session, rec)) = record {
                                    let within = rec.flow.note_peer_opened(st.is_bidi);
                                    if !within && (multi_session_peer || rec.peer_sent_capsule) {
                                        st.buf.clear();
                                        break 'route Route::FlowViolation {
                                            session,
                                            bidi: st.is_bidi,
                                        };
                                    }
                                }
                            } else if !finished {
                                return;
                            }
                        }
                        if st.sid_read {
                            let mut opened: Option<(u32, u64, u32, bool)> = None;
                            if st.handle.is_none() {
                                let handle = self.next_stream;
                                let session_id = st.wt_session_id.unwrap_or(0);
                                let Some(next_stream) = self.next_stream.checked_add(1) else {
                                    release_recv_credit(&mut s.recv_flow, session_id, st.is_bidi);
                                    st.buf.clear();
                                    break 'route Route::RejectWt {
                                        error: "E_LIMIT_EXCEEDED: stream handle space exhausted"
                                            .into(),
                                        bidi: st.is_bidi,
                                        code: remap_wt_app_error(0),
                                    };
                                };
                                let Some(&conn_id) = self.handle_to_id.get(&h) else {
                                    return;
                                };
                                let stream_kind = if st.is_bidi {
                                    StreamKind::Bidi
                                } else {
                                    StreamKind::Uni
                                };
                                if self.is_server {
                                    if let Err(err) = self.rate_limiter.check_connection(
                                        now,
                                        conn_id,
                                        RateLimitDimension::StreamOpen,
                                    ) {
                                        release_recv_credit(
                                            &mut s.recv_flow,
                                            session_id,
                                            st.is_bidi,
                                        );
                                        st.buf.clear();
                                        break 'route Route::RejectWt {
                                            error: err.into(),
                                            bidi: st.is_bidi,
                                            code: remap_wt_app_error(0),
                                        };
                                    }
                                }
                                let reservation = match self.governor.reserve_stream(
                                    conn_id,
                                    session_id,
                                    stream_kind,
                                ) {
                                    Ok(reservation) => reservation,
                                    Err(err) => {
                                        release_recv_credit(
                                            &mut s.recv_flow,
                                            session_id,
                                            st.is_bidi,
                                        );
                                        st.buf.clear();
                                        break 'route Route::RejectWt {
                                            error: err,
                                            bidi: st.is_bidi,
                                            code: remap_wt_app_error(0),
                                        };
                                    }
                                };
                                self.next_stream = next_stream;
                                st.handle = Some(handle);
                                // Inline (not index_insert): `st` still borrows
                                // self.sessions here, so we touch only the disjoint
                                // index fields directly.
                                self.stream_index.insert(handle, (h, id));
                                self.rev_index.insert((h, id), handle);
                                self.stream_sessions.insert(handle, session_id);
                                self.stream_reservations.insert(handle, reservation);
                                // Peer-opened uni has no send half on our side.
                                let counted =
                                    s.recv_flow.keys().any(|k| u64::from(*k) == session_id);
                                let halves = if st.is_bidi { 0 } else { HALF_SEND };
                                self.half_done.insert(
                                    handle,
                                    halves | if counted { STREAM_COUNTED } else { 0 },
                                );
                                opened = Some((conn_id, session_id, handle, st.is_bidi));
                            }
                            // st.handle is Some here (set above or on a prior pass);
                            // fall back to Route::None rather than panicking if not.
                            match st.handle {
                                Some(handle) => {
                                    let payload = std::mem::take(&mut st.buf);
                                    Route::WtData {
                                        handle,
                                        payload,
                                        opened,
                                    }
                                }
                                None => Route::None,
                            }
                        } else {
                            Route::None
                        }
                    }
                    PeerStreamClass::Ignore => {
                        // Unknown/unsupported stream (incl. a uni whose type == 0x01,
                        // e.g. H3 PUSH): discard its bytes so the buffer can't grow
                        // without bound (a remote memory-exhaustion vector otherwise).
                        st.buf.clear();
                        Route::Ignore
                    }
                },
                None => Route::None,
            }
        };

        match route {
            Route::Control => self.parse_control(h),
            Route::QpackEncoder => {
                self.parse_qpack_encoder(h);
                // Inserts may unblock HEADERS waiting on Required Insert Count.
                self.retry_blocked_connects(h);
            }
            Route::QpackDecoder => {
                self.parse_qpack_decoder(h);
            }
            Route::ServerConnect { id } => self.parse_server_connect(h, id),
            Route::WtData {
                handle,
                payload,
                opened,
            } => {
                if let Some((conn, session_id, stream, bidi)) = opened {
                    self.push_event(WtEvent::StreamOpened {
                        conn,
                        session_id,
                        stream,
                        bidi,
                    });
                }
                if should_emit_stream_payload(payload.is_empty(), finished) {
                    let Some(&conn) = self.handle_to_id.get(&h) else {
                        return;
                    };
                    self.push_event(WtEvent::StreamData {
                        conn,
                        stream: handle,
                        fin: finished,
                        data: payload,
                    });
                }
            }
            Route::RejectWt { error, bidi, code } => {
                self.set_last_error(error);
                self.reject_in_stream(h, id, bidi, code);
            }
            Route::FlowViolation { session, bidi } => {
                self.reject_in_stream(
                    h,
                    id,
                    bidi,
                    VarInt::from_u32(crate::wt_error::WT_BUFFERED_STREAM_REJECTED),
                );
                self.abort_wt_session(
                    h,
                    session,
                    crate::wt_error::WT_FLOW_CONTROL_ERROR,
                    "E_PROTOCOL: WebTransport flow control violated: stream limit exceeded",
                );
            }
            Route::Ignore | Route::None => {}
        }
    }

    /// Refuse a peer stream: stop its receive half, reset our send half when it
    /// has one, and forget it.
    fn reject_in_stream(&mut self, h: ConnectionHandle, id: StreamId, bidi: bool, code: VarInt) {
        if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.recv_stream(id).stop(code);
            if should_reset_send_on_wt_reject(bidi) {
                let _ = conn.send_stream(id).reset(code);
            }
        }
        self.retire_in_stream(h, id);
    }

    fn parse_control(&mut self, h: ConnectionHandle) {
        let mut oversized = false;
        let local_max_sessions = self.wt_max_sessions;
        if let Some(s) = self.sessions.get_mut(&h) {
            loop {
                let buf = &s.control_rx;
                let Some((ftype, n1)) = crate::varint::decode(buf) else {
                    break;
                };
                let Some((flen, n2)) = crate::varint::decode(&buf[n1..]) else {
                    break;
                };
                // Bound the buffered frame: a peer advertising a huge length and
                // dribbling bytes would otherwise grow control_rx without limit.
                if flen > MAX_H3_FRAME_SIZE {
                    oversized = true;
                    break;
                }
                let header = n1 + n2;
                // Safe cast: flen <= MAX_H3_FRAME_SIZE (< usize::MAX on wasm32).
                let total = header + flen as usize;
                if buf.len() < total {
                    break;
                }
                // Only the first SETTINGS frame applies (RFC 9114 §7.2.4: a
                // second one is a connection error; we ignore it instead).
                if ftype == h3::frame::SETTINGS && s.peer_settings.is_none() {
                    if let Some(ps) = h3::parse_settings(&buf[header..total]) {
                        s.qpack_encoder.apply_peer_settings(
                            ps.qpack_max_table_capacity,
                            ps.qpack_blocked_streams,
                        );
                        // Sessions can be established before the peer's
                        // SETTINGS arrive.
                        if let Some(initial) = true_multi_session_limits(local_max_sessions, &ps) {
                            for flow in s.flow.values_mut() {
                                flow.adopt_initial(initial);
                            }
                        }
                        s.peer_settings = Some(ps);
                    }
                }
                s.control_rx.drain(..total);
            }
        }
        if oversized {
            self.close_conn_protocol_error(h, H3_EXCESSIVE_LOAD, b"H3 control frame too large");
        }
    }

    /// Feed peer QPACK encoder-stream instructions into the dynamic table.
    fn parse_qpack_encoder(&mut self, h: ConnectionHandle) {
        let mut ici: Option<(StreamId, Vec<u8>)> = None;
        let err = {
            let Some(s) = self.sessions.get_mut(&h) else {
                return;
            };
            if s.qpack_encoder_rx.len() > MAX_H3_FRAME_SIZE as usize {
                Some((
                    QPACK_ENCODER_STREAM_ERROR,
                    b"QPACK encoder stream too large".as_slice(),
                ))
            } else {
                let before = s.qpack_decoder.table().insert_count();
                match h3::feed_encoder_stream(&mut s.qpack_decoder, &s.qpack_encoder_rx) {
                    Ok(n) => {
                        s.qpack_encoder_rx.drain(..n);
                        let after = s.qpack_decoder.table().insert_count();
                        if after > before {
                            let delta = after - before;
                            s.qpack_decoder.note_insert_count_increment(delta);
                            if let Some(decoder_send) = s.qpack_decoder_send {
                                ici =
                                    Some((decoder_send, h3::encode_insert_count_increment(delta)));
                            }
                        }
                        None
                    }
                    Err(_) => Some((
                        QPACK_ENCODER_STREAM_ERROR,
                        b"QPACK encoder stream error".as_slice(),
                    )),
                }
            }
        };
        if let Some((code, reason)) = err {
            self.close_conn_protocol_error(h, code, reason);
            return;
        }
        if let Some((sid, bytes)) = ici {
            self.write_protocol(h, sid, &bytes, false);
        }
    }

    /// Consume peer decoder-stream ACKs / ICI and advance encoder Known Received Count.
    fn parse_qpack_decoder(&mut self, h: ConnectionHandle) {
        let err = {
            let Some(s) = self.sessions.get_mut(&h) else {
                return;
            };
            if s.qpack_decoder_rx.len() > MAX_H3_FRAME_SIZE as usize {
                Some((
                    QPACK_DECODER_STREAM_ERROR,
                    b"QPACK decoder stream too large".as_slice(),
                ))
            } else {
                match h3::feed_decoder_stream(&s.qpack_decoder_rx) {
                    Ok((n, ici_delta, section_acks)) => {
                        s.qpack_decoder_rx.drain(..n);
                        if ici_delta > 0 && s.qpack_encoder.note_peer_ici(ici_delta).is_err() {
                            Some((
                                QPACK_DECODER_STREAM_ERROR,
                                b"QPACK insert count increment exceeds inserts".as_slice(),
                            ))
                        } else {
                            for sid in section_acks {
                                if let Some(ric) = s.pending_section_ric.remove(&sid) {
                                    s.qpack_encoder.note_section_ack(ric);
                                }
                            }
                            None
                        }
                    }
                    Err(_) => Some((
                        QPACK_DECODER_STREAM_ERROR,
                        b"QPACK decoder stream error".as_slice(),
                    )),
                }
            }
        };
        if let Some((code, reason)) = err {
            self.close_conn_protocol_error(h, code, reason);
        }
    }

    /// Write optional encoder-stream inserts then HEADERS; track RIC for section-ack → KRC.
    fn write_encoded_headers(
        &mut self,
        h: ConnectionHandle,
        stream_id: StreamId,
        encoded: h3::EncodedHeaders,
    ) {
        if !encoded.encoder_stream.is_empty() {
            if let Some(enc_sid) = self.sessions.get(&h).and_then(|s| s.qpack_encoder_send) {
                self.write_protocol(h, enc_sid, &encoded.encoder_stream, false);
            }
        }
        self.write_protocol(h, stream_id, &encoded.headers_frame, false);
        if encoded.ric > 0 {
            if let Some(s) = self.sessions.get_mut(&h) {
                s.pending_section_ric
                    .insert(u64::from(stream_id), encoded.ric);
            }
        }
    }

    fn encode_status_for_session(
        &mut self,
        h: ConnectionHandle,
        status: &str,
    ) -> h3::EncodedHeaders {
        self.sessions
            .get_mut(&h)
            .and_then(|s| h3::encode_status_response_with(&mut s.qpack_encoder, status).ok())
            .unwrap_or_else(|| h3::EncodedHeaders {
                headers_frame: h3::encode_status_response(status),
                encoder_stream: Vec::new(),
                ric: 0,
            })
    }

    fn encode_connect_ok_for_session(&mut self, h: ConnectionHandle) -> h3::EncodedHeaders {
        self.sessions
            .get_mut(&h)
            .and_then(|s| h3::encode_connect_response_ok_with(&mut s.qpack_encoder).ok())
            .unwrap_or_else(|| h3::EncodedHeaders {
                headers_frame: h3::encode_connect_response_ok(),
                encoder_stream: Vec::new(),
                ric: 0,
            })
    }

    fn emit_qpack_section_ack(&mut self, h: ConnectionHandle, stream_id: StreamId, ric: u64) {
        if ric == 0 {
            return;
        }
        let Some(decoder_send) = self.sessions.get(&h).and_then(|s| s.qpack_decoder_send) else {
            return;
        };
        let bytes = h3::encode_section_acknowledgement(u64::from(stream_id));
        self.write_protocol(h, decoder_send, &bytes, false);
    }

    /// After encoder-stream inserts, retry request/CONNECT streams that may
    /// have been waiting on Required Insert Count.
    fn retry_blocked_connects(&mut self, h: ConnectionHandle) {
        let ids: Vec<StreamId> = self
            .sessions
            .get(&h)
            .map(|s| {
                s.in_streams
                    .iter()
                    .filter(|(_, st)| st.kind == Some(h3::frame::HEADERS) && st.is_bidi)
                    .map(|(id, _)| *id)
                    .collect()
            })
            .unwrap_or_default();
        for id in ids {
            self.parse_server_connect(h, id);
        }
        if self
            .sessions
            .get(&h)
            .map(|s| s.connect_self_opened && !s.connect_rx.is_empty())
            .unwrap_or(false)
        {
            self.parse_client_connect(h);
        }
        let pending_ids: Vec<StreamId> = self
            .sessions
            .get(&h)
            .map(|s| s.pending_client_connects.keys().copied().collect())
            .unwrap_or_default();
        for id in pending_ids {
            self.parse_pending_client_connect(h, id);
        }
    }

    /// Server: parse HEADERS frames from a request stream's OWN buffer
    /// (`in_streams[stream_id].buf`). Every complete frame is drained (a
    /// non-CONNECT request can never wedge), a real WebTransport CONNECT is
    /// answered with 200 and establishes a session (latching the CONNECT
    /// stream to `stream_id`) up to `wt_max_sessions`, and any other request
    /// is rejected with 404. Over-cap CONNECT is rejected with 429 +
    /// `E_LIMIT_EXCEEDED` (stable, no panic).
    fn parse_server_connect(&mut self, h: ConnectionHandle, stream_id: StreamId) {
        let Some(&id) = self.handle_to_id.get(&h) else {
            return;
        };
        loop {
            let hdr = {
                let Some(st) = self
                    .sessions
                    .get(&h)
                    .and_then(|s| s.in_streams.get(&stream_id))
                else {
                    return;
                };
                decode_frame_header(&st.buf)
            };
            let (header, total, ftype) = match hdr {
                FrameHdr::Ready {
                    header,
                    total,
                    ftype,
                } => (header, total, ftype),
                FrameHdr::Incomplete => return,
                FrameHdr::TooLarge => {
                    self.close_conn_protocol_error(h, H3_EXCESSIVE_LOAD, b"H3 frame too large");
                    return;
                }
            };

            if ftype != h3::frame::HEADERS {
                // Once the CONNECT is established its DATA frames carry session
                // capsules (§6); before that a request body is not our business.
                let capsule_payload = self
                    .sessions
                    .get(&h)
                    .filter(|s| ftype == h3::frame::DATA && s.is_wt_connect(stream_id))
                    .and_then(|s| s.in_streams.get(&stream_id))
                    .map(|st| st.buf[header..total].to_vec());
                if let Some(st) = self
                    .sessions
                    .get_mut(&h)
                    .and_then(|s| s.in_streams.get_mut(&stream_id))
                {
                    st.buf.drain(..total);
                }
                if let Some(payload) = capsule_payload {
                    self.feed_session_capsules(h, stream_id, &payload);
                }
                continue;
            }

            let decode_result = {
                let Some(s) = self.sessions.get(&h) else {
                    return;
                };
                let Some(st) = s.in_streams.get(&stream_id) else {
                    return;
                };
                h3::decode_field_section(&st.buf[header..total], &s.qpack_decoder)
            };
            match decode_result {
                Err(h3::QpackError::Blocked) => {
                    if let Err(reason) =
                        note_qpack_header_blocked(&mut self.sessions, h, Some(stream_id))
                    {
                        self.close_conn_protocol_error(h, QPACK_DECOMPRESSION_FAILED, reason);
                    }
                    return;
                }
                Err(h3::QpackError::Invalid) => {
                    self.close_conn_protocol_error(
                        h,
                        QPACK_DECOMPRESSION_FAILED,
                        b"QPACK decompression failed",
                    );
                    return;
                }
                Err(h3::QpackError::TooLarge) => {
                    self.close_conn_protocol_error(
                        h,
                        H3_EXCESSIVE_LOAD,
                        b"H3 field section too large",
                    );
                    return;
                }
                Ok((headers, ric)) => {
                    clear_qpack_header_blocked(&mut self.sessions, h, stream_id);
                    if let Some(s) = self.sessions.get_mut(&h) {
                        if let Some(st) = s.in_streams.get_mut(&stream_id) {
                            st.buf.drain(..total);
                        }
                    }
                    self.emit_qpack_section_ack(h, stream_id, ric);

                    let is_connect = headers_are_webtransport_connect(&headers);
                    if !is_connect {
                        let resp = self.encode_status_for_session(h, "404");
                        self.write_encoded_headers(h, stream_id, resp);
                        self.finish_protocol(h, stream_id);
                        continue;
                    }

                    let already_this = self
                        .sessions
                        .get(&h)
                        .map(|s| s.is_wt_connect(stream_id))
                        .unwrap_or(false);
                    if already_this {
                        continue;
                    }

                    // Over the per-IP handshake rate: answer 429, as native
                    // does after the QUIC handshake; clients report
                    // E_RATE_LIMITED. The client closes the connection. One
                    // handshake per connection: a further session on it
                    // (wtMaxSessions > 1) costs no handshake.
                    let first_connect = self.sessions.get(&h).is_some_and(|s| !s.established);
                    let admitted = if first_connect {
                        self.rate_limiter.check_connection(
                            self.last_now,
                            id,
                            RateLimitDimension::Handshake,
                        )
                    } else {
                        Ok(())
                    };
                    match admitted {
                        Ok(()) => {}
                        Err(err) if err.starts_with("E_RATE_LIMITED") => {
                            self.set_last_error(err);
                            let resp = self.encode_status_for_session(h, "429");
                            self.write_encoded_headers(h, stream_id, resp);
                            self.finish_protocol(h, stream_id);
                            continue;
                        }
                        Err(err) => {
                            self.close_conn_local(h, 0, b"rate limiter unavailable", err);
                            return;
                        }
                    }

                    // Over maxSessions: close with 3992 at the CONNECT,
                    // without answering it, as native refuses an over-cap
                    // session. The connection's sessions share one slot.
                    if !self.session_reservations.contains_key(&h) {
                        match self.governor.reserve_session(id) {
                            Ok(session) => {
                                self.session_reservations.insert(h, session);
                            }
                            Err(err) => {
                                self.set_last_error(err.to_string());
                                self.close_conn_local(
                                    h,
                                    LIMIT_EXCEEDED_CLOSE_CODE,
                                    b"E_LIMIT_EXCEEDED",
                                    "E_LIMIT_EXCEEDED: maxSessions reached".into(),
                                );
                                return;
                            }
                        }
                    }

                    let active = self
                        .sessions
                        .get(&h)
                        .map(|s| s.active_wt_count())
                        .unwrap_or(0);
                    if active >= self.wt_max_sessions as usize {
                        self.set_last_error("E_LIMIT_EXCEEDED: SETTINGS_WT_MAX_SESSIONS exceeded");
                        let resp = self.encode_status_for_session(h, "429");
                        self.write_encoded_headers(h, stream_id, resp);
                        self.finish_protocol(h, stream_id);
                        continue;
                    }

                    let resp = self.encode_connect_ok_for_session(h);
                    self.write_encoded_headers(h, stream_id, resp);
                    if let Some(s) = self.sessions.get_mut(&h) {
                        if !s.established || s.connect_stream.is_none() {
                            s.connect_stream = Some(stream_id);
                            s.established = true;
                            s.connect_closed = false;
                        } else {
                            s.extra_sessions.insert(stream_id);
                        }
                        s.connect_deadline = None;
                    }
                    self.handshake_reservations.remove(&h);
                    // After the 2xx above: the client drops any DATA frame that
                    // arrives before the response headers.
                    self.on_session_established(h, stream_id);
                    self.push_event(WtEvent::SessionEstablished {
                        conn: id,
                        session_id: u64::from(stream_id),
                    });
                }
            }
        }
    }

    /// Client: parse the server's CONNECT response from `connect_rx` (the one
    /// self-opened CONNECT stream — never shared, so no interleaving). A 200
    /// establishes; any other final status closes the session so `ready`
    /// rejects instead of hanging.
    fn parse_client_connect(&mut self, h: ConnectionHandle) {
        let Some(&id) = self.handle_to_id.get(&h) else {
            return;
        };
        loop {
            let hdr = {
                let Some(s) = self.sessions.get(&h) else {
                    return;
                };
                decode_frame_header(&s.connect_rx)
            };
            let (header, total, ftype) = match hdr {
                FrameHdr::Ready {
                    header,
                    total,
                    ftype,
                } => (header, total, ftype),
                FrameHdr::Incomplete => return,
                FrameHdr::TooLarge => {
                    self.close_conn_protocol_error(h, H3_EXCESSIVE_LOAD, b"H3 frame too large");
                    return;
                }
            };
            if ftype != h3::frame::HEADERS {
                // Post-200 DATA frames on the CONNECT stream carry session
                // capsules (§6).
                let capsule = self
                    .sessions
                    .get(&h)
                    .filter(|s| ftype == h3::frame::DATA && s.established && !s.connect_closed)
                    .and_then(|s| Some((s.connect_stream?, s.connect_rx[header..total].to_vec())));
                if let Some(s) = self.sessions.get_mut(&h) {
                    s.connect_rx.drain(..total);
                }
                if let Some((sid, payload)) = capsule {
                    self.feed_session_capsules(h, sid, &payload);
                }
                continue;
            }
            let (established, closed) = self
                .sessions
                .get(&h)
                .map(|s| (s.established, s.connect_closed))
                .unwrap_or((true, true));
            if closed {
                // Session already failed/closed; ignore further CONNECT frames
                // (a late 200 must not resurrect a discarded session).
                if let Some(s) = self.sessions.get_mut(&h) {
                    s.connect_rx.drain(..total);
                }
                continue;
            }
            let decode_result = {
                let Some(s) = self.sessions.get(&h) else {
                    return;
                };
                h3::decode_field_section(&s.connect_rx[header..total], &s.qpack_decoder)
            };
            let headers = match decode_result {
                Err(h3::QpackError::Blocked) => {
                    let sid = self.sessions.get(&h).and_then(|s| s.connect_stream);
                    if let Err(reason) = note_qpack_header_blocked(&mut self.sessions, h, sid) {
                        self.close_conn_protocol_error(h, QPACK_DECOMPRESSION_FAILED, reason);
                    }
                    return;
                }
                Err(h3::QpackError::Invalid) => {
                    self.close_conn_protocol_error(
                        h,
                        QPACK_DECOMPRESSION_FAILED,
                        b"QPACK decompression failed",
                    );
                    return;
                }
                Err(h3::QpackError::TooLarge) => {
                    self.close_conn_protocol_error(
                        h,
                        H3_EXCESSIVE_LOAD,
                        b"H3 field section too large",
                    );
                    return;
                }
                Ok((headers, ric)) => {
                    if let Some(sid) = self.sessions.get(&h).and_then(|s| s.connect_stream) {
                        clear_qpack_header_blocked(&mut self.sessions, h, sid);
                    }
                    if let Some(s) = self.sessions.get_mut(&h) {
                        s.connect_rx.drain(..total);
                    }
                    if let Some(sid) = self.sessions.get(&h).and_then(|s| s.connect_stream) {
                        self.emit_qpack_section_ack(h, sid, ric);
                    }
                    headers
                }
            };
            // Strictly parse the numeric :status (a malformed value is a bad
            // response, not an interim one).
            let status: Option<u16> = headers
                .iter()
                .find(|(k, _)| k == ":status")
                .and_then(|(_, v)| v.parse().ok());
            match classify_connect_status(status) {
                // 2xx establishes the WebTransport session.
                ConnectStatusKind::Success => {
                    if !established {
                        let session_id = self
                            .sessions
                            .get(&h)
                            .and_then(|s| s.connect_stream)
                            .map(u64::from)
                            .unwrap_or(0);
                        if let Some(s) = self.sessions.get_mut(&h) {
                            s.established = true;
                            s.connect_deadline = None; // handshake done
                        }
                        self.handshake_reservations.remove(&h);
                        if let Some(sid) = self.sessions.get(&h).and_then(|s| s.connect_stream) {
                            self.on_session_established(h, sid);
                        }
                        self.push_event(WtEvent::SessionEstablished {
                            conn: id,
                            session_id,
                        });
                    }
                }
                // 1xx interim informational — wait for the final response (the
                // connect deadline still bounds an interim-only / silent server).
                ConnectStatusKind::Interim => {}
                // Any other final status, or an unparseable/missing one: the
                // session will never establish. Route through the graceful-close
                // helper (exactly one Closed, QUIC torn down, FIN then a no-op).
                ConnectStatusKind::Failure => {
                    if !established {
                        let detail = connect_rejected_detail(status);
                        self.fail_session_before_establish(h, detail);
                        return;
                    }
                }
            }
        }
    }

    /// Client: a secondary CONNECT stream past its 200 carries only session
    /// capsules (§6). Unlike the primary and server paths this buffer exists
    /// solely for them, so every non-DATA frame is discarded.
    fn parse_extra_connect_capsules(&mut self, h: ConnectionHandle, stream_id: StreamId) {
        loop {
            let hdr = {
                let Some(buf) = self
                    .sessions
                    .get(&h)
                    .and_then(|s| s.extra_rx.get(&stream_id))
                else {
                    return;
                };
                decode_frame_header(buf)
            };
            let (header, total, ftype) = match hdr {
                FrameHdr::Ready {
                    header,
                    total,
                    ftype,
                } => (header, total, ftype),
                FrameHdr::Incomplete => return,
                FrameHdr::TooLarge => {
                    self.close_conn_protocol_error(h, H3_EXCESSIVE_LOAD, b"H3 frame too large");
                    return;
                }
            };
            let payload = match self
                .sessions
                .get_mut(&h)
                .and_then(|s| s.extra_rx.get_mut(&stream_id))
            {
                Some(buf) => {
                    let payload = (ftype == h3::frame::DATA).then(|| buf[header..total].to_vec());
                    buf.drain(..total);
                    payload
                }
                None => return,
            };
            if let Some(payload) = payload {
                self.feed_session_capsules(h, stream_id, &payload);
            }
        }
    }

    /// Client: parse a secondary CONNECT response from a pending buffer.
    fn parse_pending_client_connect(&mut self, h: ConnectionHandle, stream_id: StreamId) {
        let Some(&conn_id) = self.handle_to_id.get(&h) else {
            return;
        };
        loop {
            let hdr = {
                let Some(pending) = self
                    .sessions
                    .get(&h)
                    .and_then(|s| s.pending_client_connects.get(&stream_id))
                else {
                    return;
                };
                decode_frame_header(&pending.rx)
            };
            let (header, total, ftype) = match hdr {
                FrameHdr::Ready {
                    header,
                    total,
                    ftype,
                } => (header, total, ftype),
                FrameHdr::Incomplete => return,
                FrameHdr::TooLarge => {
                    self.close_conn_protocol_error(h, H3_EXCESSIVE_LOAD, b"H3 frame too large");
                    return;
                }
            };
            if ftype != h3::frame::HEADERS {
                if let Some(pending) = self
                    .sessions
                    .get_mut(&h)
                    .and_then(|s| s.pending_client_connects.get_mut(&stream_id))
                {
                    pending.rx.drain(..total);
                }
                continue;
            }
            let decode_result = {
                let Some(s) = self.sessions.get(&h) else {
                    return;
                };
                let Some(pending) = s.pending_client_connects.get(&stream_id) else {
                    return;
                };
                h3::decode_field_section(&pending.rx[header..total], &s.qpack_decoder)
            };
            let headers = match decode_result {
                Err(h3::QpackError::Blocked) => {
                    if let Err(reason) =
                        note_qpack_header_blocked(&mut self.sessions, h, Some(stream_id))
                    {
                        self.close_conn_protocol_error(h, QPACK_DECOMPRESSION_FAILED, reason);
                    }
                    return;
                }
                Err(h3::QpackError::Invalid) => {
                    self.close_conn_protocol_error(
                        h,
                        QPACK_DECOMPRESSION_FAILED,
                        b"QPACK decompression failed",
                    );
                    return;
                }
                Err(h3::QpackError::TooLarge) => {
                    self.close_conn_protocol_error(
                        h,
                        H3_EXCESSIVE_LOAD,
                        b"H3 field section too large",
                    );
                    return;
                }
                Ok((headers, ric)) => {
                    clear_qpack_header_blocked(&mut self.sessions, h, stream_id);
                    if let Some(pending) = self
                        .sessions
                        .get_mut(&h)
                        .and_then(|s| s.pending_client_connects.get_mut(&stream_id))
                    {
                        pending.rx.drain(..total);
                    }
                    self.emit_qpack_section_ack(h, stream_id, ric);
                    headers
                }
            };
            let status: Option<u16> = headers
                .iter()
                .find(|(k, _)| k == ":status")
                .and_then(|(_, v)| v.parse().ok());
            match classify_connect_status(status) {
                ConnectStatusKind::Success => {
                    // Whatever followed the 200 in the same flight (a close
                    // capsule, say) belongs to the session now.
                    let mut trailing = Vec::new();
                    if let Some(s) = self.sessions.get_mut(&h) {
                        if let Some(pending) = s.pending_client_connects.remove(&stream_id) {
                            trailing = pending.rx;
                        }
                        s.extra_sessions.insert(stream_id);
                        if !trailing.is_empty() {
                            s.extra_rx.insert(stream_id, trailing);
                        }
                    }
                    // Before the capsules that trailed the 2xx are processed.
                    self.on_session_established(h, stream_id);
                    self.push_event(WtEvent::SessionEstablished {
                        conn: conn_id,
                        session_id: u64::from(stream_id),
                    });
                    self.parse_extra_connect_capsules(h, stream_id);
                    return;
                }
                ConnectStatusKind::Interim => {}
                ConnectStatusKind::Failure => {
                    if let Some(s) = self.sessions.get_mut(&h) {
                        s.pending_client_connects.remove(&stream_id);
                    }
                    if let Some(conn) = self.conns.get_mut(&h) {
                        let _ = conn.send_stream(stream_id).reset(VarInt::from_u32(0));
                        let _ = conn.recv_stream(stream_id).stop(VarInt::from_u32(0));
                    }
                    let detail = connect_rejected_detail(status);
                    self.push_session_closed(
                        conn_id,
                        u64::from(stream_id),
                        0,
                        String::new(),
                        detail,
                    );
                    return;
                }
            }
        }
    }

    fn drain_datagrams(&mut self, h: ConnectionHandle, now: Instant) {
        let Some(&id) = self.handle_to_id.get(&h) else {
            return;
        };
        loop {
            if !self.has_event_slot_capacity(1) {
                self.enqueue_capacity_waiter(h);
                return;
            }
            // The session a datagram belongs to is only known once it has been
            // read, so only the global budget can hold datagrams back in quinn;
            // one that does not fit its session's budget is dropped below.
            if self.governor.available_global_event_bytes() == 0 {
                self.enqueue_capacity_waiter(h);
                return;
            }
            let dg = match self.conns.get_mut(&h) {
                Some(c) => c.datagrams().recv(),
                None => return,
            };
            let Some(dg) = dg else { break };
            // Demux by quarter-session-id: only deliver datagrams that map to a
            // live WT session on this connection (isolation between sessions).
            let Some(session) = self.sessions.get(&h) else {
                continue;
            };
            let Some((session_id, payload)) = Self::datagram_payload_for_session(session, &dg)
            else {
                continue;
            };
            // Over the per-IP ingress rate: drop this datagram and keep the
            // connection, as native does. The limiter already counted it
            // (`rateLimitedDatagramIngressCount`). Any other limiter error
            // (missing ownership) still fails the connection closed.
            if self.is_server {
                if let Err(err) =
                    self.rate_limiter
                        .check_connection(now, id, RateLimitDimension::DatagramIngress)
                {
                    let rate_limited = err.starts_with("E_RATE_LIMITED");
                    self.set_last_error(err);
                    if rate_limited {
                        self.count_session_datagram_dropped(h, session_id);
                        continue;
                    }
                    self.close_conn_local(
                        h,
                        0,
                        b"rate limiter unavailable",
                        "E_INTERNAL: rate limiter unavailable".into(),
                    );
                    break;
                }
                // Larger than this server's `maxDatagramSize`: drop and count
                // it, after the rate check, as native does.
                if payload.len() > self.governor.limits().max_datagram_size {
                    self.governor.count_datagram_dropped_too_large();
                    self.count_session_datagram_dropped(h, session_id);
                    continue;
                }
            }
            if let Err(err) = self.try_push_event(WtEvent::Datagram {
                conn: id,
                session_id,
                data: payload,
            }) {
                // Does not fit the queued-byte budget (the event-slot cap is
                // checked at the top of the loop, so it cannot be the cause):
                // drop and count it, like native; the connection and its
                // sessions stay up.
                self.set_last_error(err);
                self.governor.count_datagram_dropped();
                self.count_session_datagram_dropped(h, session_id);
            }
        }
    }

    fn count_session_datagram_dropped(&mut self, h: ConnectionHandle, session_id: u64) {
        if let Some(s) = self.sessions.get_mut(&h) {
            *s.datagrams_dropped.entry(session_id).or_default() += 1;
        }
    }

    fn emit_stream_reset(&mut self, h: ConnectionHandle, id: StreamId, code: u32) {
        if let Some(stream) = self.stream_handle_for(h, id) {
            let Some(&conn) = self.handle_to_id.get(&h) else {
                return;
            };
            self.push_event(WtEvent::StreamReset { conn, stream, code });
        }
    }

    /// Send a WebTransport datagram on the given session's CONNECT context.
    ///
    /// Like native, the payload must fit the session's and the endpoint's
    /// queued-byte budgets at the moment of sending; it holds no reservation
    /// past this call. When it does not fit the call fails with
    /// [`DATAGRAM_BUDGET_FULL`] so the host can wait for capacity.
    pub fn send_datagram(&mut self, conn_id: u32, session_id: u64, payload: &[u8]) -> bool {
        if datagram_payload_exceeds_caps(
            payload.len(),
            self.governor.limits().max_datagram_size,
            self.max_datagram_size(conn_id, session_id),
        ) {
            self.set_last_error("E_LIMIT_EXCEEDED: maxDatagramSize exceeded");
            return false;
        }
        self.send_datagram_framed(conn_id, session_id, payload)
    }

    /// Frame + quinn send without the application-size pre-check (test-only).
    /// Used to exercise `SendDatagramError::TooLarge` / queue-full arms that the
    /// production pre-check otherwise makes unreachable.
    #[cfg(test)]
    pub(crate) fn send_datagram_unchecked_size(
        &mut self,
        conn_id: u32,
        session_id: u64,
        payload: &[u8],
    ) -> bool {
        self.send_datagram_framed(conn_id, session_id, payload)
    }

    fn send_datagram_framed(&mut self, conn_id: u32, session_id: u64, payload: &[u8]) -> bool {
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return false;
        };
        let Some(_connect_stream) = self
            .sessions
            .get(&h)
            .and_then(|s| s.resolve_wt_session(session_id))
        else {
            self.set_last_error("E_SESSION_CLOSED: session not established");
            return false;
        };
        if self
            .governor
            .available_event_bytes(conn_id, session_id, None)
            < payload.len()
        {
            self.set_last_error(DATAGRAM_BUDGET_FULL);
            return false;
        }
        let framed = h3::wrap_datagram(session_id, payload);
        match self.conns.get_mut(&h) {
            Some(c) => match c.datagrams().send(Bytes::from(framed), true) {
                Ok(_) => true,
                Err(SendDatagramError::TooLarge) => {
                    self.set_last_error("E_LIMIT_EXCEEDED: maxDatagramSize exceeded");
                    false
                }
                Err(_) => {
                    self.set_last_error("E_QUEUE_FULL: datagram send queue blocked");
                    false
                }
            },
            None => {
                self.set_last_error("E_SESSION_CLOSED: connection missing");
                false
            }
        }
    }

    /// Effective WebTransport application payload cap for the given session.
    /// Quinn reports the full QUIC DATAGRAM payload cap, so remove the encoded
    /// quarter-session-id prefix before exposing it to callers.
    pub fn max_datagram_size(&mut self, conn_id: u32, session_id: u64) -> Option<usize> {
        let configured = self.governor.limits().max_datagram_size;
        let &h = self.id_to_handle.get(&conn_id)?;
        let _ = self.sessions.get(&h)?.resolve_wt_session(session_id)?;
        let context_len = h3::datagram_prefix_len(session_id);
        let transport = self.conns.get_mut(&h)?.datagrams().max_size()?;
        Some(configured.min(transport.saturating_sub(context_len)))
    }

    /// Open a WebTransport stream on `session_id`. `bidi` selects bidirectional
    /// vs unidirectional. Returns the stream handle, or -1 on failure.
    pub fn open_stream(&mut self, conn_id: u32, session_id: u64, bidi: bool) -> i32 {
        self.open_stream_counting(conn_id, session_id, bidi, true)
    }

    /// [`open_stream`](Self::open_stream) retried by an open that waits for a
    /// slot (`waitUntilAvailable`); its refusal was counted on the first try.
    pub fn retry_open_stream(&mut self, conn_id: u32, session_id: u64, bidi: bool) -> i32 {
        self.open_stream_counting(conn_id, session_id, bidi, false)
    }

    fn open_stream_counting(
        &mut self,
        conn_id: u32,
        session_id: u64,
        bidi: bool,
        count_refusal: bool,
    ) -> i32 {
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return -1;
        };
        let Some(session_sid) = self
            .sessions
            .get(&h)
            .and_then(|s| s.resolve_wt_session(session_id))
        else {
            self.set_last_error("E_SESSION_CLOSED: session not established");
            return -1;
        };
        let blocked_by_peer = self
            .sessions
            .get(&h)
            .and_then(|s| s.flow.get(&session_sid))
            .is_some_and(|flow| !flow.may_open(bidi));
        if blocked_by_peer {
            self.set_last_error("E_LIMIT_EXCEEDED: WebTransport stream limit reached");
            return -1;
        }
        let stream_kind = if bidi {
            StreamKind::Bidi
        } else {
            StreamKind::Uni
        };
        let dir = if bidi { Dir::Bi } else { Dir::Uni };
        let handle = self.next_stream;
        let Some(next_stream) = self.next_stream.checked_add(1) else {
            self.set_last_error("E_LIMIT_EXCEEDED: stream handle space exhausted");
            return -1;
        };
        // Reserve the application-visible capacity before opening the QUIC
        // stream. A rejected limit+1 open must not leave an untracked QUIC
        // stream (and its already-written WT header) alive behind the facade.
        let reserved = if count_refusal {
            self.governor
                .reserve_stream(conn_id, session_id, stream_kind)
        } else {
            self.governor
                .retry_reserve_stream(conn_id, session_id, stream_kind)
        };
        let reservation = match reserved {
            Ok(reservation) => reservation,
            Err(err) => {
                self.set_last_error(err);
                return -1;
            }
        };
        let Some(conn) = self.conns.get_mut(&h) else {
            self.set_last_error("E_SESSION_CLOSED: connection missing");
            return -1;
        };
        let Some(sid) = conn.streams().open(dir) else {
            self.set_last_error("E_LIMIT_EXCEEDED: stream capacity unavailable");
            return -1;
        };
        if let Some(flow) = self
            .sessions
            .get_mut(&h)
            .and_then(|s| s.flow.get_mut(&session_sid))
        {
            flow.note_opened(bidi);
        }
        // WT stream header: signal type + session id.
        let mut header = Vec::new();
        let signal = if bidi {
            h3::frame::WT_BIDI
        } else {
            h3::stream_type::WT_UNI
        };
        crate::varint::encode(signal, &mut header);
        crate::varint::encode(session_id, &mut header);
        // Queued, not dropped, when the send window is closed: the header goes
        // out ahead of any payload once credit opens.
        self.write_protocol(h, sid, &header, false);

        self.next_stream = next_stream;
        self.index_insert(handle, h, sid, session_id);
        // Self-opened uni has no recv half on our side.
        self.half_done
            .insert(handle, if bidi { 0 } else { HALF_RECV });
        if bidi {
            if let Some(s) = self.sessions.get_mut(&h) {
                s.self_bidi.insert(sid, handle);
            }
        }
        self.stream_reservations.insert(handle, reservation);
        handle as i32
    }

    /// Client: open an additional WebTransport session (Extended CONNECT) on an
    /// established QUIC connection. Returns the new session_id, or -1 on error.
    pub fn open_wt_session(&mut self, conn_id: u32) -> i64 {
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return -1;
        };
        if self.is_server {
            self.set_last_error("E_UNSUPPORTED_ARGUMENT: open_wt_session is client-only");
            return -1;
        }
        let Some(session) = self.sessions.get(&h) else {
            self.set_last_error("E_SESSION_CLOSED: session missing");
            return -1;
        };
        if !session.established {
            self.set_last_error("E_SESSION_CLOSED: primary session not established");
            return -1;
        }
        let Some(peer) = session.peer_settings.as_ref() else {
            self.set_last_error("E_HANDSHAKE_TIMEOUT: peer SETTINGS not yet received");
            return -1;
        };
        let peer_max = peer.max_sessions_any().max(1);
        if session.active_wt_count() as u64 >= peer_max {
            self.set_last_error("E_LIMIT_EXCEEDED: SETTINGS_WT_MAX_SESSIONS exceeded");
            return -1;
        }
        let authority = session.authority.clone();
        let now = Instant::now();
        let Some(conn) = self.conns.get_mut(&h) else {
            self.set_last_error("E_SESSION_CLOSED: connection missing");
            return -1;
        };
        let Some(bidi) = conn.streams().open(Dir::Bi) else {
            self.set_last_error("E_LIMIT_EXCEEDED: stream capacity unavailable");
            return -1;
        };
        let encoded = self
            .sessions
            .get_mut(&h)
            .and_then(|s| {
                h3::encode_connect_request_with(&mut s.qpack_encoder, &authority, "/").ok()
            })
            .unwrap_or_else(|| h3::EncodedHeaders {
                headers_frame: h3::encode_connect_request(&authority, "/"),
                encoder_stream: Vec::new(),
                ric: 0,
            });
        self.write_encoded_headers(h, bidi, encoded);
        if let Some(s) = self.sessions.get_mut(&h) {
            s.connect_deadline = None;
            s.pending_client_connects.insert(
                bidi,
                PendingClientConnect {
                    rx: Vec::new(),
                    deadline: Some(
                        now + std::time::Duration::from_millis(self.handshake_timeout_ms),
                    ),
                },
            );
        }
        i64::try_from(u64::from(bidi)).unwrap_or(-1)
    }

    /// Close one WebTransport session (§6). An established session is closed by
    /// writing a `WT_CLOSE_SESSION` capsule and FINning the CONNECT stream — the
    /// QUIC connection stays up, so sibling sessions on it keep running. The
    /// capsule is buffered before the FIN and we never issue a CONNECTION_CLOSE
    /// here, so nothing can preempt it on the wire. `closed` settles locally off
    /// the `SessionClosed` event; delivery of the capsule is never awaited.
    pub fn close_wt_session(
        &mut self,
        conn_id: u32,
        session_id: u64,
        code: u32,
        reason: &[u8],
    ) -> bool {
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return false;
        };
        let Some(session) = self.sessions.get(&h) else {
            self.set_last_error("E_SESSION_CLOSED: session missing");
            return false;
        };
        let Some(sid) = session.resolve_closable_session(session_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown WebTransport session id");
            return false;
        };
        let is_primary = session.connect_stream == Some(sid);
        // §3.2: capsules may only be written once the session is established.
        // A CONNECT still awaiting its 2xx is aborted with RESET_STREAM instead.
        let established = if is_primary {
            session.established && !session.connect_closed
        } else {
            session.extra_sessions.contains(&sid)
        };
        if let Some(s) = self.sessions.get_mut(&h) {
            // Nothing may be written on the CONNECT stream after the close capsule.
            s.flow.remove(&sid);
            s.recv_flow.remove(&sid);
        }
        if established {
            let frame = crate::capsule::close_data_frame(code, reason);
            self.write_protocol(h, sid, &frame, true);
            // Forget the stream now so it stops counting toward admission, but
            // leave the STOP_SENDING for when the peer has acknowledged the
            // capsule and FIN (see `connect_stop_after_fin_ack`).
            self.retire_in_stream(h, sid);
            if let Some(s) = self.sessions.get_mut(&h) {
                s.connect_stop_after_fin_ack.insert(sid);
            }
        } else if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.send_stream(sid).reset(VarInt::from_u32(code));
            let _ = conn.recv_stream(sid).stop(VarInt::from_u32(code));
            if let Some(s) = self.sessions.get_mut(&h) {
                s.pending_out.remove(&sid);
            }
            self.retire_in_stream(h, sid);
        }
        if let Some(s) = self.sessions.get_mut(&h) {
            if is_primary {
                s.connect_closed = true;
            } else {
                s.extra_sessions.remove(&sid);
            }
            s.pending_client_connects.remove(&sid);
            s.capsules.remove(&sid);
            s.extra_rx.remove(&sid);
            s.datagrams_dropped.remove(&u64::from(sid));
        }
        self.reset_session_streams(h, session_id);
        self.push_session_closed(conn_id, session_id, code, String::new(), String::new());
        self.refresh_idle_deadline(h);
        true
    }

    /// Tell the peer this session is draining (§6): it should stop starting new
    /// streams and datagrams, but everything in flight keeps running and the
    /// session stays open until it is actually closed. Only meaningful on an
    /// established session (§3.2).
    pub fn drain_wt_session(&mut self, conn_id: u32, session_id: u64) -> bool {
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return false;
        };
        let Some(session) = self.sessions.get(&h) else {
            self.set_last_error("E_SESSION_CLOSED: session missing");
            return false;
        };
        let Some(sid) = session.resolve_closable_session(session_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown WebTransport session id");
            return false;
        };
        let established = if session.connect_stream == Some(sid) {
            session.established && !session.connect_closed
        } else {
            session.extra_sessions.contains(&sid)
        };
        if !established {
            self.set_last_error("E_SESSION_CLOSED: session not established");
            return false;
        }
        if !self.conns.contains_key(&h) {
            self.set_last_error("E_SESSION_CLOSED: connection missing");
            return false;
        }
        let frame = crate::capsule::drain_data_frame();
        self.write_protocol(h, sid, &frame, false);
        true
    }

    /// Reset every WT stream demuxed to a terminated session with
    /// `WT_SESSION_GONE` (§6). The code is written raw: §4.4's application-code
    /// remap covers application-chosen codes, not this fixed protocol one.
    /// No stream event is emitted: the `SessionClosed` that follows tells the
    /// host the streams ended with their session.
    fn reset_session_streams(&mut self, h: ConnectionHandle, session_id: u64) {
        let session_streams: Vec<(u32, StreamId)> = self
            .stream_index
            .iter()
            .filter(|(handle, &(sh, _))| {
                sh == h && self.stream_sessions.get(handle) == Some(&session_id)
            })
            .map(|(handle, &(_, quic_sid))| (*handle, quic_sid))
            .collect();
        let gone = VarInt::from_u32(crate::wt_error::WT_SESSION_GONE);
        for (handle, quic_sid) in session_streams {
            if let Some(conn) = self.conns.get_mut(&h) {
                // A unidirectional stream has one half, owned by whichever side
                // opened it. Reaching for the half that does not exist is an
                // assertion failure inside quinn-proto, not a recoverable error,
                // so ask only for the halves this stream actually has.
                let opened_locally = quic_sid.initiator() == conn.side();
                let bidi = quic_sid.dir() == Dir::Bi;
                if bidi || opened_locally {
                    let _ = conn.send_stream(quic_sid).reset(gone);
                    if let Some(s) = self.sessions.get_mut(&h) {
                        s.pending_out.remove(&quic_sid);
                    }
                }
                if bidi || !opened_locally {
                    let _ = conn.recv_stream(quic_sid).stop(gone);
                }
            }
            if let Some(s) = self.sessions.get_mut(&h) {
                s.self_bidi.remove(&quic_sid);
                s.in_streams.remove(&quic_sid);
            }
            self.paused.remove(&handle);
            self.half_done.remove(&handle);
            self.stream_reservations.remove(&handle);
            self.index_remove(handle);
        }
    }

    /// Write to a WebTransport stream. Returns bytes accepted (possibly 0 when
    /// the flow-control window is closed — retry after a pump), or -1 on error.
    pub fn stream_write(&mut self, stream: u32, data: &[u8]) -> i64 {
        let Some(&(h, sid)) = self.stream_index.get(&stream) else {
            self.set_last_error("E_STREAM_RESET: unknown stream");
            return -1;
        };
        // Queued protocol bytes (stream-type header) must reach the wire
        // before any payload byte; until they do the stream is blocked.
        self.flush_pending(h, sid);
        if self
            .sessions
            .get(&h)
            .is_some_and(|s| s.pending_out.contains_key(&sid))
        {
            self.set_last_error("E_BACKPRESSURE_TIMEOUT: stream write blocked");
            return 0;
        }
        // The peer's data limit covers body bytes only; the stream header was
        // written by `open_stream` and is never counted or held back.
        let flow_key = self.stream_sessions.get(&stream).and_then(|&session_id| {
            self.sessions
                .get(&h)?
                .resolve_wt_session(session_id)
                .filter(|sid| self.sessions[&h].flow.contains_key(sid))
        });
        let allowed = match flow_key {
            Some(key) => self.sessions[&h].flow[&key].writable(data.len()),
            None => data.len(),
        };
        if allowed == 0 && !data.is_empty() {
            self.set_last_error("E_BACKPRESSURE_TIMEOUT: stream write blocked");
            return 0;
        }
        match self.conns.get_mut(&h) {
            Some(c) => match c.send_stream(sid).write(&data[..allowed]) {
                Ok(n) => {
                    if let Some(flow) = flow_key.and_then(|key| {
                        self.sessions.get_mut(&h).and_then(|s| s.flow.get_mut(&key))
                    }) {
                        flow.note_written(n);
                    }
                    n as i64
                }
                Err(quinn_proto::WriteError::Blocked) => {
                    self.set_last_error("E_BACKPRESSURE_TIMEOUT: stream write blocked");
                    0
                }
                Err(_) => {
                    self.set_last_error("E_STREAM_RESET: stream write failed");
                    -1
                }
            },
            None => {
                self.set_last_error("E_SESSION_CLOSED: connection missing");
                -1
            }
        }
    }

    pub fn stream_finish(&mut self, stream: u32) {
        if let Some(&(h, sid)) = self.stream_index.get(&stream) {
            self.finish_protocol(h, sid);
            self.mark_stream_half_done(stream, HALF_SEND);
        }
    }

    pub fn stream_reset(&mut self, stream: u32, code: u32) {
        if let Some(&(h, sid)) = self.stream_index.get(&stream) {
            if let Some(c) = self.conns.get_mut(&h) {
                let _ = c.send_stream(sid).reset(remap_wt_app_error(code));
            }
            if let Some(s) = self.sessions.get_mut(&h) {
                s.pending_out.remove(&sid);
            }
            self.mark_stream_half_done(stream, HALF_SEND);
        }
    }

    /// STOP_SENDING on the recv half: tell the peer to stop sending on this
    /// stream (the WebTransport equivalent of cancelling a ReadableStream).
    pub fn stream_stop(&mut self, stream: u32, code: u32) {
        if let Some(&(h, sid)) = self.stream_index.get(&stream) {
            if let Some(c) = self.conns.get_mut(&h) {
                let _ = c.recv_stream(sid).stop(remap_wt_app_error(code));
            }
            // The receive half is over: drop its read-side entry so the stream
            // is not read again (which would complete it a second time).
            if let Some(s) = self.sessions.get_mut(&h) {
                if s.in_streams
                    .get(&sid)
                    .is_some_and(|st| st.handle == Some(stream))
                {
                    s.in_streams.remove(&sid);
                }
                if s.self_bidi.get(&sid) == Some(&stream) {
                    s.self_bidi.remove(&sid);
                }
            }
            self.paused.remove(&stream);
            self.mark_stream_half_done(stream, HALF_RECV);
        }
    }

    /// Drain outbound QUIC datagrams for all connections into `out`, each paired
    /// with the destination address quinn-proto chose for the packet.
    pub fn poll_transmits(&mut self, now: Instant, out: &mut Vec<(Vec<u8>, SocketAddr)>) {
        self.note_now(now);
        // While NST flush is pending, drive connections so crypto tickets are
        // emitted even when the UDP loop is quiet after SessionEstablished.
        if self.enable_0rtt && !self.nst_flush_remaining.is_empty() {
            let flush_handles: Vec<ConnectionHandle> =
                self.nst_flush_remaining.keys().copied().collect();
            for h in flush_handles {
                if !self.conns.contains_key(&h) {
                    self.nst_flush_remaining.remove(&h);
                    continue;
                }
                self.drive(h, now);
                if let Some(left) = self.nst_flush_remaining.get_mut(&h) {
                    *left = left.saturating_sub(1);
                    if *left == 0 {
                        self.nst_flush_remaining.remove(&h);
                    }
                }
            }
        }
        // Reap before collecting `endpoint_tx`: the reaper flushes each closed
        // connection's CONNECTION_CLOSE into it.
        self.reap_locally_closed(now);
        out.append(&mut self.endpoint_tx);
        let handles: Vec<ConnectionHandle> = self.conns.keys().copied().collect();
        for h in handles {
            // A stream finished or stopped by a public call returned its credit
            // since the last `drive`; send the grant with this flight.
            self.emit_flow_grants(h);
            if let Some(conn) = self.conns.get_mut(&h) {
                drain_conn_transmits(conn, now, out);
            }
        }
    }

    /// Milliseconds until the soonest connection timer, or -1 if none.
    pub fn next_timeout_ms(&mut self) -> f64 {
        let now = Instant::now();
        let mut soonest: Option<Instant> = None;
        for conn in self.conns.values_mut().chain(self.closing.values_mut()) {
            if let Some(t) = conn.poll_timeout() {
                soonest = sooner_deadline(soonest, t);
            }
        }
        // Pending CONNECT / post-accept handshake deadlines (unestablished).
        for s in self.sessions.values() {
            if should_track_connect_deadline(s.established, s.connect_closed)
                || session_less_after_handshake(s.established, s.active_wt_count())
            {
                if let Some(t) = s.connect_deadline {
                    soonest = sooner_deadline(soonest, t);
                }
            }
            for pending in s.pending_client_connects.values() {
                if let Some(t) = pending.deadline {
                    soonest = sooner_deadline(soonest, t);
                }
            }
        }
        next_timeout_value(now, soonest)
    }

    pub fn handle_timeout(&mut self, now: Instant) {
        self.note_now(now);
        let closing: Vec<ConnectionHandle> = self.closing.keys().copied().collect();
        for h in closing {
            if let Some(c) = self.closing.get_mut(&h) {
                if c.poll_timeout().is_some_and(|t| t <= now) {
                    c.handle_timeout(now);
                }
            }
            self.service_closing(h, now);
        }
        let handles: Vec<ConnectionHandle> = self.conns.keys().copied().collect();
        for h in &handles {
            let fire = self
                .conns
                .get_mut(h)
                .and_then(|c| c.poll_timeout())
                .map(|t| t <= now)
                .unwrap_or(false);
            if fire {
                if let Some(c) = self.conns.get_mut(h) {
                    c.handle_timeout(now);
                }
            }
        }
        // Fail any session whose post-accept / client CONNECT deadline passed
        // unanswered (releases handshake+session reservations).
        let expired: Vec<ConnectionHandle> = self
            .sessions
            .iter()
            .filter(|(_, s)| {
                connect_deadline_expired(s.established, s.connect_closed, s.connect_deadline, now)
            })
            .map(|(h, _)| *h)
            .collect();
        for h in expired {
            self.set_last_error("E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out");
            self.fail_session_before_establish(
                h,
                "E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out".into(),
            );
        }
        // A connection whose last session ended a grace period ago has no
        // reason left to exist. Close it quietly (code 0, no error): going idle
        // is not a failure, unlike the handshake deadline above.
        let idle: Vec<ConnectionHandle> = self
            .sessions
            .iter()
            .filter(|(h, s)| {
                !self.locally_closed.contains(h)
                    && idle_deadline_expired(
                        s.established,
                        s.active_wt_count(),
                        s.connect_deadline,
                        now,
                    )
            })
            .map(|(h, _)| *h)
            .collect();
        for h in idle {
            self.close_conn_local(h, 0, b"no active WebTransport session", String::new());
        }
        // Fail secondary client CONNECTs whose deadlines elapsed (session-only).
        let mut expired_pending: Vec<(ConnectionHandle, u32, u64)> = Vec::new();
        for (&h, s) in &self.sessions {
            let Some(&conn_id) = self.handle_to_id.get(&h) else {
                continue;
            };
            for (sid, pending) in &s.pending_client_connects {
                if pending.deadline.is_some_and(|d| d <= now) {
                    expired_pending.push((h, conn_id, u64::from(*sid)));
                }
            }
        }
        for (h, conn_id, session_id) in expired_pending {
            self.set_last_error("E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out");
            let Some(sid) = self
                .sessions
                .get(&h)
                .and_then(|s| s.resolve_closable_session(session_id))
            else {
                continue;
            };
            if let Some(conn) = self.conns.get_mut(&h) {
                let _ = conn.send_stream(sid).reset(VarInt::from_u32(0));
                let _ = conn.recv_stream(sid).stop(VarInt::from_u32(0));
            }
            if let Some(s) = self.sessions.get_mut(&h) {
                s.pending_client_connects.remove(&sid);
                s.extra_sessions.remove(&sid);
            }
            self.push_session_closed(
                conn_id,
                session_id,
                0,
                String::new(),
                "E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out".into(),
            );
        }
        self.drive_all(now);
        self.reap_locally_closed(now);
    }

    pub fn poll_event(&mut self) -> Option<WtEvent> {
        let event = self.events.pop_front()?;
        let reservation = self.event_reservations.pop_front().flatten();
        drop(reservation);
        self.resume_waiting_after_capacity_change();
        self.reap_locally_closed(self.last_now);
        Some(event)
    }

    pub fn poll_event_encoded(&mut self) -> Option<Vec<u8>> {
        loop {
            let event = self.events.pop_front()?;
            let token = match self.event_reservations.pop_front().flatten() {
                Some(reservation) => match self.governor.transfer_to_host(reservation) {
                    Ok(token) => Some(token),
                    Err(error) => {
                        // The payload can no longer reach the host (host-token
                        // space exhausted), so silently dropping it would
                        // desync the stream/datagram flow. Fail closed: tear
                        // down the affected connection so the loss surfaces as
                        // a Closed event instead of quiet data corruption.
                        self.set_last_error(error.clone());
                        let conn = event.conn();
                        if self.id_to_handle.contains_key(&conn) {
                            self.close_conn_with_detail(
                                conn,
                                H3_INTERNAL_ERROR,
                                b"host reservation token space exhausted",
                                error,
                                Instant::now(),
                            );
                        } else {
                            // Connection state is already gone; still surface
                            // the dropped payload rather than staying silent.
                            self.push_event(WtEvent::ConnectionClosed {
                                conn,
                                code: H3_INTERNAL_ERROR,
                                detail: error,
                            });
                        }
                        self.resume_waiting_after_capacity_change();
                        self.reap_locally_closed(self.last_now);
                        continue;
                    }
                },
                None => None,
            };
            self.resume_waiting_after_capacity_change();
            self.reap_locally_closed(self.last_now);
            return Some(event.encode_with_host_token(token));
        }
    }
}

/// Parse a JSON array of `{serverName, certPem, keyPem}` into certified keys,
/// keyed by the normalized server name; two entries that normalize to the same
/// name are refused.
/// A missing field is `Ok(vec![])`; a malformed entry is an `E_INVALID_ARGUMENT`
/// string and unusable certificate/key material is `E_TLS`, so the caller can
/// bail before mutating the live resolver.
fn parse_sni_entries(
    value: Option<&serde_json::Value>,
) -> Result<Vec<(String, std::sync::Arc<rustls::sign::CertifiedKey>)>, String> {
    let entries = match value {
        None | Some(serde_json::Value::Null) => return Ok(Vec::new()),
        Some(serde_json::Value::Array(entries)) => entries,
        Some(_) => return Err("E_INVALID_ARGUMENT: sni entries must be an array".into()),
    };
    if entries.len() > crate::server_tls::MAX_SNI_ENTRIES {
        return Err(format!(
            "E_LIMIT_EXCEEDED: sni map exceeds the {} entry cap",
            crate::server_tls::MAX_SNI_ENTRIES
        ));
    }
    let mut mapped = Vec::with_capacity(entries.len());
    let mut batch = crate::server_tls::SniNameBatch::new();
    for entry in entries {
        let name = entry
            .get("serverName")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "E_INVALID_ARGUMENT: sni.serverName missing".to_string())?;
        // Name first (bad name, then duplicate), then material, as native does.
        let normalized = batch.admit(name)?;
        let cert = entry
            .get("certPem")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "E_INVALID_ARGUMENT: sni.certPem missing".to_string())?;
        let key = entry
            .get("keyPem")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "E_INVALID_ARGUMENT: sni.keyPem missing".to_string())?;
        let ck = crate::server_tls::certified_key_from_pem(cert, key)?;
        mapped.push((normalized, ck));
    }
    Ok(mapped)
}

/// Read all currently-available ordered bytes from a recv stream into `out`.
/// Returns true when the stream has finished (FIN received).
/// Drain all packets a single connection wants to send into `out`, each paired
/// with the destination address quinn chose. Shared by the normal pump path
/// and the connection-close flush so their behavior can't diverge.
fn drain_conn_transmits(conn: &mut Connection, now: Instant, out: &mut Vec<(Vec<u8>, SocketAddr)>) {
    let mtu = conn.current_mtu() as usize;
    // One scratch buffer for the whole drain. quinn-proto writes each packet
    // from offset 0, so it must be empty at every poll_transmit call.
    let mut scratch = Vec::with_capacity(mtu);
    loop {
        scratch.clear();
        match conn.poll_transmit(now, 1, &mut scratch) {
            // Sized to the packet rather than the MTU: most transmits (ACKs,
            // probes) are a fraction of it.
            Some(t) => out.push((scratch.as_slice().to_vec(), t.destination)),
            None => break,
        }
    }
}

/// Decode an HTTP/3 frame header at the front of `buf`, returning
/// `(header_len, total_len, frame_type)` once the WHOLE frame is present,
/// else None (incomplete). Does not consume `buf`.
fn decode_frame_header(buf: &[u8]) -> FrameHdr {
    let Some((ftype, n1)) = crate::varint::decode(buf) else {
        return FrameHdr::Incomplete;
    };
    let Some((flen, n2)) = crate::varint::decode(&buf[n1..]) else {
        return FrameHdr::Incomplete;
    };
    if flen > MAX_H3_FRAME_SIZE {
        return FrameHdr::TooLarge;
    }
    let header = n1 + n2;
    // Safe cast: flen <= MAX_H3_FRAME_SIZE, far below usize::MAX even on wasm32.
    let total = header + flen as usize;
    if buf.len() < total {
        return FrameHdr::Incomplete;
    }
    FrameHdr::Ready {
        header,
        total,
        ftype,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadOutcome {
    /// Stream still open; more data may follow.
    Open,
    /// FIN reached and all data drained.
    Finished,
    /// Peer reset its send half with this error code.
    Reset(u64),
}

fn read_stream(
    conn: Option<&mut Connection>,
    id: StreamId,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> ReadOutcome {
    let Some(conn) = conn else {
        return ReadOutcome::Open;
    };
    let mut rs = conn.recv_stream(id);
    let mut chunks = match rs.read(true) {
        Ok(c) => c,
        // Already fully consumed and retired by quinn.
        Err(quinn_proto::ReadableError::ClosedStream) => return ReadOutcome::Finished,
        Err(_) => return ReadOutcome::Open,
    };
    let mut outcome = ReadOutcome::Open;
    // Queue capacity governs payload bytes, not terminal stream state. Probe
    // with a zero-length read when the byte budget is full: quinn reports FIN
    // or RESET without consuming buffered payload, while a pending data chunk
    // yields an empty chunk and remains under transport flow control.
    if max_bytes == 0 {
        outcome = match chunks.next(0) {
            Ok(None) => ReadOutcome::Finished,
            Err(quinn_proto::ReadError::Reset(code)) => ReadOutcome::Reset(code.into_inner()),
            Ok(Some(_)) | Err(_) => ReadOutcome::Open,
        };
        let _ = chunks.finalize();
        return outcome;
    }
    while out.len() < max_bytes {
        let remaining = max_bytes - out.len();
        match chunks.next(remaining) {
            Ok(Some(chunk)) => {
                if !chunk_carries_payload(chunk.bytes.len()) {
                    break;
                }
                out.extend_from_slice(&chunk.bytes);
            }
            Ok(None) => {
                outcome = ReadOutcome::Finished;
                break;
            }
            Err(quinn_proto::ReadError::Reset(code)) => {
                outcome = ReadOutcome::Reset(code.into_inner());
                break;
            }
            Err(_) => break,
        }
    }
    let _ = chunks.finalize();
    outcome
}

#[cfg(test)]
#[path = "endpoint_tests.rs"]
mod tests;

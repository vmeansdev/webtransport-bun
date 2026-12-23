//! Sans-IO WebTransport endpoint: quinn-proto QUIC + a minimal H3/WT session
//! layer. JS owns UDP, timers, and event pumping; this type is pure protocol.

mod build;
mod build_transport;
mod classify;
mod close;
mod closing;
mod connect_client;
mod connect_pending;
mod connect_server;
mod constructors_client;
mod constructors_server;
mod datagrams;
mod drive;
mod events;
mod frame_buf;
mod in_stream;
mod ingress;
mod inspection;
mod predicates;
mod primary;
mod protocol_io;
mod qpack;
mod session_capsules;
mod session_ops;
mod state;
mod stream_dispatch;
mod stream_dispatch_wt;
mod stream_flow;
mod stream_io;
mod stream_read;
mod stream_read_one;
mod ticket_0rtt;
mod tls_update;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use bytes::{Bytes, BytesMut};
use quinn_proto::{
    ClientConfig, Connection, ConnectionHandle, DatagramEvent, Dir, Endpoint, EndpointConfig,
    EndpointEvent, Event as QuicEvent, IdleTimeout, SendDatagramError, ServerConfig, Side,
    StreamEvent, StreamId, VarInt,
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
    InMemoryTicketStore, configure_client_early_data, configure_server_early_data,
};

#[cfg(test)]
pub(crate) use ticket_0rtt::shared_0rtt_client_ticket_count;
pub(crate) use ticket_0rtt::tls_server_name_from_authority;

pub use build::EndpointOptions;
use build::Role;
use build_transport::*;
use classify::*;
use events::{drain_conn_transmits, owned_into};
use frame_buf::FrameBuf;
use in_stream::*;
use predicates::*;
use primary::*;
use state::*;
use stream_read::read_stream;
pub use ticket_0rtt::ZeroRttMode;
use ticket_0rtt::{parse_sni_entries, shared_0rtt_accept_any_client_crypto, ticket_store_for_0rtt};

/// `send_datagram` refused a payload because the queued-byte budget cannot fit
/// it right now. The host parks a server send on it and fails a client send.
pub(crate) const DATAGRAM_BUDGET_FULL: &str = "E_WOULD_BLOCK: datagram byte budget full";

pub struct WtEndpoint {
    pub(super) inner: Endpoint,
    pub(super) is_server: bool,
    pub(super) peer_addr: SocketAddr,
    pub(super) conns: HashMap<ConnectionHandle, Connection>,
    /// Connections already torn down that quinn still holds in its closing or
    /// draining period (RFC 9000 §10.2). Nothing else of theirs is kept; they
    /// stay only so a packet the peer sent before it saw our close is answered
    /// with the close again rather than a stateless reset, which a peer that
    /// processes both before reporting reads as "connection reset" instead of
    /// the close code. Retired when quinn reports them drained (three PTOs, or
    /// at most 1 s once an established peer has closed too), or at once, oldest first, past `maxSessions + maxHandshakesInFlight`
    /// of them (every connection the endpoint could hold open at once), so a
    /// burst of closes cannot keep more than that for three PTOs.
    pub(super) closing: HashMap<ConnectionHandle, Connection>,
    /// When each `closing` entry started closing, as a sequence number: the
    /// lowest is the one retired early.
    pub(super) closing_seq: HashMap<ConnectionHandle, u64>,
    pub(super) next_closing_seq: u64,
    sessions: HashMap<ConnectionHandle, Session>,
    pub(super) handle_to_id: HashMap<ConnectionHandle, u32>,
    pub(super) id_to_handle: HashMap<u32, ConnectionHandle>,
    pub(super) next_id: u32,
    /// WT stream handle -> (connection, quinn stream id).
    pub(super) stream_index: HashMap<u32, (ConnectionHandle, StreamId)>,
    /// Reverse of `stream_index`: (connection, quinn stream id) -> handle, so
    /// resolving a StreamId to its WT handle is O(1) (kept in sync via
    /// `index_insert`/`index_remove`).
    pub(super) rev_index: HashMap<(ConnectionHandle, StreamId), u32>,
    /// WT stream handle -> session_id (for session-scoped teardown).
    pub(super) stream_sessions: HashMap<u32, u64>,
    /// Connections the engine closed itself (`close_conn_protocol_error`,
    /// `fail_session_before_establish`). quinn never reports those back as
    /// `ConnectionLost::LocallyClosed`, so `reap_locally_closed` retires them
    /// at the end of the next public call. Membership is also what keeps
    /// `ConnectionClosed` from being emitted twice.
    pub(super) locally_closed: HashSet<ConnectionHandle>,
    /// Latest caller-supplied time, for engine-initiated closes that have no
    /// `now` of their own.
    pub(super) last_now: Instant,
    /// Per-connection `drive` calls, so tests can assert which connections a
    /// packet or timer touched.
    #[cfg(test)]
    pub(super) drive_counts: HashMap<ConnectionHandle, u64>,
    /// Capacity waiters popped and re-driven, so tests can assert how often
    /// a capacity change visits a parked connection.
    #[cfg(test)]
    pub(super) capacity_waiter_visits: u64,
    /// WT stream handles the consumer paused: their recv data stays in quinn's
    /// buffer (exerting QUIC flow control on the sender) until resumed.
    pub(super) paused: HashSet<u32>,
    /// Per-handle completion bits (HALF_RECV/HALF_SEND). A stream's index
    /// entry is released only when BOTH halves are done, so bidi streams do
    /// not leak and uni streams release as soon as their single half ends.
    pub(super) half_done: HashMap<u32, u8>,
    pub(super) next_stream: u32,
    pub(super) events: VecDeque<WtEvent>,
    pub(super) event_reservations: VecDeque<Option<Reservation>>,
    /// The QUIC config new connections are built from, kept so its transport
    /// can be rebuilt when `wt_max_sessions` changes.
    pub(super) quic_config: QuicConfig,
    /// What the QUIC transport is built from.
    transport_settings: TransportSettings,
    pub(super) endpoint_tx: Vec<(Vec<u8>, SocketAddr)>,
    /// Scratch for quinn's stateless responses (retry / version negotiation).
    /// Reused across `recv` calls; cleared on entry, never read before use.
    pub(super) stateless_resp: Vec<u8>,
    /// Scratch every connection's transmits are polled into, kept so a poll
    /// that sends nothing allocates nothing.
    pub(super) transmit_scratch: Vec<u8>,
    pub(super) governor: Governor,
    pub(super) rate_limiter: PeerRateLimiter,
    pub(super) handshake_reservations: HashMap<ConnectionHandle, Reservation>,
    pub(super) session_reservations: HashMap<ConnectionHandle, Reservation>,
    pub(super) stream_reservations: HashMap<u32, Reservation>,
    capacity_waiters: CapacityWaitQueue,
    pub(super) handshake_timeout_ms: u64,
    pub(super) idle_timeout_ms: u64,
    /// SETTINGS_WT_MAX_SESSIONS advertised and enforced per QUIC connection.
    /// Default is ≥ 2 for multi-session proof; clamped to
    /// `1..=WT_MAX_SESSIONS_HARD_CAP`. Independent of governor `maxSessions`
    /// (global concurrent admission).
    pub(super) wt_max_sessions: u64,
    /// Test-only: extra (id, value) pairs appended to our SETTINGS.
    #[cfg(test)]
    pub(super) test_extra_settings: Vec<(u64, u64)>,
    /// Opt-in QUIC TLS 1.3 early data (0-RTT). When true, client/server rustls
    /// configs accept/offer early data with an [`InMemoryTicketStore`].
    pub(super) enable_0rtt: bool,
    /// Hot-path ticket store when `enable_0rtt` (shared or per-endpoint).
    /// Retained so JS can dump/hydrate opaque client tickets across endpoints.
    pub(super) ticket_store: Option<Arc<InMemoryTicketStore>>,
    /// Remaining local drive rounds after Connected so NewSessionTicket can
    /// be emitted/consumed (mirrors the unit-harness 64-iteration flush).
    pub(super) nst_flush_remaining: HashMap<ConnectionHandle, u8>,
    /// Cumulative SessionClosed events (extra-session or timed-out CONNECT).
    pub(super) session_closed_count: u64,
    /// Local QPACK SETTINGS (advertised + decoder bound). Default disabled (0).
    pub(super) qpack_settings: h3::QpackLocalSettings,
    pub(super) last_error: Option<Cow<'static, str>>,
    /// Live TLS resolver when the server was built with rotatable certs.
    pub(super) tls_resolver: Option<crate::server_tls::LiveServerCertResolver>,
}

/// A server endpoint's QUIC config or a client endpoint's: an endpoint is
/// exactly one of the two.
pub(super) enum QuicConfig {
    Server(ServerConfig),
    Client(ClientConfig),
}

impl WtEndpoint {
    pub(super) fn datagram_event_charge(data: &[u8]) -> usize {
        data.len().max(1)
    }

    pub(super) fn stream_event_charge(data: &[u8], fin: bool) -> usize {
        if data.is_empty() && fin {
            0
        } else {
            data.len().max(1)
        }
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
        let transport = self.transport_settings.build(self.wt_max_sessions);
        match &mut self.quic_config {
            QuicConfig::Server(server_config) => {
                server_config.transport = transport;
                self.inner
                    .set_server_config(Some(Arc::new(server_config.clone())));
            }
            QuicConfig::Client(client_config) => {
                client_config.transport_config(transport);
            }
        }
    }

    pub fn wt_max_sessions(&self) -> u64 {
        self.wt_max_sessions
    }

    /// Whether this endpoint was built with `enable0Rtt` / early data enabled.
    pub fn enable_0rtt(&self) -> bool {
        self.enable_0rtt
    }

    pub fn qpack_settings(&self) -> h3::QpackLocalSettings {
        self.qpack_settings
    }

    /// Configure local QPACK SETTINGS before the peer handshake completes.
    /// Non-zero capacity is only safe once decoder-stream ACK emit is wired
    /// (always true on this build).
    pub fn set_qpack_settings(&mut self, settings: h3::QpackLocalSettings) {
        self.qpack_settings = settings;
    }

    pub fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }
}

#[cfg(test)]
#[path = "endpoint_tests.rs"]
mod tests;

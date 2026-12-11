//! The endpoint's QUIC transport config, derived from its limits as native
//! derives its own.

use super::*;

/// Native's per-session stream ceiling and the headroom it adds to the QUIC
/// stream limit for HTTP/3's own streams (`crates/native/src/limits.rs`).
const QUIC_STREAMS_PER_SESSION_CEILING: u64 = 65_536;
const QUIC_STREAM_HEADROOM: u64 = 16;

/// Concurrent peer streams of one type QUIC lets a connection open: what
/// native allows its one session (the cap plus headroom) for each session the
/// connection may carry, at most native's per-connection ceiling. Never below
/// what the per-session caps admit, so those caps, not QUIC, refuse streams.
pub(super) fn quic_stream_concurrency(per_session_cap: usize, max_sessions: u64) -> VarInt {
    let per_session =
        (per_session_cap as u64).min(QUIC_STREAMS_PER_SESSION_CEILING) + QUIC_STREAM_HEADROOM;
    let total = per_session
        .saturating_mul(max_sessions)
        .min(QUIC_STREAMS_PER_SESSION_CEILING + QUIC_STREAM_HEADROOM);
    VarInt::from_u64(total).unwrap_or(VarInt::MAX)
}

pub(super) const QUIC_VARINT_MAX: u64 = (1 << 62) - 1;

/// Inbound datagrams quinn holds for a connection while the server is not
/// pulling (its session budget is full), dropping the oldest past it: native's
/// cap (`H1B_DATAGRAM_RECEIVE_BUFFER_BYTES`), not quinn's 1.25 MB default.
pub(super) const DATAGRAM_RECEIVE_BUFFER_BYTES: usize = 256 * 1024;

/// Smallest QUIC stream window: HTTP/3's own streams (the CONNECT request,
/// SETTINGS, QPACK) share the windows with stream data and must always fit,
/// or a tiny byte budget would stall the handshake.
pub(super) const MIN_QUIC_STREAM_WINDOW: u64 = 16 * 1024;

pub(super) fn quic_stream_window(limits: &WasmLimits) -> u64 {
    (limits.max_queued_bytes_per_stream as u64)
        .max(limits.max_datagram_size as u64)
        .clamp(MIN_QUIC_STREAM_WINDOW, QUIC_VARINT_MAX)
}

/// The inputs of the endpoint's QUIC transport config.
#[derive(Clone, Copy)]
pub(super) struct TransportSettings {
    pub(super) idle_timeout: IdleTimeout,
    /// `None` on a server, as native: a server that pinged would keep every
    /// quiet client open and its `idleTimeoutMs` would never fire.
    pub(super) keep_alive_ms: Option<u64>,
    pub(super) congestion_control: CongestionControlMode,
    pub(super) streams_bidi: usize,
    pub(super) streams_uni: usize,
    /// QUIC window of one stream, as native derives it: the per-stream byte
    /// budget, never below one datagram or [`MIN_QUIC_STREAM_WINDOW`].
    pub(super) stream_window: u64,
    /// Native's connection windows for its one session: the per-session byte
    /// budget, never below one stream window.
    pub(super) session_window: u64,
}

impl TransportSettings {
    // Without an idle timeout a dead peer is NEVER detected and readers hang
    // forever. A client's keep-alives stop its own healthy-but-quiet session
    // from idling out; a server sends none, so its idle timeout ends a quiet
    // session the client pings more slowly than that. Timeouts surface through
    // `next_timeout_ms`, which the JS driver already schedules.
    pub(super) fn build(&self, max_sessions: u64) -> Arc<quinn_proto::TransportConfig> {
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
        tc.datagram_receive_buffer_size(Some(DATAGRAM_RECEIVE_BUFFER_BYTES));
        self.congestion_control.apply(&mut tc);
        Arc::new(tc)
    }
}

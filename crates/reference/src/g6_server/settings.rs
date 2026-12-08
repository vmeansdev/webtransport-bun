use wtransport::config::QuicTransportConfig;
use wtransport::quinn::VarInt;

pub(super) const DEFAULT_PORT: u16 = 4433;
pub(super) const DEFAULT_DURATION_SECS: u64 = 120;
pub(super) const DEFAULT_IDLE_SECS: u64 = 30;
pub(super) const DEFAULT_DRAIN_MS: u64 = 1_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct LimitSettings {
    pub(super) max_sessions: usize,
    pub(super) max_handshakes_in_flight: usize,
    pub(super) max_streams_per_session_bidi: u64,
    pub(super) max_streams_per_session_uni: u64,
    pub(super) max_streams_global: u64,
    pub(super) max_datagram_size: usize,
    pub(super) max_queued_bytes_per_session: usize,
    pub(super) max_queued_bytes_per_stream: usize,
    pub(super) idle_timeout_ms: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RateLimitSettings {
    pub(super) handshakes_per_sec: u64,
    pub(super) handshakes_burst: u64,
    pub(super) handshakes_burst_per_prefix: u64,
    pub(super) streams_per_sec: u64,
    pub(super) streams_burst: u64,
    pub(super) datagrams_per_sec: u64,
    pub(super) datagrams_burst: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ServerSettings {
    pub(super) limits: LimitSettings,
    pub(super) rate_limits: RateLimitSettings,
}

impl ServerSettings {
    pub(super) fn for_sessions(sessions: usize) -> Self {
        let top_sessions = usize::max(64, sessions + 8);
        Self {
            limits: LimitSettings {
                max_sessions: top_sessions * 2,
                max_handshakes_in_flight: top_sessions * 2,
                max_streams_per_session_bidi: 200,
                max_streams_per_session_uni: 200,
                max_streams_global: 50_000,
                max_datagram_size: 1_214,
                max_queued_bytes_per_session: 2 * 1024 * 1024,
                max_queued_bytes_per_stream: 256 * 1024,
                idle_timeout_ms: 300_000,
            },
            rate_limits: RateLimitSettings {
                handshakes_per_sec: (top_sessions * 2) as u64,
                handshakes_burst: (top_sessions * 2) as u64,
                handshakes_burst_per_prefix: (top_sessions * 2) as u64,
                streams_per_sec: 1_000,
                streams_burst: 2_000,
                datagrams_per_sec: u64::max((sessions as u64) * 64, 200_000),
                datagrams_burst: u64::max((sessions as u64) * 128, 400_000),
            },
        }
    }
}

pub(super) fn apply_transport_settings(
    settings: ServerSettings,
) -> Result<QuicTransportConfig, Box<dyn std::error::Error>> {
    let mut transport = QuicTransportConfig::default();
    transport.max_concurrent_bidi_streams(VarInt::from_u32(u32::try_from(
        settings.limits.max_streams_per_session_bidi,
    )?));
    transport.max_concurrent_uni_streams(VarInt::from_u32(u32::try_from(
        settings.limits.max_streams_per_session_uni,
    )?));
    transport.stream_receive_window(VarInt::from_u32(u32::try_from(
        settings.limits.max_queued_bytes_per_stream,
    )?));
    transport.receive_window(VarInt::from_u32(u32::try_from(
        settings.limits.max_queued_bytes_per_session,
    )?));
    transport.send_window(settings.limits.max_queued_bytes_per_session as u64);
    transport.datagram_receive_buffer_size(Some(settings.limits.max_queued_bytes_per_session));
    transport.datagram_send_buffer_size(settings.limits.max_queued_bytes_per_session);
    transport.initial_mtu(u16::try_from(settings.limits.max_datagram_size)?);
    transport.min_mtu(u16::try_from(settings.limits.max_datagram_size)?);
    Ok(transport)
}

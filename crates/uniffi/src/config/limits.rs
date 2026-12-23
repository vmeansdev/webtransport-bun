//! Limits of clients and servers.

use crate::error::{Result, WebTransportError};
use webtransport_core::{limits, rate_limit};

macro_rules! limits {
    ($(#[$doc:meta])* $name:ident { $($(#[$field_doc:meta])* $field:ident: $type:ty,)* }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Default, uniffi::Record)]
        pub struct $name {
            $($(#[$field_doc])* #[uniffi(default = None)] pub $field: Option<$type>,)*
        }
    };
}

limits! {
    /// A value out of range is refused with a message that says which one.
    Limits {
        max_sessions: u64,
        max_handshakes_in_flight: u64,
        max_streams_per_session_bidi: u64,
        max_streams_per_session_uni: u64,
        max_streams_global: u64,
        max_datagram_size: u64,
        max_queued_bytes_global: u64,
        max_queued_bytes_per_session: u64,
        max_queued_bytes_per_stream: u64,
        /// QUIC flow-control windows; the default derives them from the
        /// budgets.
        stream_receive_window: u64,
        receive_window: u64,
        send_window: u64,
        backpressure_timeout_ms: u64,
        handshake_timeout_ms: u64,
        idle_timeout_ms: u64,
        /// 0 sends no pings, which is what a server does unless told
        /// otherwise.
        keep_alive_interval_ms: u64,
    }
}

limits! {
    /// Rate limits of a server, per client address.
    RateLimits {
        handshakes_burst_per_ip: u64,
        handshakes_burst_per_prefix: u64,
        handshakes_per_sec: f64,
        handshakes_burst: f64,
        streams_per_sec: f64,
        streams_burst: f64,
        datagrams_per_sec: f64,
        datagrams_burst: f64,
    }
}

impl Limits {
    pub(super) fn into_core(self) -> Result<limits::Limits> {
        let default = limits::Limits::default();
        let size = self.max_datagram_size.map(usize::try_from).transpose();
        let size =
            size.map_err(|_| WebTransportError::invalid("limits.maxDatagramSize is too large"))?;
        macro_rules! or_default {
            ($($field:ident)*) => {
                limits::Limits {
                    $($field: self.$field.unwrap_or(default.$field),)*
                    max_datagram_size: size.unwrap_or(default.max_datagram_size),
                    stream_receive_window: self.stream_receive_window,
                    receive_window: self.receive_window,
                    send_window: self.send_window,
                    keep_alive_interval_ms: self.keep_alive_interval_ms,
                }
            };
        }
        Ok(or_default! {
            max_sessions max_handshakes_in_flight max_streams_per_session_bidi
            max_streams_per_session_uni max_streams_global max_queued_bytes_global
            max_queued_bytes_per_session max_queued_bytes_per_stream backpressure_timeout_ms
            handshake_timeout_ms idle_timeout_ms
        })
    }
}

impl From<RateLimits> for rate_limit::RateLimits {
    fn from(from: RateLimits) -> Self {
        let default = Self::default();
        macro_rules! or_default {
            ($($field:ident)*) => {
                Self { $($field: from.$field.unwrap_or(default.$field),)* }
            };
        }
        or_default! {
            handshakes_burst_per_ip handshakes_burst_per_prefix handshakes_per_sec
            handshakes_burst streams_per_sec streams_burst datagrams_per_sec datagrams_burst
        }
    }
}

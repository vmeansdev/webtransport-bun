//! The config structs. Each starts with its size, and an `_init` function
//! fills in the defaults. Memory they point to is read during the call only.

mod client;
mod engine;
mod server;
mod tls;
mod trust;

pub use client::*;
pub use engine::*;
pub use server::*;
pub use tls::*;
pub use trust::*;

use crate::fault::{Fault, init};
use crate::raw::{self, Out, export};
use webtransport_core::client::CongestionControlMode;
use webtransport_core::limits::Limits;
use webtransport_core::rate_limit::RateLimits;

/// UTF-8 text without a closing zero. `data` may be null if `len` is 0.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_str {
    pub data: *const u8,
    pub len: usize,
}

impl wt_str {
    pub(crate) const EMPTY: Self = Self {
        data: std::ptr::null(),
        len: 0,
    };

    /// # Safety
    /// The pointer and length are what the header says they are.
    pub(crate) unsafe fn text(&self) -> Result<String, Fault> {
        // SAFETY: the same contract.
        unsafe { raw::text(self.data, self.len) }.map(str::to_owned)
    }

    /// `None` for an empty string.
    ///
    /// # Safety
    /// As [`Self::text`].
    pub(crate) unsafe fn some(&self) -> Result<Option<String>, Fault> {
        // SAFETY: the same contract.
        let text = unsafe { self.text() }?;
        Ok(Some(text).filter(|text| !text.is_empty()))
    }
}

/// Leaves a field of `wt_limits`, or a count of `wt_rate_limits`, at the
/// library's default. A negative rate does the same.
pub const WT_DEFAULT: u64 = u64::MAX;

pub const WT_CONGESTION_DEFAULT: u32 = 0;
pub const WT_CONGESTION_THROUGHPUT: u32 = 1;
pub const WT_CONGESTION_LOW_LATENCY: u32 = 2;

pub(crate) fn congestion(value: u32) -> Result<CongestionControlMode, Fault> {
    match value {
        WT_CONGESTION_DEFAULT => Ok(CongestionControlMode::Default),
        WT_CONGESTION_THROUGHPUT => Ok(CongestionControlMode::Throughput),
        WT_CONGESTION_LOW_LATENCY => Ok(CongestionControlMode::LowLatency),
        _ => Err(Fault::invalid(
            "congestion_control is not a WT_CONGESTION_ value",
        )),
    }
}

/// Limits of a client or a server. A value out of range is refused with a
/// message that says which one.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_limits {
    pub struct_size: u32,
    pub reserved: u32,
    pub max_sessions: u64,
    pub max_handshakes_in_flight: u64,
    pub max_streams_per_session_bidi: u64,
    pub max_streams_per_session_uni: u64,
    pub max_streams_global: u64,
    pub max_datagram_size: u64,
    pub max_queued_bytes_global: u64,
    pub max_queued_bytes_per_session: u64,
    pub max_queued_bytes_per_stream: u64,
    /// QUIC flow-control windows; the default derives them from the budgets.
    pub stream_receive_window: u64,
    pub receive_window: u64,
    pub send_window: u64,
    pub backpressure_timeout_ms: u64,
    pub handshake_timeout_ms: u64,
    pub idle_timeout_ms: u64,
    /// 0 sends no pings, which is what a server does unless told otherwise.
    pub keep_alive_interval_ms: u64,
}

impl wt_limits {
    const DEFAULT: Self = Self {
        struct_size: size_of::<Self>() as u32,
        reserved: 0,
        max_sessions: WT_DEFAULT,
        max_handshakes_in_flight: WT_DEFAULT,
        max_streams_per_session_bidi: WT_DEFAULT,
        max_streams_per_session_uni: WT_DEFAULT,
        max_streams_global: WT_DEFAULT,
        max_datagram_size: WT_DEFAULT,
        max_queued_bytes_global: WT_DEFAULT,
        max_queued_bytes_per_session: WT_DEFAULT,
        max_queued_bytes_per_stream: WT_DEFAULT,
        stream_receive_window: WT_DEFAULT,
        receive_window: WT_DEFAULT,
        send_window: WT_DEFAULT,
        backpressure_timeout_ms: WT_DEFAULT,
        handshake_timeout_ms: WT_DEFAULT,
        idle_timeout_ms: WT_DEFAULT,
        keep_alive_interval_ms: WT_DEFAULT,
    };

    /// The caller's limits, or the defaults if it gave none.
    ///
    /// # Safety
    /// `given` is null or a `wt_limits`.
    pub(crate) unsafe fn read(given: *const Self) -> Result<Self, Fault> {
        if given.is_null() {
            return Ok(Self::DEFAULT);
        }
        // SAFETY: the same contract, and the struct starts with its size.
        unsafe { raw::config(given, Self::DEFAULT) }
    }

    pub(crate) fn to_core(self) -> Result<Limits, Fault> {
        let or = |value: u64, default: u64| given(value).unwrap_or(default);
        let default = Limits::default();
        let max_datagram_size = or(self.max_datagram_size, default.max_datagram_size as u64);
        Ok(Limits {
            max_sessions: or(self.max_sessions, default.max_sessions),
            max_handshakes_in_flight: or(
                self.max_handshakes_in_flight,
                default.max_handshakes_in_flight,
            ),
            max_streams_per_session_bidi: or(
                self.max_streams_per_session_bidi,
                default.max_streams_per_session_bidi,
            ),
            max_streams_per_session_uni: or(
                self.max_streams_per_session_uni,
                default.max_streams_per_session_uni,
            ),
            max_streams_global: or(self.max_streams_global, default.max_streams_global),
            max_datagram_size: usize::try_from(max_datagram_size)
                .map_err(|_| Fault::invalid("limits.maxDatagramSize is too large"))?,
            max_queued_bytes_global: or(
                self.max_queued_bytes_global,
                default.max_queued_bytes_global,
            ),
            max_queued_bytes_per_session: or(
                self.max_queued_bytes_per_session,
                default.max_queued_bytes_per_session,
            ),
            max_queued_bytes_per_stream: or(
                self.max_queued_bytes_per_stream,
                default.max_queued_bytes_per_stream,
            ),
            stream_receive_window: given(self.stream_receive_window),
            receive_window: given(self.receive_window),
            send_window: given(self.send_window),
            backpressure_timeout_ms: or(
                self.backpressure_timeout_ms,
                default.backpressure_timeout_ms,
            ),
            handshake_timeout_ms: or(self.handshake_timeout_ms, default.handshake_timeout_ms),
            idle_timeout_ms: or(self.idle_timeout_ms, default.idle_timeout_ms),
            keep_alive_interval_ms: given(self.keep_alive_interval_ms),
        })
    }
}

pub(crate) fn given(value: u64) -> Option<u64> {
    (value != WT_DEFAULT).then_some(value)
}

/// Rate limits of a server, per client address.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_rate_limits {
    pub struct_size: u32,
    pub reserved: u32,
    pub handshakes_burst_per_ip: u64,
    pub handshakes_burst_per_prefix: u64,
    pub handshakes_per_sec: f64,
    pub handshakes_burst: f64,
    pub streams_per_sec: f64,
    pub streams_burst: f64,
    pub datagrams_per_sec: f64,
    pub datagrams_burst: f64,
}

impl wt_rate_limits {
    const DEFAULT: Self = Self {
        struct_size: size_of::<Self>() as u32,
        reserved: 0,
        handshakes_burst_per_ip: WT_DEFAULT,
        handshakes_burst_per_prefix: WT_DEFAULT,
        handshakes_per_sec: -1.0,
        handshakes_burst: -1.0,
        streams_per_sec: -1.0,
        streams_burst: -1.0,
        datagrams_per_sec: -1.0,
        datagrams_burst: -1.0,
    };

    /// # Safety
    /// `given` is null or a `wt_rate_limits`.
    unsafe fn read(from: *const Self) -> Result<RateLimits, Fault> {
        if from.is_null() {
            return Ok(RateLimits::default());
        }
        // SAFETY: the same contract, and the struct starts with its size.
        let own = unsafe { raw::config(from, Self::DEFAULT) }?;
        // NaN is not below zero, so it reaches the core, which refuses it.
        let rate = |value: f64, default: f64| if value < 0.0 { default } else { value };
        let default = RateLimits::default();
        Ok(RateLimits {
            handshakes_burst_per_ip: given(own.handshakes_burst_per_ip)
                .unwrap_or(default.handshakes_burst_per_ip),
            handshakes_burst_per_prefix: given(own.handshakes_burst_per_prefix)
                .unwrap_or(default.handshakes_burst_per_prefix),
            handshakes_per_sec: rate(own.handshakes_per_sec, default.handshakes_per_sec),
            handshakes_burst: rate(own.handshakes_burst, default.handshakes_burst),
            streams_per_sec: rate(own.streams_per_sec, default.streams_per_sec),
            streams_burst: rate(own.streams_burst, default.streams_burst),
            datagrams_per_sec: rate(own.datagrams_per_sec, default.datagrams_per_sec),
            datagrams_burst: rate(own.datagrams_burst, default.datagrams_burst),
        })
    }
}

export! {
    /// Fills in the defaults.
    fn wt_limits_init(limits: Out<'_, wt_limits>) -> () {
        init(limits, wt_limits::DEFAULT);
    }

    /// Fills in the defaults.
    fn wt_rate_limits_init(limits: Out<'_, wt_rate_limits>) -> () {
        init(limits, wt_rate_limits::DEFAULT);
    }
}

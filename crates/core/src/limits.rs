//! Session, stream, byte and time limits, their defaults and accepted ranges.

use crate::error::{WtCode, WtError, WtResult};

#[derive(Clone, Debug)]
pub struct Limits {
    pub max_sessions: u64,
    pub max_handshakes_in_flight: u64,
    pub max_streams_per_session_bidi: u64,
    pub max_streams_per_session_uni: u64,
    pub max_streams_global: u64,
    pub max_datagram_size: usize,
    pub max_queued_bytes_global: u64,
    pub max_queued_bytes_per_session: u64,
    pub max_queued_bytes_per_stream: u64,
    /// QUIC per-stream receive window, in bytes. `None` derives it from
    /// `max_queued_bytes_per_stream` (the shipped behaviour).
    pub stream_receive_window: Option<u64>,
    /// QUIC connection receive window, in bytes. `None` derives it from
    /// `max_queued_bytes_per_session` (the shipped behaviour).
    pub receive_window: Option<u64>,
    /// QUIC connection send window, in bytes. `None` derives it from
    /// `max_queued_bytes_per_session` (the shipped behaviour).
    pub send_window: Option<u64>,
    pub backpressure_timeout_ms: u64,
    /// This and the next two timeouts are the server's. A client reads the
    /// same `limits` fields with its own defaults (`client::ClientTimeouts`).
    pub handshake_timeout_ms: u64,
    pub idle_timeout_ms: u64,
    /// Keep-alive ping interval. `None` (the default) and 0 disable it.
    pub keep_alive_interval_ms: Option<u64>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_sessions: 2000,
            max_handshakes_in_flight: 200,
            max_streams_per_session_bidi: 200,
            max_streams_per_session_uni: 200,
            max_streams_global: 50_000,
            max_datagram_size: 1200,
            max_queued_bytes_global: 512 * 1024 * 1024, // 512 MiB
            max_queued_bytes_per_session: 2 * 1024 * 1024, // 2 MiB
            max_queued_bytes_per_stream: 256 * 1024,    // 256 KiB
            stream_receive_window: None,
            receive_window: None,
            send_window: None,
            backpressure_timeout_ms: 5000,
            handshake_timeout_ms: 10_000,
            idle_timeout_ms: 60_000,
            keep_alive_interval_ms: None,
        }
    }
}

/// Smallest accepted value of each integer field. Kept in step with
/// `LIMIT_FLOORS` in `shared/options/limit-ranges.ts`, which rejects first;
/// [`Limits::validate`] refuses the same values for every other caller.
const FLOORS: &[(&str, u64)] = &[
    ("maxSessions", 1),
    ("maxHandshakesInFlight", 1),
    ("maxStreamsPerSessionBidi", 0),
    ("maxStreamsPerSessionUni", 0),
    ("maxStreamsGlobal", 0),
    ("maxDatagramSize", 1),
    ("maxQueuedBytesGlobal", 0),
    ("maxQueuedBytesPerSession", 0),
    ("maxQueuedBytesPerStream", 1),
    ("streamReceiveWindow", 1),
    ("receiveWindow", 1),
    ("sendWindow", 1),
    ("backpressureTimeoutMs", 100),
    ("handshakeTimeoutMs", 100),
    ("idleTimeoutMs", 1000),
    ("keepAliveIntervalMs", 0),
];

/// Largest accepted `maxStreamsPerSessionBidi/Uni`. quinn-proto allocates one
/// map entry per permitted remote stream when a connection is created, so an
/// unbounded cap costs O(limit) time and memory per connection.
pub const MAX_STREAMS_PER_SESSION_CEILING: u64 = 65_536;

/// Largest accepted millisecond option: the signed 32-bit delay JS timers take
/// (a larger one fires after 1 ms).
pub const MAX_TIMER_MS: u64 = 2_147_483_647;

/// Streams of headroom above the app caps for H3 control/QPACK streams.
const QUIC_STREAM_HEADROOM: u64 = 16;

/// Largest accepted value of a bounded integer field, `None` when unbounded.
fn ceiling_of(key: &str) -> Option<u64> {
    match key {
        "maxStreamsPerSessionBidi" | "maxStreamsPerSessionUni" => {
            Some(MAX_STREAMS_PER_SESSION_CEILING)
        }
        "backpressureTimeoutMs"
        | "handshakeTimeoutMs"
        | "idleTimeoutMs"
        | "keepAliveIntervalMs" => Some(MAX_TIMER_MS),
        _ => None,
    }
}

/// The concurrent-stream cap handed to quinn for an app-level stream limit:
/// the limit clamped to the ceiling, plus control-stream headroom. Every quinn
/// call site goes through this so no path can pass a larger value.
pub fn quinn_stream_cap(limit: u64) -> u64 {
    limit.min(MAX_STREAMS_PER_SESSION_CEILING) + QUIC_STREAM_HEADROOM
}

/// The refusal for a field that is not an integer at or above its floor.
/// `got` is the value as the caller wrote it.
pub fn below_floor(key: &str, got: impl std::fmt::Display) -> WtError {
    let floor = floor_of(key);
    WtError::new(
        WtCode::EInvalidArgument,
        format!("limits.{key} must be an integer >= {floor}, got {got}"),
    )
}

fn floor_of(key: &str) -> u64 {
    FLOORS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, floor)| *floor)
        .unwrap_or(0)
}

/// Refuses a value outside the field's floor and (when bounded) ceiling.
pub fn check_range(key: &str, value: u64) -> WtResult<()> {
    if value < floor_of(key) {
        return Err(below_floor(key, value));
    }
    match ceiling_of(key) {
        Some(ceiling) if value > ceiling => Err(WtError::new(
            WtCode::EInvalidArgument,
            format!("limits.{key} must be <= {ceiling}, got {value}"),
        )),
        _ => Ok(()),
    }
}

impl Limits {
    /// Refuses a value outside its accepted range, never clamping it.
    pub fn validate(&self) -> WtResult<()> {
        let optional = |value: Option<u64>, key| value.map_or(Ok(()), |n| check_range(key, n));
        for (key, value) in [
            ("maxSessions", self.max_sessions),
            ("maxHandshakesInFlight", self.max_handshakes_in_flight),
            (
                "maxStreamsPerSessionBidi",
                self.max_streams_per_session_bidi,
            ),
            ("maxStreamsPerSessionUni", self.max_streams_per_session_uni),
            ("maxStreamsGlobal", self.max_streams_global),
            ("maxDatagramSize", self.max_datagram_size as u64),
            ("maxQueuedBytesGlobal", self.max_queued_bytes_global),
            (
                "maxQueuedBytesPerSession",
                self.max_queued_bytes_per_session,
            ),
            ("maxQueuedBytesPerStream", self.max_queued_bytes_per_stream),
            ("backpressureTimeoutMs", self.backpressure_timeout_ms),
            ("handshakeTimeoutMs", self.handshake_timeout_ms),
            ("idleTimeoutMs", self.idle_timeout_ms),
        ] {
            check_range(key, value)?;
        }
        optional(self.stream_receive_window, "streamReceiveWindow")?;
        optional(self.receive_window, "receiveWindow")?;
        optional(self.send_window, "sendWindow")?;
        optional(self.keep_alive_interval_ms, "keepAliveIntervalMs")
    }

    /// Effective keep-alive interval: clamped to at most idle_timeout/3 so
    /// pings always land well before the idle deadline (same rule as the
    /// wasm backend), floored at 1ms. Zero sends none.
    pub fn effective_keep_alive_interval_ms(&self) -> Option<u64> {
        let interval = self.keep_alive_interval_ms.filter(|ms| *ms > 0)?;
        let cap = (self.idle_timeout_ms / 3).max(1);
        Some(interval.min(cap))
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;

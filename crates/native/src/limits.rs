//! Parsed limits from createServer options. AGENTS.md defaults.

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
    /// Keep-alive ping interval. `None` disables keep-alive (the default).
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
/// this parser refuses the same inputs so a direct addon call cannot have a
/// value silently replaced either.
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

/// An integer field: absent is `None`, present must be an integer within its
/// floor and (when bounded) ceiling.
fn integer_field(
    v: &serde_json::Value,
    key: &str,
    floor: u64,
) -> std::result::Result<Option<u64>, String> {
    let Some(raw) = v.get(key) else {
        return Ok(None);
    };
    let n = match raw.as_u64() {
        Some(n) if n >= floor => n,
        _ => {
            return Err(format!(
                "E_INVALID_ARGUMENT: limits.{key} must be an integer >= {floor}, got {raw}"
            ));
        }
    };
    match ceiling_of(key) {
        Some(ceiling) if n > ceiling => Err(format!(
            "E_INVALID_ARGUMENT: limits.{key} must be <= {ceiling}, got {raw}"
        )),
        _ => Ok(Some(n)),
    }
}

fn floor_of(key: &str) -> u64 {
    FLOORS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, floor)| *floor)
        .unwrap_or(0)
}

impl Limits {
    /// Parse a `limits` JSON object. Absent fields keep their defaults; a
    /// present field that is not an integer at or above its floor is an
    /// `E_INVALID_ARGUMENT` error rather than a silently substituted value.
    pub fn from_json(json: &str) -> std::result::Result<Self, String> {
        let v: serde_json::Value = serde_json::from_str(json)
            .map_err(|e| format!("E_INVALID_ARGUMENT: limits must be a JSON object: {e}"))?;
        Self::from_value(&v)
    }

    /// [`Limits::from_json`] for a value already parsed.
    pub fn from_value(v: &serde_json::Value) -> std::result::Result<Self, String> {
        if !v.is_object() {
            return Err("E_INVALID_ARGUMENT: limits must be an object".to_string());
        }
        let field = |key: &str| integer_field(v, key, floor_of(key));
        let mut lim = Self::default();
        if let Some(n) = field("maxSessions")? {
            lim.max_sessions = n;
        }
        if let Some(n) = field("maxHandshakesInFlight")? {
            lim.max_handshakes_in_flight = n;
        }
        if let Some(n) = field("maxStreamsPerSessionBidi")? {
            lim.max_streams_per_session_bidi = n;
        }
        if let Some(n) = field("maxStreamsPerSessionUni")? {
            lim.max_streams_per_session_uni = n;
        }
        if let Some(n) = field("maxStreamsGlobal")? {
            lim.max_streams_global = n;
        }
        if let Some(n) = field("maxDatagramSize")? {
            lim.max_datagram_size = usize::try_from(n).unwrap_or(usize::MAX);
        }
        if let Some(n) = field("maxQueuedBytesGlobal")? {
            lim.max_queued_bytes_global = n;
        }
        if let Some(n) = field("maxQueuedBytesPerSession")? {
            lim.max_queued_bytes_per_session = n;
        }
        if let Some(n) = field("maxQueuedBytesPerStream")? {
            lim.max_queued_bytes_per_stream = n;
        }
        // Explicit QUIC windows: omitted leaves the window derived from the
        // byte governors; set means a positive integer.
        lim.stream_receive_window = integer_field(v, "streamReceiveWindow", 1)?;
        lim.receive_window = integer_field(v, "receiveWindow", 1)?;
        lim.send_window = integer_field(v, "sendWindow", 1)?;
        if let Some(n) = field("backpressureTimeoutMs")? {
            lim.backpressure_timeout_ms = n;
        }
        if let Some(n) = field("handshakeTimeoutMs")? {
            lim.handshake_timeout_ms = n;
        }
        if let Some(n) = field("idleTimeoutMs")? {
            lim.idle_timeout_ms = n;
        }
        if let Some(n) = field("keepAliveIntervalMs")? {
            // 0 means disabled, same as omitting the field.
            lim.keep_alive_interval_ms = (n > 0).then_some(n);
        }
        Ok(lim)
    }

    /// Effective keep-alive interval: clamped to at most idle_timeout/3 so
    /// pings always land well before the idle deadline (same rule as the
    /// wasm backend), floored at 1ms.
    pub fn effective_keep_alive_interval_ms(&self) -> Option<u64> {
        let interval = self.keep_alive_interval_ms?;
        let cap = (self.idle_timeout_ms / 3).max(1);
        Some(interval.min(cap))
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;

//! The `limits` and `rateLimits` objects.

use super::invalid_argument;
use crate::error::{WtError, WtResult};
use crate::limits::{Limits, below_floor, check_range};
use crate::rate_limit::RateLimits;
use serde_json::Value;

/// A `limits` field: absent is `None`, present must be an integer in range.
/// Every present field is checked here, including a keep-alive of 0, which
/// [`Limits`] holds as `None`.
fn limit_field(limits: &Value, key: &str) -> WtResult<Option<u64>> {
    let Some(raw) = limits.get(key) else {
        return Ok(None);
    };
    let n = raw.as_u64().ok_or_else(|| below_floor(key, raw))?;
    check_range(key, n)?;
    Ok(Some(n))
}

/// Absent fields keep their defaults.
pub(crate) fn limits_from_json(json: &str) -> WtResult<Limits> {
    let limits: Value = serde_json::from_str(json)
        .map_err(|e| invalid_argument(format!("limits must be a JSON object: {e}")))?;
    limits_from_value(&limits)
}

pub(crate) fn limits_from_value(limits: &Value) -> WtResult<Limits> {
    if !limits.is_object() {
        return Err(invalid_argument("limits must be an object"));
    }
    let or =
        |key: &str, default: u64| Ok::<_, WtError>(limit_field(limits, key)?.unwrap_or(default));
    let d = Limits::default();
    Ok(Limits {
        max_sessions: or("maxSessions", d.max_sessions)?,
        max_handshakes_in_flight: or("maxHandshakesInFlight", d.max_handshakes_in_flight)?,
        max_streams_per_session_bidi: or(
            "maxStreamsPerSessionBidi",
            d.max_streams_per_session_bidi,
        )?,
        max_streams_per_session_uni: or("maxStreamsPerSessionUni", d.max_streams_per_session_uni)?,
        max_streams_global: or("maxStreamsGlobal", d.max_streams_global)?,
        max_datagram_size: limit_field(limits, "maxDatagramSize")?
            .map_or(d.max_datagram_size, |n| {
                usize::try_from(n).unwrap_or(usize::MAX)
            }),
        max_queued_bytes_global: or("maxQueuedBytesGlobal", d.max_queued_bytes_global)?,
        max_queued_bytes_per_session: or(
            "maxQueuedBytesPerSession",
            d.max_queued_bytes_per_session,
        )?,
        max_queued_bytes_per_stream: or("maxQueuedBytesPerStream", d.max_queued_bytes_per_stream)?,
        stream_receive_window: limit_field(limits, "streamReceiveWindow")?,
        receive_window: limit_field(limits, "receiveWindow")?,
        send_window: limit_field(limits, "sendWindow")?,
        backpressure_timeout_ms: or("backpressureTimeoutMs", d.backpressure_timeout_ms)?,
        handshake_timeout_ms: or("handshakeTimeoutMs", d.handshake_timeout_ms)?,
        idle_timeout_ms: or("idleTimeoutMs", d.idle_timeout_ms)?,
        // 0 means disabled, same as omitting the field.
        keep_alive_interval_ms: limit_field(limits, "keepAliveIntervalMs")?.filter(|n| *n > 0),
    })
}

/// A `*PerSec` rate: absent is `None`, present must be a number (fractional
/// rates are fine). [`RateLimits::validate`] checks its range.
fn rate_field(rates: &Value, key: &str) -> WtResult<Option<f64>> {
    rates
        .get(key)
        .map(|raw| {
            raw.as_f64().ok_or_else(|| {
                invalid_argument(format!("rateLimits.{key} must be >= 0, got {raw}"))
            })
        })
        .transpose()
}

/// A burst: absent is `None`, present must be a non-negative integer (a token
/// count).
fn burst_field(rates: &Value, key: &str) -> WtResult<Option<u64>> {
    rates
        .get(key)
        .map(|raw| {
            raw.as_u64().ok_or_else(|| {
                invalid_argument(format!(
                    "rateLimits.{key} must be an integer >= 0, got {raw}"
                ))
            })
        })
        .transpose()
}

/// Absent fields keep their defaults.
pub(crate) fn rate_limits_from_json(json: &str) -> WtResult<RateLimits> {
    let rates: Value = serde_json::from_str(json)
        .map_err(|e| invalid_argument(format!("rateLimits must be a JSON object: {e}")))?;
    if !rates.is_object() {
        return Err(invalid_argument("rateLimits must be an object"));
    }
    let rate =
        |key: &str, default: f64| Ok::<_, WtError>(rate_field(&rates, key)?.unwrap_or(default));
    let burst = |key: &str, default: f64| {
        Ok::<_, WtError>(burst_field(&rates, key)?.map_or(default, |n| n as f64))
    };
    let d = RateLimits::default();
    // `handshakesBurst` sets both the per-IP cap and the token bucket. The
    // older `handshakesBurstTokens` sets the bucket alone, and only without it.
    let per_ip = burst_field(&rates, "handshakesBurst")?;
    let limits = RateLimits {
        handshakes_burst_per_ip: per_ip.unwrap_or(d.handshakes_burst_per_ip),
        handshakes_burst_per_prefix: burst_field(&rates, "handshakesBurstPerPrefix")?
            .unwrap_or(d.handshakes_burst_per_prefix),
        handshakes_per_sec: rate("handshakesPerSec", d.handshakes_per_sec)?,
        handshakes_burst: match per_ip {
            Some(n) => n as f64,
            None => burst("handshakesBurstTokens", d.handshakes_burst)?,
        },
        streams_per_sec: rate("streamsPerSec", d.streams_per_sec)?,
        streams_burst: burst("streamsBurst", d.streams_burst)?,
        datagrams_per_sec: rate("datagramsPerSec", d.datagrams_per_sec)?,
        datagrams_burst: burst("datagramsBurst", d.datagrams_burst)?,
    };
    limits.validate()?;
    Ok(limits)
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;

//! JS-facing wasm-bindgen API over a registry of WtEndpoints.
//!
//! Browsers are single-threaded; the registry is a thread-local map keyed by an
//! integer handle so JS holds only plain numbers, never Rust pointers.
//! Compiled for wasm32, and for the host under `cargo test` so its unit tests
//! run in the ordinary test gate.

use std::cell::RefCell;
use std::collections::HashMap;

use wasm_bindgen::prelude::*;
use web_time::Instant;

use crate::endpoint::{EndpointOptions, WtEndpoint};
use crate::governor::{WasmLimits, WasmRateLimits};
use crate::h3;
use crate::handle::HandleAllocator;
use quinn_proto::Side;

thread_local! {
    static REGISTRY: RefCell<HashMap<u32, WtEndpoint>> = RefCell::new(HashMap::new());
    static NEXT: RefCell<HandleAllocator> = const { RefCell::new(HandleAllocator::new()) };
}

const REGISTRY_UNAVAILABLE: &str = "E_INTERNAL: endpoint registry unavailable";
const INVALID_OPTIONS_TIMESTAMP: &str = "E_INTERNAL: notBeforeUnix must be a finite integer";

fn register_endpoint(endpoint: WtEndpoint) -> Result<u32, String> {
    REGISTRY
        .try_with(|registry| {
            let mut registry = registry
                .try_borrow_mut()
                .map_err(|_| REGISTRY_UNAVAILABLE.to_string())?;
            let id = NEXT
                .try_with(|next| {
                    let mut next = next
                        .try_borrow_mut()
                        .map_err(|_| REGISTRY_UNAVAILABLE.to_string())?;
                    next.allocate().map_err(str::to_string)
                })
                .map_err(|_| REGISTRY_UNAVAILABLE.to_string())??;
            if registry.contains_key(&id) {
                return Err("E_INTERNAL: endpoint handle collision".to_string());
            }
            registry.insert(id, endpoint);
            Ok(id)
        })
        .map_err(|_| REGISTRY_UNAVAILABLE.to_string())?
}

fn with_endpoint_mut<R>(
    eid: u32,
    operation: impl FnOnce(&mut WtEndpoint) -> R,
) -> Result<Option<R>, &'static str> {
    REGISTRY
        .try_with(|registry| {
            let mut registry = registry
                .try_borrow_mut()
                .map_err(|_| REGISTRY_UNAVAILABLE)?;
            Ok(registry.get_mut(&eid).map(operation))
        })
        .map_err(|_| REGISTRY_UNAVAILABLE)?
}

fn with_endpoint<R>(
    eid: u32,
    operation: impl FnOnce(&WtEndpoint) -> R,
) -> Result<Option<R>, &'static str> {
    REGISTRY
        .try_with(|registry| {
            let registry = registry.try_borrow().map_err(|_| REGISTRY_UNAVAILABLE)?;
            Ok(registry.get(&eid).map(operation))
        })
        .map_err(|_| REGISTRY_UNAVAILABLE)?
}

fn parse_unix_seconds(value: f64) -> Result<i64, String> {
    if !value.is_finite() {
        return Err("E_INTERNAL: notBeforeUnix must be finite".to_string());
    }
    if value.fract() != 0.0 || value < i64::MIN as f64 || value >= i64::MAX as f64 {
        return Err("E_INTERNAL: notBeforeUnix must be an integer".to_string());
    }
    Ok(value as i64)
}

fn parse_options_unix_seconds(value: Option<&serde_json::Value>) -> Result<i64, String> {
    let value = value
        .and_then(serde_json::Value::as_f64)
        .ok_or_else(|| INVALID_OPTIONS_TIMESTAMP.to_string())?;
    parse_unix_seconds(value).map_err(|_| INVALID_OPTIONS_TIMESTAMP.to_string())
}

fn parse_limits(value: &serde_json::Value) -> Result<WasmLimits, String> {
    let limits = value
        .get("limits")
        .ok_or_else(|| "E_INVALID_ARGUMENT: limits missing".to_string())?;
    let as_usize = |key: &str| -> Result<usize, String> {
        limits
            .get(key)
            .and_then(|v| v.as_u64())
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| format!("E_INVALID_ARGUMENT: invalid limits.{key}"))
    };
    let as_u64 = |key: &str| -> Result<u64, String> {
        limits
            .get(key)
            .and_then(|v| v.as_u64())
            .ok_or_else(|| format!("E_INVALID_ARGUMENT: invalid limits.{key}"))
    };
    Ok(WasmLimits {
        max_sessions: as_usize("maxSessions")?,
        max_handshakes_in_flight: as_usize("maxHandshakesInFlight")?,
        max_streams_per_session_bidi: as_usize("maxStreamsPerSessionBidi")?,
        max_streams_per_session_uni: as_usize("maxStreamsPerSessionUni")?,
        max_streams_global: as_usize("maxStreamsGlobal")?,
        max_datagram_size: as_usize("maxDatagramSize")?,
        max_queued_bytes_global: as_usize("maxQueuedBytesGlobal")?,
        max_queued_bytes_per_session: as_usize("maxQueuedBytesPerSession")?,
        max_queued_bytes_per_stream: as_usize("maxQueuedBytesPerStream")?,
        backpressure_timeout_ms: as_u64("backpressureTimeoutMs")?,
        handshake_timeout_ms: as_u64("handshakeTimeoutMs")?,
        idle_timeout_ms: as_u64("idleTimeoutMs")?,
    })
}

fn parse_rate_limits(value: &serde_json::Value) -> Result<WasmRateLimits, String> {
    let limits = value
        .get("rateLimits")
        .ok_or_else(|| "E_INVALID_ARGUMENT: rateLimits missing".to_string())?;
    let as_u32 = |key: &str| -> Result<u32, String> {
        limits
            .get(key)
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| format!("E_INVALID_ARGUMENT: invalid rateLimits.{key}"))
    };
    Ok(WasmRateLimits {
        handshakes_per_sec: as_u32("handshakesPerSec")?,
        handshakes_burst: as_u32("handshakesBurst")?,
        stream_opens_per_sec: as_u32("streamOpensPerSec")?,
        stream_opens_burst: as_u32("streamOpensBurst")?,
        datagrams_ingress_per_sec: as_u32("datagramsIngressPerSec")?,
        datagrams_ingress_burst: as_u32("datagramsIngressBurst")?,
    })
}

/// Optional `wtMaxSessions` (SETTINGS_WT_MAX_SESSIONS per QUIC connection).
/// When omitted, the Rust default (`WT_MAX_SESSIONS_DEFAULT`, currently 2) applies.
fn apply_optional_wt_max_sessions(ep: &mut WtEndpoint, parsed: &serde_json::Value) {
    if let Some(n) = parsed.get("wtMaxSessions").and_then(|v| v.as_u64()) {
        ep.set_wt_max_sessions(n);
    }
}

/// Optional `enable0Rtt` (QUIC TLS 1.3 early data). Default false.
fn parse_enable_0rtt(parsed: &serde_json::Value) -> bool {
    parsed
        .get("enable0Rtt")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn parse_congestion_control(
    parsed: &serde_json::Value,
) -> Result<crate::congestion::CongestionControlMode, String> {
    crate::congestion::CongestionControlMode::parse(
        parsed.get("congestionControl").and_then(|v| v.as_str()),
    )
}

/// Opt-in process-shared 0-RTT ticket store (loopback). Default false = per-endpoint.
fn parse_share_process_0rtt_ticket_store(parsed: &serde_json::Value) -> bool {
    parsed
        .get("shareProcess0RttTicketStore")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Opt-in dynamic QPACK SETTINGS. Default disabled (0/0).
/// `enableDynamicQpack: true` aliases `{4096, 16}`.
/// Capacity/blocked streams are hard-capped to bound allocator abuse.
const QPACK_MAX_TABLE_CAPACITY_HARD_CAP: u64 = 65_536;
const QPACK_MAX_BLOCKED_STREAMS_HARD_CAP: u64 = 128;

/// `qpackMaxTableCapacity` wins over `enableDynamicQpack` when both are given,
/// an explicit `0` included: naming a capacity is the more specific request, and
/// a caller who names zero is asking for static-only. The native backend
/// resolves the two options the same way.
///
/// Blocked streams are where the backends legitimately differ: the fork
/// hardcodes `SETTINGS_QPACK_BLOCKED_STREAMS` to zero, so native has no such
/// option, while this decoder can park a blocked section and advertises a
/// non-zero default alongside a non-zero capacity.
fn parse_qpack_settings(parsed: &serde_json::Value) -> h3::QpackLocalSettings {
    let capacity = match parsed.get("qpackMaxTableCapacity").and_then(|v| v.as_u64()) {
        Some(explicit) => explicit.min(QPACK_MAX_TABLE_CAPACITY_HARD_CAP),
        None if parsed
            .get("enableDynamicQpack")
            .and_then(|v| v.as_bool())
            .unwrap_or(false) =>
        {
            h3::DEFAULT_QPACK_MAX_TABLE_CAPACITY
        }
        None => 0,
    };

    let blocked_default = if capacity > 0 {
        h3::DEFAULT_QPACK_BLOCKED_STREAMS
    } else {
        0
    };

    h3::QpackLocalSettings {
        max_table_capacity: capacity,
        max_blocked_streams: parsed
            .get("qpackBlockedStreams")
            .and_then(|v| v.as_u64())
            .unwrap_or(blocked_default)
            .min(QPACK_MAX_BLOCKED_STREAMS_HARD_CAP),
    }
}

mod constructors_endpoint;
mod constructors_peer;
mod session_io;
mod stream_tls_ops;

#[allow(unused_imports)]
pub use constructors_endpoint::*;
#[allow(unused_imports)]
pub use constructors_peer::*;
#[allow(unused_imports)]
pub use session_io::*;
#[allow(unused_imports)]
pub use stream_tls_ops::*;

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;

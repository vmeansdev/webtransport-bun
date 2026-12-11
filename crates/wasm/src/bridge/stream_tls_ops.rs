//! WASM bridge stream I/O, 0-RTT, stats, TLS rotation, and teardown bindings.

use super::*;

#[wasm_bindgen]
pub fn wt_stream_write(eid: u32, stream: u32, data: &[u8]) -> f64 {
    with_endpoint_mut(eid, |endpoint| endpoint.stream_write(stream, data) as f64)
        .ok()
        .flatten()
        .unwrap_or(-1.0)
}

/// Pause reading a WT stream: data stays in quinn's recv buffer so QUIC flow
/// control throttles the sender. Call `wt_stream_resume` to drain.
#[wasm_bindgen]
pub fn wt_stream_pause(eid: u32, stream: u32) {
    let _ = with_endpoint_mut(eid, |endpoint| endpoint.stream_pause(stream));
}

/// Resume a paused WT stream. The caller should pump afterwards: buffered data
/// is surfaced as events and window updates as transmits.
#[wasm_bindgen]
pub fn wt_stream_resume(eid: u32, stream: u32) {
    let _ = with_endpoint_mut(eid, |endpoint| endpoint.stream_resume(stream));
}

#[wasm_bindgen]
pub fn wt_stream_finish(eid: u32, stream: u32) {
    let _ = with_endpoint_mut(eid, |endpoint| endpoint.stream_finish(stream));
}

#[wasm_bindgen]
pub fn wt_stream_reset(eid: u32, stream: u32, code: u32) {
    let _ = with_endpoint_mut(eid, |endpoint| endpoint.stream_reset(stream, code));
}

/// STOP_SENDING on a stream's recv half (cancel an incoming ReadableStream).
#[wasm_bindgen]
pub fn wt_stream_stop(eid: u32, stream: u32, code: u32) {
    let _ = with_endpoint_mut(eid, |endpoint| endpoint.stream_stop(stream, code));
}

#[wasm_bindgen]
pub fn wt_conn_has_0rtt(eid: u32, conn: u32) -> bool {
    with_endpoint_mut(eid, |endpoint| endpoint.conn_has_0rtt(conn))
        .ok()
        .flatten()
        .unwrap_or(false)
}

#[wasm_bindgen]
pub fn wt_conn_accepted_0rtt(eid: u32, conn: u32) -> bool {
    with_endpoint_mut(eid, |endpoint| endpoint.conn_accepted_0rtt(conn))
        .ok()
        .flatten()
        .unwrap_or(false)
}

#[wasm_bindgen]
pub fn wt_conn_handshake_confirmed(eid: u32, conn: u32) -> bool {
    with_endpoint_mut(eid, |endpoint| endpoint.conn_handshake_confirmed(conn))
        .ok()
        .flatten()
        .unwrap_or(true)
}

/// Quinn connection stats JSON for W3C getStats(), with the endpoint's
/// datagram drops for one session.
#[wasm_bindgen]
pub fn wt_conn_stats(eid: u32, conn: u32, session_id: u64) -> String {
    match with_endpoint(eid, |endpoint| {
        endpoint.connection_stats_json(conn, session_id)
    }) {
        Ok(Some(json)) => json,
        Ok(None) => {
            serde_json::json!({ "error": "E_SESSION_CLOSED: unknown endpoint" }).to_string()
        }
        Err(_) => serde_json::json!({ "error": REGISTRY_UNAVAILABLE }).to_string(),
    }
}

/// Remote address of a connection, for the session `peer` accessor.
#[wasm_bindgen]
pub fn wt_conn_peer(eid: u32, conn: u32) -> String {
    match with_endpoint(eid, |endpoint| endpoint.connection_peer_json(conn)) {
        Ok(Some(json)) => json,
        Ok(None) => {
            serde_json::json!({ "error": "E_SESSION_CLOSED: unknown endpoint" }).to_string()
        }
        Err(_) => serde_json::json!({ "error": REGISTRY_UNAVAILABLE }).to_string(),
    }
}

#[wasm_bindgen]
pub fn wt_tls_snapshot(eid: u32) -> String {
    match with_endpoint(eid, |endpoint| endpoint.tls_snapshot_json()) {
        Ok(Some(json)) => json,
        Ok(None) => {
            serde_json::json!({ "error": "E_SESSION_CLOSED: unknown endpoint" }).to_string()
        }
        Err(_) => serde_json::json!({ "error": REGISTRY_UNAVAILABLE }).to_string(),
    }
}

#[wasm_bindgen]
pub fn wt_update_tls(eid: u32, config_json: &str) -> String {
    match with_endpoint(eid, |endpoint| endpoint.update_tls_json(config_json)) {
        Ok(Some(json)) => json,
        Ok(None) => {
            serde_json::json!({ "error": "E_SESSION_CLOSED: unknown endpoint" }).to_string()
        }
        Err(_) => serde_json::json!({ "error": REGISTRY_UNAVAILABLE }).to_string(),
    }
}

#[wasm_bindgen]
pub fn wt_enable_0rtt(eid: u32) -> bool {
    with_endpoint_mut(eid, |endpoint| endpoint.enable_0rtt())
        .ok()
        .flatten()
        .unwrap_or(false)
}

/// Dump client TLS tickets for `server_name` into an opaque process-local blob.
/// Empty vector when no tickets / no 0-RTT store.
#[wasm_bindgen]
pub fn wt_dump_client_ticket(eid: u32, server_name: &str) -> Vec<u8> {
    with_endpoint_mut(eid, |endpoint| endpoint.dump_client_ticket(server_name))
        .ok()
        .flatten()
        .flatten()
        .unwrap_or_default()
}

/// Hydrate opaque client-ticket blob into the endpoint store before connect.
#[wasm_bindgen]
pub fn wt_import_client_ticket(eid: u32, server_name: &str, blob: &[u8]) -> bool {
    with_endpoint_mut(eid, |endpoint| {
        endpoint.import_client_ticket(server_name, blob)
    })
    .ok()
    .flatten()
    .unwrap_or(false)
}

#[wasm_bindgen]
pub fn wt_close_endpoint(eid: u32) {
    let _ = REGISTRY.try_with(|registry| {
        if let Ok(mut registry) = registry.try_borrow_mut() {
            registry.remove(&eid);
        }
    });
}

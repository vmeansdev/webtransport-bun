//! WASM bridge connection, packet, timer, event, datagram, and session bindings.

use super::*;
use crate::governor::StreamKind;

/// Close ONE connection with an application code + reason. The peer receives a
/// CONNECTION_CLOSE (pump transmits afterwards); other connections on the
/// endpoint are unaffected.
#[wasm_bindgen]
pub fn wt_close_conn(eid: u32, conn: u32, code: u32, reason: &str) {
    let _ = with_endpoint_mut(eid, |endpoint| {
        endpoint.close_conn(conn, code, reason.as_bytes(), Instant::now());
    });
}

/// Close every connection on the endpoint (graceful shutdown). Pump transmits
/// afterwards, then call `wt_close_endpoint` to drop the state.
#[wasm_bindgen]
pub fn wt_close_all(eid: u32, code: u32, reason: &str) {
    let _ = with_endpoint_mut(eid, |endpoint| {
        endpoint.close_all(code, reason.as_bytes(), Instant::now());
    });
}

/// Start a client connection. Returns the connection id, or -1 on error
/// (server endpoint, bad params, or unknown eid) — never panics.
#[wasm_bindgen]
pub fn wt_connect(eid: u32, authority: &str) -> f64 {
    with_endpoint_mut(eid, |endpoint| endpoint.connect(authority) as f64)
        .ok()
        .flatten()
        .unwrap_or(-1.0)
}

/// Feed an inbound UDP datagram. `source` must be the real remote "ip:port";
/// malformed source metadata is rejected rather than collapsed onto a trusted
/// fallback address.
#[wasm_bindgen]
pub fn wt_recv_packet(eid: u32, data: &[u8], source: &str) {
    let _ = with_endpoint_mut(eid, |endpoint| {
        let Ok(src) = source.parse() else {
            endpoint.set_last_error("E_INTERNAL: invalid source address");
            return;
        };
        endpoint.recv(Instant::now(), src, data);
    });
}

/// Returns a flat buffer of outbound packets, each record:
/// `[dest_len:u8 | dest:utf8 "ip:port" | pkt_len:u32-le | pkt:bytes]`.
#[wasm_bindgen]
pub fn wt_poll_transmits(eid: u32) -> Vec<u8> {
    with_endpoint_mut(eid, |endpoint| {
        let mut out = Vec::new();
        let mut packets = Vec::new();
        endpoint.poll_transmits(Instant::now(), &mut packets);
        for (packet, destination) in packets {
            push_transmit_record(&mut out, &packet, destination);
        }
        out
    })
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// Append one `wt_poll_transmits` record, writing the destination's text in
/// place instead of through a `String`.
pub(super) fn push_transmit_record(
    out: &mut Vec<u8>,
    packet: &[u8],
    destination: std::net::SocketAddr,
) {
    use std::io::Write as _;
    let len_at = out.len();
    out.push(0);
    // Writing into a Vec cannot fail.
    let _ = write!(out, "{destination}");
    let len = out.len() - len_at - 1;
    // A socket address's text is at most 64 bytes (a scoped IPv6 address such
    // as `[ffff:…:ffff%4294967295]:65535` is 58), so it fits the u8 length.
    debug_assert!(len <= 64, "destination text of {len} bytes");
    out[len_at] = len as u8;
    out.extend_from_slice(&(packet.len() as u32).to_le_bytes());
    out.extend_from_slice(packet);
}

#[wasm_bindgen]
pub fn wt_next_timeout_ms(eid: u32) -> f64 {
    with_endpoint_mut(eid, WtEndpoint::next_timeout_ms)
        .ok()
        .flatten()
        .unwrap_or(-1.0)
}

#[wasm_bindgen]
pub fn wt_handle_timeout(eid: u32) {
    let _ = with_endpoint_mut(eid, |endpoint| endpoint.handle_timeout(Instant::now()));
}

#[wasm_bindgen]
pub fn wt_poll_event(eid: u32) -> Option<Vec<u8>> {
    with_endpoint_mut(eid, WtEndpoint::poll_event_encoded)
        .ok()
        .flatten()
        .flatten()
}

#[wasm_bindgen]
pub fn wt_release_host_reservation(eid: u32, token: u32) -> bool {
    with_endpoint_mut(eid, |endpoint| endpoint.release_host_token(token))
        .ok()
        .flatten()
        .unwrap_or(false)
}

#[wasm_bindgen]
pub fn wt_take_last_error(eid: u32) -> String {
    match with_endpoint_mut(eid, WtEndpoint::take_last_error) {
        Ok(Some(error)) => error.unwrap_or_default(),
        Ok(None) => String::new(),
        Err(error) => error.to_string(),
    }
}

#[wasm_bindgen]
pub fn wt_governor_snapshot(eid: u32) -> String {
    match with_endpoint_mut(eid, WtEndpoint::governor_snapshot_json) {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => "{}".to_string(),
        Err(error) => serde_json::json!({ "error": error }).to_string(),
    }
}

#[wasm_bindgen]
pub fn wt_send_datagram(eid: u32, conn: u32, session_id: u64, data: &[u8]) -> bool {
    with_endpoint_mut(eid, |endpoint| {
        endpoint.send_datagram(conn, session_id, data)
    })
    .ok()
    .flatten()
    .unwrap_or(false)
}

#[wasm_bindgen]
pub fn wt_max_datagram_size(eid: u32, conn: u32, session_id: u64) -> f64 {
    with_endpoint_mut(eid, |endpoint| endpoint.max_datagram_size(conn, session_id))
        .ok()
        .flatten()
        .flatten()
        .map_or(-1.0, |size| size as f64)
}

#[wasm_bindgen]
pub fn wt_open_stream(eid: u32, conn: u32, session_id: u64, bidi: bool) -> i32 {
    with_endpoint_mut(eid, |endpoint| {
        endpoint.open_stream(conn, session_id, StreamKind::from_bidi(bidi))
    })
    .ok()
    .flatten()
    .unwrap_or(-1)
}

/// [`wt_open_stream`] for an open retrying while it waits for a slot
/// (`waitUntilAvailable`): its refusal was counted on the first try.
#[wasm_bindgen]
pub fn wt_retry_open_stream(eid: u32, conn: u32, session_id: u64, bidi: bool) -> i32 {
    with_endpoint_mut(eid, |endpoint| {
        endpoint.retry_open_stream(conn, session_id, StreamKind::from_bidi(bidi))
    })
    .ok()
    .flatten()
    .unwrap_or(-1)
}

#[wasm_bindgen]
pub fn wt_open_session(eid: u32, conn: u32) -> f64 {
    with_endpoint_mut(eid, |endpoint| endpoint.open_wt_session(conn) as f64)
        .ok()
        .flatten()
        .unwrap_or(-1.0)
}

#[wasm_bindgen]
pub fn wt_close_session(eid: u32, conn: u32, session_id: u64, code: u32, reason: &str) -> bool {
    with_endpoint_mut(eid, |endpoint| {
        endpoint.close_wt_session(conn, session_id, code, reason.as_bytes())
    })
    .ok()
    .flatten()
    .unwrap_or(false)
}

#[wasm_bindgen]
pub fn wt_drain_session(eid: u32, conn: u32, session_id: u64) -> bool {
    with_endpoint_mut(eid, |endpoint| endpoint.drain_wt_session(conn, session_id))
        .ok()
        .flatten()
        .unwrap_or(false)
}

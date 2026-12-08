//! WASM bridge server and client constructor bindings.

use super::*;

/// Create a server endpoint from one normalized JSON config object:
/// `{ addr, peerAddr, commonName, validityDays, notBeforeUnix, limits,
///    certPem?, keyPem? }`. When both PEMs are present the endpoint is built
/// atomically from them; otherwise a fresh P-256 cert is generated.
#[wasm_bindgen]
pub fn wt_new_server_with_options(config_json: &str) -> String {
    let parsed: serde_json::Value = match serde_json::from_str(config_json) {
        Ok(value) => value,
        Err(err) => {
            return serde_json::json!({ "error": format!("config json: {err}") }).to_string()
        }
    };
    let peer_addr = match parsed.get("peerAddr").and_then(|v| v.as_str()) {
        Some(peer_addr) => peer_addr,
        None => return serde_json::json!({ "error": "peerAddr missing" }).to_string(),
    };
    let common_name = parsed
        .get("commonName")
        .and_then(|v| v.as_str())
        .unwrap_or("localhost");
    let validity_days = parsed
        .get("validityDays")
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(14);
    let not_before_unix = match parse_options_unix_seconds(parsed.get("notBeforeUnix")) {
        Ok(value) => value,
        Err(error) => return serde_json::json!({ "error": error }).to_string(),
    };
    let peer = match peer_addr.parse() {
        Ok(peer) => peer,
        Err(err) => return serde_json::json!({ "error": format!("peer_addr: {err}") }).to_string(),
    };
    let limits = match parse_limits(&parsed) {
        Ok(limits) => limits,
        Err(err) => return serde_json::json!({ "error": err }).to_string(),
    };
    let rate_limits = match parse_rate_limits(&parsed) {
        Ok(rate_limits) => rate_limits,
        Err(err) => return serde_json::json!({ "error": err }).to_string(),
    };
    let enable_0rtt = parse_enable_0rtt(&parsed);
    let share_tickets = parse_share_process_0rtt_ticket_store(&parsed);
    let congestion = match parse_congestion_control(&parsed) {
        Ok(v) => v,
        Err(err) => return serde_json::json!({ "error": err }).to_string(),
    };
    let cert_pem = parsed.get("certPem").and_then(|v| v.as_str());
    let key_pem = parsed.get("keyPem").and_then(|v| v.as_str());
    let created = match (cert_pem, key_pem) {
        (Some(cert), Some(key)) => {
            WtEndpoint::new_with_pem_cert_with_limits_rate_limits_0rtt_ticket_share_and_cc(
                peer,
                cert,
                key,
                limits,
                rate_limits,
                enable_0rtt,
                share_tickets,
                congestion,
            )
        }
        (None, None) => {
            WtEndpoint::new_with_generated_cert_with_limits_rate_limits_0rtt_ticket_share_and_cc(
                peer,
                common_name,
                validity_days,
                not_before_unix,
                limits,
                rate_limits,
                enable_0rtt,
                share_tickets,
                congestion,
            )
        }
        _ => {
            return serde_json::json!({
                "error": "E_INVALID_ARGUMENT: certPem and keyPem must both be set or both omitted"
            })
            .to_string()
        }
    };
    match created {
        Ok((mut ep, hash)) => {
            apply_optional_wt_max_sessions(&mut ep, &parsed);
            ep.set_qpack_settings(parse_qpack_settings(&parsed));
            match register_endpoint(ep) {
                Ok(id) => serde_json::json!({ "eid": id, "hashBase64": hash }).to_string(),
                Err(error) => serde_json::json!({ "error": error }).to_string(),
            }
        }
        Err(err) => serde_json::json!({ "error": err }).to_string(),
    }
}

/// Create a production CLIENT endpoint that pins the server certificate by
/// SHA-256(DER) — `cert_hashes_base64` is a comma-separated list of base64
/// hashes (the `hashBase64` values handed out by `wt_new_server` /
/// `wt_generate_cert`). Returns JSON `{ "eid": <number> }` or `{ "error": ... }`.
/// Unlike `wt_new_endpoint`, the TLS handshake FAILS against any other cert.
#[wasm_bindgen]
pub fn wt_new_client(addr: &str, peer_addr: &str, cert_hashes_base64: &str) -> String {
    let _ = addr;
    let peer = match peer_addr.parse() {
        Ok(p) => p,
        Err(e) => return serde_json::json!({ "error": format!("peer_addr: {e}") }).to_string(),
    };
    let hashes = match crate::verify::PinnedCertVerifier::parse_hashes(cert_hashes_base64) {
        Ok(h) => h,
        Err(e) => return serde_json::json!({ "error": e }).to_string(),
    };
    match WtEndpoint::new_client_pinned_with_limits(peer, hashes, WasmLimits::default()) {
        Ok(ep) => match register_endpoint(ep) {
            Ok(id) => serde_json::json!({ "eid": id }).to_string(),
            Err(error) => serde_json::json!({ "error": error }).to_string(),
        },
        Err(e) => serde_json::json!({ "error": e }).to_string(),
    }
}

/// Create a pinned client endpoint from one normalized JSON config object:
/// `{ addr, peerAddr, certHashesBase64, limits }`.
#[wasm_bindgen]
pub fn wt_new_client_with_options(config_json: &str) -> String {
    let parsed: serde_json::Value = match serde_json::from_str(config_json) {
        Ok(value) => value,
        Err(err) => {
            return serde_json::json!({ "error": format!("config json: {err}") }).to_string()
        }
    };
    let peer_addr = match parsed.get("peerAddr").and_then(|v| v.as_str()) {
        Some(peer_addr) => peer_addr,
        None => return serde_json::json!({ "error": "peerAddr missing" }).to_string(),
    };
    let peer = match peer_addr.parse() {
        Ok(peer) => peer,
        Err(err) => return serde_json::json!({ "error": format!("peer_addr: {err}") }).to_string(),
    };
    let trust = match crate::verify::ClientTrust::from_config(&parsed) {
        Ok(trust) => trust,
        Err(err) => return serde_json::json!({ "error": err }).to_string(),
    };
    let limits = match parse_limits(&parsed) {
        Ok(limits) => limits,
        Err(err) => return serde_json::json!({ "error": err }).to_string(),
    };
    let rate_limits = match parse_rate_limits(&parsed) {
        Ok(rate_limits) => rate_limits,
        Err(err) => return serde_json::json!({ "error": err }).to_string(),
    };
    let enable_0rtt = parse_enable_0rtt(&parsed);
    let share_tickets = parse_share_process_0rtt_ticket_store(&parsed);
    let congestion = match parse_congestion_control(&parsed) {
        Ok(v) => v,
        Err(err) => return serde_json::json!({ "error": err }).to_string(),
    };
    match WtEndpoint::new_client_with_trust(
        peer,
        trust,
        limits,
        rate_limits,
        enable_0rtt,
        share_tickets,
        congestion,
    ) {
        Ok(mut ep) => {
            apply_optional_wt_max_sessions(&mut ep, &parsed);
            ep.set_qpack_settings(parse_qpack_settings(&parsed));
            match register_endpoint(ep) {
                Ok(id) => serde_json::json!({ "eid": id }).to_string(),
                Err(error) => serde_json::json!({ "error": error }).to_string(),
            }
        }
        Err(err) => serde_json::json!({ "error": err }).to_string(),
    }
}

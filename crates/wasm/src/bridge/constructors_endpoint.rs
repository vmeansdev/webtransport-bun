//! WASM bridge endpoint and certificate constructor bindings.

use super::*;

/// Create an endpoint. Returns the numeric eid on success, or 0 on a bad
/// address (0 is never a valid eid — allocation starts at 1).
///
/// SECURITY: a CLIENT endpoint (`is_server == false`) created here uses the
/// accept-any TLS verifier. That path is compiled ONLY when the `dev-insecure`
/// cargo feature is enabled (pkg/test builds). A production/dist build returns
/// 0 for `is_server == false`; callers must use `wt_new_client` (hash pinning).
/// Dist builds also set `RUSTFLAGS=--cfg wt_ship_production`, which
/// `compile_error!`s if combined with `--features dev-insecure`.
/// Server endpoints are always available.
#[wasm_bindgen]
pub fn wt_new_endpoint(is_server: bool, addr: &str, peer_addr: &str) -> u32 {
    // Never panic across the FFI: a wasm panic aborts and poisons REGISTRY for
    // every other live endpoint on the page.
    let (Ok(addr), Ok(peer)) = (addr.parse(), peer_addr.parse()) else {
        return 0;
    };
    if !is_server && !cfg!(feature = "dev-insecure") {
        // Accept-any client is not available in a production build.
        return 0;
    }
    let side = if is_server {
        Side::Server
    } else {
        Side::Client
    };
    let ep = match WtEndpoint::new_with_limits(side, addr, peer, WasmLimits::default()) {
        Ok(ep) => ep,
        Err(_) => return 0,
    };
    register_endpoint(ep).unwrap_or(0)
}

/// Create an endpoint from one normalized JSON config object:
/// `{ isServer, addr, peerAddr, limits }`.
#[wasm_bindgen]
pub fn wt_new_endpoint_with_options(config_json: &str) -> String {
    let parsed: serde_json::Value = match serde_json::from_str(config_json) {
        Ok(value) => value,
        Err(err) => {
            return serde_json::json!({ "error": format!("config json: {err}") }).to_string()
        }
    };
    let is_server = parsed
        .get("isServer")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let addr = match parsed.get("addr").and_then(|v| v.as_str()) {
        Some(addr) => addr,
        None => return serde_json::json!({ "error": "addr missing" }).to_string(),
    };
    let peer_addr = match parsed.get("peerAddr").and_then(|v| v.as_str()) {
        Some(peer_addr) => peer_addr,
        None => return serde_json::json!({ "error": "peerAddr missing" }).to_string(),
    };
    let (Ok(addr), Ok(peer)) = (addr.parse(), peer_addr.parse()) else {
        return serde_json::json!({ "error": "invalid addr or peerAddr" }).to_string();
    };
    let limits = match parse_limits(&parsed) {
        Ok(limits) => limits,
        Err(err) => return serde_json::json!({ "error": err }).to_string(),
    };
    let rate_limits = match parse_rate_limits(&parsed) {
        Ok(rate_limits) => rate_limits,
        Err(err) => return serde_json::json!({ "error": err }).to_string(),
    };
    if !is_server && !cfg!(feature = "dev-insecure") {
        // No pin and no CA roots is missing trust material, which is E_TLS on
        // both backends (docs/SPEC.md, TLS configuration refusals).
        return serde_json::json!({
            "error": "E_TLS: no certificate pin or CA roots configured, and this build has no accept-any client"
        })
        .to_string();
    }
    let enable_0rtt = parse_enable_0rtt(&parsed);
    let share_tickets = parse_share_process_0rtt_ticket_store(&parsed);
    let congestion = match parse_congestion_control(&parsed) {
        Ok(v) => v,
        Err(err) => return serde_json::json!({ "error": err }).to_string(),
    };
    let side = if is_server {
        Side::Server
    } else {
        Side::Client
    };
    let options = EndpointOptions {
        limits,
        rate_limits,
        enable_0rtt,
        share_process_0rtt_ticket_store: share_tickets,
        congestion_control: congestion,
    };
    let mut ep = match WtEndpoint::with_options(side, addr, peer, options) {
        Ok(ep) => ep,
        Err(err) => return serde_json::json!({ "error": err }).to_string(),
    };
    apply_optional_wt_max_sessions(&mut ep, &parsed);
    ep.set_qpack_settings(parse_qpack_settings(&parsed));
    match register_endpoint(ep) {
        Ok(id) => serde_json::json!({ "eid": id }).to_string(),
        Err(error) => serde_json::json!({ "error": error }).to_string(),
    }
}

/// Generate a self-signed P-256 cert. Returns JSON:
/// `{ "certPem": ..., "keyPem": ..., "certDerBase64": ..., "hashBase64": ... }`
/// where `hashBase64` is the `serverCertificateHashes` value (SHA-256 of DER).
#[wasm_bindgen]
pub fn wt_generate_cert(common_name: &str, validity_days: u32, not_before_unix: f64) -> String {
    let not_before_unix = match parse_unix_seconds(not_before_unix) {
        Ok(value) => value,
        Err(error) => return serde_json::json!({ "error": error }).to_string(),
    };
    match crate::cert::generate(common_name, validity_days, not_before_unix) {
        Ok(g) => {
            use base64::Engine as _;
            let der_b64 = base64::engine::general_purpose::STANDARD.encode(&g.cert_der);
            let hash = crate::cert::sha256_base64(&g.cert_der);
            serde_json::json!({
                "certPem": g.cert_pem,
                "keyPem": g.key_pem,
                "certDerBase64": der_b64,
                "hashBase64": hash,
            })
            .to_string()
        }
        Err(e) => serde_json::json!({ "error": e }).to_string(),
    }
}

/// TEST/DEV ONLY: generate a P-256 leaf issued by a throwaway CA, so the
/// `caPem` client trust path can be exercised against a real chain. Returns
/// JSON `{ "caPem": ..., "certPem": ..., "keyPem": ..., "hashBase64": ... }`.
///
/// Compiled only under `dev-insecure`, exactly like the accept-any client: a
/// shipped (`wasm-dist`) artifact does not export this at all.
#[cfg(feature = "dev-insecure")]
#[wasm_bindgen]
pub fn wt_generate_ca_signed_cert_for_test(
    common_name: &str,
    validity_days: u32,
    not_before_unix: f64,
) -> String {
    let not_before_unix = match parse_unix_seconds(not_before_unix) {
        Ok(value) => value,
        Err(error) => return serde_json::json!({ "error": error }).to_string(),
    };
    match crate::cert::generate_ca_signed(common_name, validity_days, not_before_unix) {
        Ok(chain) => serde_json::json!({
            "caPem": chain.ca_pem,
            "certPem": chain.leaf.cert_pem,
            "keyPem": chain.leaf.key_pem,
            "hashBase64": crate::cert::sha256_base64(&chain.leaf.cert_der),
        })
        .to_string(),
        Err(e) => serde_json::json!({ "error": e }).to_string(),
    }
}

/// Create a server endpoint with a freshly generated P-256 cert. Returns JSON:
/// `{ "eid": <number>, "hashBase64": ... }` for the client's serverCertificateHashes.
#[wasm_bindgen]
pub fn wt_new_server(
    addr: &str,
    peer_addr: &str,
    common_name: &str,
    validity_days: u32,
    not_before_unix: f64,
) -> String {
    let _ = addr;
    let peer = match peer_addr.parse() {
        Ok(p) => p,
        Err(e) => return serde_json::json!({ "error": format!("peer_addr: {e}") }).to_string(),
    };
    let not_before_unix = match parse_unix_seconds(not_before_unix) {
        Ok(value) => value,
        Err(error) => return serde_json::json!({ "error": error }).to_string(),
    };
    match WtEndpoint::new_with_generated_cert_with_limits(
        peer,
        common_name,
        validity_days,
        not_before_unix,
        WasmLimits::default(),
    ) {
        Ok((ep, hash)) => match register_endpoint(ep) {
            Ok(id) => serde_json::json!({ "eid": id, "hashBase64": hash }).to_string(),
            Err(error) => serde_json::json!({ "error": error }).to_string(),
        },
        Err(e) => serde_json::json!({ "error": e }).to_string(),
    }
}

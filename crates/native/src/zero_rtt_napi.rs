//! N-API exports of the 0-RTT ticket vault.

use crate::client::ClientTrust;
use crate::error::{WtError, WtResult};
use crate::napi_error::throw;
use crate::options_json::{client_options_from_json, client_trust};
use crate::zero_rtt::{export_vault, import_vault};
use napi::Env;
use napi_derive::napi;

fn trust_from_json(opts_json: &str) -> WtResult<ClientTrust> {
    client_options_from_json(opts_json).and_then(|opts| client_trust(&opts))
}

/// Drain in-memory 0-RTT tickets for a client identity (optionally one
/// server) into an opaque process-local vault. Returns the vault token, or
/// null when there is nothing to export. Tokens are NOT durable: they refer
/// to live ticket values inside this process and mean nothing after restart.
#[napi]
pub fn export_zero_rtt_vault(
    env: Env,
    opts_json: String,
    server_name: Option<String>,
) -> napi::Result<Option<String>> {
    crate::panic_guard::catch_panic(|| {
        let trust = trust_from_json(&opts_json)?;
        export_vault(&crate::host::engine().zero_rtt, &trust, server_name).map_err(WtError::exact)
    })
    .map_err(|refusal| throw(env, refusal))
}

/// Import a previously exported vault into a client identity's ticket store.
/// Consumes the token; returns false when the token is unknown or already
/// used.
#[napi]
pub fn import_zero_rtt_vault(env: Env, opts_json: String, token: String) -> napi::Result<bool> {
    crate::panic_guard::catch_panic(|| {
        let trust = trust_from_json(&opts_json)?;
        import_vault(&crate::host::engine().zero_rtt, &trust, &token).map_err(WtError::exact)
    })
    .map_err(|refusal| throw(env, refusal))
}

#[cfg(test)]
#[test]
fn the_vault_refuses_mixed_trust() {
    let opts = serde_json::json!({
        "tls": { "insecureSkipVerify": true },
        "serverCertificateHashes": [{ "algorithm": "sha-256", "value": vec![7u8; 32] }],
    });
    let refused = trust_from_json(&opts.to_string()).expect_err("mixed trust");
    assert_eq!(
        refused.to_string(),
        "E_INVALID_ARGUMENT: serverCertificateHashes and tls.insecureSkipVerify are mutually exclusive"
    );
}

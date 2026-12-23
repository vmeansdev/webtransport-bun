//! The `connect()` options object, and the fields a server shares with it.

use super::{
    array_field, bool_field, invalid_argument, limits_from_value, object_field, string_field,
};
use crate::client::{
    ClientConfig, ClientTimeouts, ClientTrust, CongestionControlMode, MAX_QPACK_TABLE_CAPACITY,
    QPACK_DYNAMIC_PRESET_CAPACITY,
};
use crate::error::{WtCode, WtError, WtResult};
use crate::limits::Limits;

/// The connect options JSON, parsed once for every reader.
pub(crate) fn client_options_from_json(opts_json: &str) -> WtResult<serde_json::Value> {
    serde_json::from_str(opts_json)
        .map_err(|e| WtError::exact(format!("E_INTERNAL: invalid client options JSON: {e}")))
}

/// The client's `limits`, and the timeouts read from the same object with the
/// client's own defaults.
pub(crate) fn client_limits(opts: &serde_json::Value) -> WtResult<(Limits, ClientTimeouts)> {
    let Some(given) = opts.get("limits") else {
        return Ok(Default::default());
    };
    let limits = limits_from_value(given)?;
    // In range already, so an unreadable field is an absent one.
    let field = |key: &str| given.get(key).and_then(serde_json::Value::as_u64);
    let timeouts = ClientTimeouts::new(
        field("handshakeTimeoutMs"),
        field("idleTimeoutMs"),
        field("keepAliveIntervalMs"),
    );
    Ok((limits, timeouts))
}

pub(crate) fn client_config(opts: &serde_json::Value) -> WtResult<ClientConfig> {
    let (limits, timeouts) = client_limits(opts)?;
    let trust = client_trust(opts)?;
    let server_name = match object_field(opts, "tls")? {
        Some(tls) => string_field(tls, "tls.serverName")?.filter(|s| !s.is_empty()),
        None => None,
    };
    let config = ClientConfig {
        limits,
        timeouts,
        trust,
        server_name: server_name.map(String::from),
        allow_pooling: bool_field(opts, "allowPooling")?,
        require_unreliable: bool_field(opts, "requireUnreliable")?,
        enable_0rtt: bool_field(opts, "enable0Rtt")?,
        qpack_max_table_capacity: qpack_max_table_capacity(opts)?,
        congestion_control: congestion_control(opts)?,
    };
    config.validate()?;
    Ok(config)
}

/// An unknown name is a malformed argument, worded as the facade words it.
pub(crate) fn congestion_control(opts: &serde_json::Value) -> WtResult<CongestionControlMode> {
    match opts
        .get("congestionControl")
        .and_then(|v| v.as_str())
        .unwrap_or("default")
    {
        "default" => Ok(CongestionControlMode::Default),
        "throughput" => Ok(CongestionControlMode::Throughput),
        "low-latency" => Ok(CongestionControlMode::LowLatency),
        other => Err(invalid_argument(format!(
            "congestionControl must be \"default\", \"throughput\", or \"low-latency\", got \"{other}\""
        ))),
    }
}

/// Resolve the QPACK dynamic-table capacity to advertise from server/client
/// options. `qpackMaxTableCapacity` (a number) wins when present — including an
/// explicit `0` to force static-only — otherwise the `enableDynamicQpack`
/// boolean expands to the preset. Absent both, the result is `0` (static-only,
/// unchanged wire behavior). The value is clamped to
/// [`MAX_QPACK_TABLE_CAPACITY`]. `qpackBlockedStreams` is intentionally not a
/// settable option: the fork always advertises zero.
///
/// The public facade rejects null. At the internal JSON boundary null
/// means omitted. Any other supplied value must be a nonnegative integer
/// so a malformed request cannot silently select the dynamic preset.
pub(crate) fn qpack_max_table_capacity(opts: &serde_json::Value) -> WtResult<u64> {
    match opts.get("qpackMaxTableCapacity") {
        Some(serde_json::Value::Null) | None => {}
        Some(value) => {
            let n = value.as_u64().ok_or_else(|| {
                invalid_argument("qpackMaxTableCapacity must be a non-negative integer")
            })?;
            return Ok(n.min(MAX_QPACK_TABLE_CAPACITY));
        }
    }

    if bool_field(opts, "enableDynamicQpack")? {
        return Ok(QPACK_DYNAMIC_PRESET_CAPACITY);
    }

    Ok(0)
}

/// Two trust inputs together are a malformed request, refused in the
/// facade's order and words: honouring one would silently drop the other
/// (skipping verification drops a CA or a pin, a CA chain drops a pin).
pub(crate) fn client_trust(opts: &serde_json::Value) -> WtResult<ClientTrust> {
    let exclusive = |pair: &str| invalid_argument(format!("{pair} are mutually exclusive"));
    let (insecure_skip_verify, ca_pem) = match object_field(opts, "tls")? {
        Some(tls) => (
            bool_field(tls, "tls.insecureSkipVerify")?,
            string_field(tls, "tls.caPem")?
                .filter(|s| !s.is_empty())
                .map(String::from),
        ),
        None => (false, None),
    };
    if insecure_skip_verify && ca_pem.is_some() {
        return Err(exclusive("tls.caPem and tls.insecureSkipVerify"));
    }
    let pinned_hashes = certificate_hashes(opts)?;
    match (insecure_skip_verify, ca_pem, pinned_hashes.is_empty()) {
        (_, Some(_), false) => Err(exclusive("serverCertificateHashes and tls.caPem")),
        (true, _, false) => Err(exclusive(
            "serverCertificateHashes and tls.insecureSkipVerify",
        )),
        (false, None, false) => Ok(ClientTrust::Pinned(pinned_hashes)),
        (true, _, true) => Ok(ClientTrust::Insecure),
        (false, Some(pem), true) => Ok(ClientTrust::CaRoots(pem)),
        (false, None, true) => Ok(ClientTrust::Platform),
    }
}

/// An algorithm other than SHA-256 is one the client cannot pin with
/// (`E_UNSUPPORTED_ARGUMENT`); an entry of the wrong shape or length is
/// malformed (`E_INVALID_ARGUMENT`). The codes and the order of the checks
/// match the facade's validator; the messages name the JSON byte array the
/// addon receives instead of the facade's BufferSource.
fn certificate_hashes(opts: &serde_json::Value) -> WtResult<Vec<[u8; 32]>> {
    let malformed = |detail: &str| invalid_argument(format!("serverCertificateHashes {detail}"));
    let mut out = Vec::new();
    for entry in array_field(opts, "serverCertificateHashes")? {
        let algorithm = entry
            .get("algorithm")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if algorithm != "sha-256" {
            return Err(WtError::new(
                WtCode::EUnsupportedArgument,
                format!(
                    "serverCertificateHashes only supports algorithm \"sha-256\", got \"{algorithm}\""
                ),
            ));
        }
        let value = entry
            .get("value")
            .and_then(|v| v.as_array())
            .ok_or_else(|| malformed("entry value must be a byte-array"))?;
        if value.len() != 32 {
            return Err(malformed("value must be 32-byte SHA-256"));
        }
        let mut pin = [0u8; 32];
        for (i, entry) in value.iter().enumerate() {
            pin[i] = entry
                .as_u64()
                .and_then(|v| u8::try_from(v).ok())
                .ok_or_else(|| malformed("entry value must be a byte-array"))?;
        }
        out.push(pin);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;

//! The `createServer()` options.

use super::server_tls::tls_from_json;
use super::{
    bool_field, congestion_control, invalid_argument, limits_from_json, object_field,
    qpack_max_table_capacity, rate_limits_from_json,
};
use crate::egress_pacer::PacerConfig;
use crate::error::WtResult;
use crate::quic_lb::QuicLbConfig;
use crate::reuseport_steering::ReusePortSteering;
use crate::server_config::ServerConfig;
use crate::server_spawn::{EarlyData, PortSharing};
use serde_json::Value;

/// The `ServerHandle` constructor arguments a configuration is read from.
#[derive(Clone, Copy)]
pub(crate) struct ServerArgs<'a> {
    pub(crate) host: &'a str,
    pub(crate) port: u32,
    pub(crate) debug: bool,
    pub(crate) options: &'a str,
    pub(crate) limits: &'a str,
    pub(crate) rate_limits: &'a str,
    pub(crate) tls: &'a str,
}

pub(crate) fn server_config(args: ServerArgs) -> WtResult<ServerConfig> {
    let options: Value = serde_json::from_str(args.options)
        .map_err(|e| invalid_argument(format!("invalid server options JSON: {e}")))?;
    if !options.is_object() {
        return Err(invalid_argument("server options must be an object"));
    }
    let port = u16::try_from(args.port).map_err(|_| {
        invalid_argument(format!(
            "port must be an integer from 0 to 65535, got {}",
            args.port
        ))
    })?;
    let congestion_control = congestion_control(&options)?;
    let early_data = EarlyData::from_options(
        bool_field(&options, "enable0Rtt")?,
        bool_field(&options, "allowEarlySession")?,
    )
    .map_err(invalid_argument)?;
    let qpack_max_table_capacity = qpack_max_table_capacity(&options)?;
    let quic_lb = quic_lb(&options)?;
    let config = ServerConfig {
        host: args.host.to_string(),
        port,
        congestion_control,
        early_data,
        qpack_max_table_capacity,
        sharing: port_sharing(&options)?,
        quic_lb,
        egress_pacer: egress_pacer(&options)?,
        limits: limits_from_json(args.limits)?,
        rate_limits: rate_limits_from_json(args.rate_limits)?,
        tls: tls_from_json(args.tls)?,
        debug: args.debug,
    };
    config.validate()?;
    Ok(config)
}

fn port_sharing(options: &Value) -> WtResult<PortSharing> {
    let steering = steering(options)?;
    let reuse_port = bool_field(options, "reusePort")?;
    if reuse_port {
        return Ok(PortSharing::ReusePort { steering });
    }
    match steering {
        None => Ok(PortSharing::Exclusive),
        Some(steering) => {
            // A platform without steering says so before asking for reusePort.
            steering.validate()?;
            Err(invalid_argument(
                "reusePortSteering requires reusePort: true",
            ))
        }
    }
}

fn steering(options: &Value) -> WtResult<Option<ReusePortSteering>> {
    let Some(value) = options.get("reusePortSteering") else {
        return Ok(None);
    };
    let Some(obj) = value.as_object() else {
        return Err(invalid_argument("reusePortSteering must be an object"));
    };
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "sockArrayPinPath" | "key" | "attachProgPinPath"
        ) {
            return Err(invalid_argument(format!(
                "reusePortSteering has unknown field '{key}'"
            )));
        }
    }
    let sock_array_pin_path = obj
        .get("sockArrayPinPath")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid_argument("reusePortSteering.sockArrayPinPath must be a string"))?;
    let key = obj
        .get("key")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| invalid_argument("reusePortSteering.key must be a non-negative integer"))?;
    if key > u32::MAX as u64 {
        return Err(invalid_argument(
            "reusePortSteering.key must fit in 32 bits",
        ));
    }
    let attach_prog_pin_path = match obj.get("attachProgPinPath") {
        None => None,
        Some(v) => {
            let path = v.as_str().ok_or_else(|| {
                invalid_argument("reusePortSteering.attachProgPinPath must be a string")
            })?;
            Some(path.to_string())
        }
    };
    Ok(Some(ReusePortSteering {
        sock_array_pin_path: sock_array_pin_path.to_string(),
        key: key as u32,
        attach_prog_pin_path,
    }))
}

/// Absent (or `null`) means quinn's default CIDs. Present means every field is
/// checked here: nothing is defaulted except `configRotation`, because a
/// balancer that guesses a length decodes a different layout than the server
/// writes.
fn quic_lb(options: &Value) -> WtResult<Option<QuicLbConfig>> {
    let Some(table) = object_field(options, "quicLb")? else {
        return Ok(None);
    };

    let server_id_raw = table
        .get("serverId")
        .and_then(|v| v.as_array())
        .ok_or_else(|| invalid_argument("quicLb.serverId must be an array of octets"))?;
    let mut server_id = Vec::with_capacity(server_id_raw.len());
    for (i, octet) in server_id_raw.iter().enumerate() {
        let value = octet
            .as_u64()
            .filter(|v| *v <= u64::from(u8::MAX))
            .ok_or_else(|| {
                invalid_argument(format!("quicLb.serverId[{i}] must be an integer in 0-255"))
            })?;
        server_id.push(value as u8);
    }

    let nonce_len = table
        .get("nonceLen")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| {
            invalid_argument(
                "quicLb.nonceLen is required: a balancer decodes the nonce by \
                 configured length, never from the wire",
            )
        })?;
    let nonce_len = usize::try_from(nonce_len)
        .map_err(|_| invalid_argument(format!("quicLb.nonceLen is out of range: {nonce_len}")))?;

    let config_rotation = match table.get("configRotation") {
        None | Some(Value::Null) => 0u8,
        Some(value) => value
            .as_u64()
            .and_then(|v| u8::try_from(v).ok())
            .ok_or_else(|| invalid_argument("quicLb.configRotation must be an integer in 0-6"))?,
    };

    QuicLbConfig::new(server_id, nonce_len, config_rotation)
        .map(Some)
        .map_err(invalid_argument)
}

/// Whether the process can take this configuration is checked when the server
/// starts: the first one wins.
fn egress_pacer(options: &Value) -> WtResult<Option<PacerConfig>> {
    let Some(pacer) = object_field(options, "egressPacer")? else {
        return Ok(None);
    };
    let field = |key: &str| pacer.get(key).and_then(Value::as_u64);
    crate::egress_pacer::option_config(field("pps"), field("clump"), field("queueMs"))
        .map(Some)
        .map_err(invalid_argument)
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;

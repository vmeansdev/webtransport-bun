//! Typed reads of the options JSON a JavaScript caller sends.
//!
//! An absent field, or a JSON `null`, is an omitted option. A present field of
//! another type is refused: read as omitted, it would silently drop what the
//! caller asked for.

mod client;
mod limits;
mod server;
mod server_tls;

pub(crate) use client::{
    client_config, client_limits, client_options_from_json, client_trust, congestion_control,
    qpack_max_table_capacity,
};
pub(crate) use limits::{limits_from_json, limits_from_value, rate_limits_from_json};
pub(crate) use server::{ServerArgs, server_config};
pub(crate) use server_tls::{sni_certs_from_json, tls_update_from_json, unknown_sni_policy};

use crate::error::{WtCode, WtError, WtResult};
use serde_json::Value;

pub(crate) fn invalid_argument(detail: impl std::fmt::Display) -> WtError {
    WtError::new(WtCode::EInvalidArgument, detail.to_string())
}

/// The field a dotted `path` names in `object`, which holds its last segment.
fn present<'a>(object: &'a Value, path: &str) -> Option<&'a Value> {
    let key = path.rsplit('.').next().unwrap_or(path);
    object.get(key).filter(|value| !value.is_null())
}

/// A boolean option, `false` when omitted.
pub(crate) fn bool_field(object: &Value, path: &str) -> WtResult<bool> {
    present(object, path).map_or(Ok(false), |value| {
        value
            .as_bool()
            .ok_or_else(|| invalid_argument(format!("{path} must be a boolean")))
    })
}

pub(crate) fn string_field<'a>(object: &'a Value, path: &str) -> WtResult<Option<&'a str>> {
    present(object, path)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| invalid_argument(format!("{path} must be a string")))
        })
        .transpose()
}

pub(crate) fn object_field<'a>(object: &'a Value, path: &str) -> WtResult<Option<&'a Value>> {
    present(object, path)
        .map(|value| {
            value
                .is_object()
                .then_some(value)
                .ok_or_else(|| invalid_argument(format!("{path} must be an object")))
        })
        .transpose()
}

pub(crate) fn array_field<'a>(object: &'a Value, path: &str) -> WtResult<&'a [Value]> {
    present(object, path).map_or(Ok(&[]), |value| {
        value
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| invalid_argument(format!("{path} must be an array")))
    })
}

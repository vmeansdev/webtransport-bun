//! CID-steered SO_REUSEPORT groups: insert this instance's bound socket into a
//! pinned `BPF_MAP_TYPE_REUSEPORT_SOCKARRAY` and optionally attach the pinned
//! `sk_reuseport` program to the group.
//!
//! This is the third deployment hook (after `reusePort` and `quicLb`): the
//! socket fd never leaves the addon, so without this nothing can wire the
//! kernel's CID steering to it (examples/quic-lb/README.md documents the gap).
//! Everything here is fail-closed on purpose — a steering misconfiguration
//! must fail server startup, never silently fall back to 4-tuple hashing,
//! because a hash-steered group looks healthy while measuring (or serving)
//! the wrong deployment.
//!
//! Kernel semantics this leans on (verified against the bench rig):
//! - the sockarray entry is auto-removed when the socket closes, so rebind
//!   after close needs no explicit delete (a fast close→rebind can race the
//!   removal and see `EEXIST`; callers treat that like `AddrInUse`);
//! - `SO_ATTACH_REUSEPORT_EBPF` stores the program on the *group*, covering
//!   sockets that join later and surviving the attaching socket's death while
//!   any member lives;
//! - attach/insert ordering is therefore free: a lookup miss in the program
//!   falls back to `SK_PASS` (kernel hash) until the slot is populated.

/// One instance's steering wiring, resolved at bind time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReusePortSteering {
    /// Pinned `BPF_MAP_TYPE_REUSEPORT_SOCKARRAY` (bpffs path).
    pub sock_array_pin_path: String,
    /// This instance's slot — by convention equal to the numeric QUIC-LB
    /// server id, and the same value the steering program's
    /// `slot_by_server_id` map resolves to.
    pub key: u32,
    /// Pinned `sk_reuseport` program to attach to the group. Exactly one
    /// instance per group passes this.
    pub attach_prog_pin_path: Option<String>,
}

/// Rejection message for `reusePortSteering` on non-Linux builds.
pub(crate) const STEERING_UNSUPPORTED: &str =
    "reusePortSteering requires Linux (BPF reuseport sockarrays); \
     this platform does not provide them";

pub(crate) const fn steering_supported() -> bool {
    cfg!(target_os = "linux")
}

#[cfg(target_os = "linux")]
mod imp;

/// Wires one bound `SO_REUSEPORT` socket into the steering group: inserts it
/// at `key` in the pinned sockarray (`BPF_NOEXIST`) and, when
/// `attach_prog_pin_path` is set, attaches the pinned program to the group.
#[cfg(target_os = "linux")]
pub(crate) fn install(
    socket: &std::net::UdpSocket,
    steering: &ReusePortSteering,
) -> Result<(), String> {
    imp::install(socket, steering)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn install(
    _socket: &std::net::UdpSocket,
    _steering: &ReusePortSteering,
) -> Result<(), String> {
    Err(STEERING_UNSUPPORTED.to_string())
}

/// Parses the `reusePortSteering` option object. `Ok(None)` when absent.
/// Shape errors here; the platform/reusePort/quicLb cross-checks live at the
/// napi layer beside the other bind-option refusals.
pub(crate) fn parse_steering_options(
    opts: &serde_json::Value,
) -> Result<Option<ReusePortSteering>, String> {
    let Some(value) = opts.get("reusePortSteering") else {
        return Ok(None);
    };
    let Some(obj) = value.as_object() else {
        return Err("reusePortSteering must be an object".to_string());
    };
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "sockArrayPinPath" | "key" | "attachProgPinPath"
        ) {
            return Err(format!("reusePortSteering has unknown field '{key}'"));
        }
    }
    let sock_array_pin_path = obj
        .get("sockArrayPinPath")
        .and_then(|v| v.as_str())
        .ok_or("reusePortSteering.sockArrayPinPath must be a string")?;
    if !sock_array_pin_path.starts_with('/') {
        return Err(
            "reusePortSteering.sockArrayPinPath must be an absolute bpffs path".to_string(),
        );
    }
    let key = obj
        .get("key")
        .and_then(|v| v.as_u64())
        .ok_or("reusePortSteering.key must be a non-negative integer")?;
    if key > u32::MAX as u64 {
        return Err("reusePortSteering.key must fit in 32 bits".to_string());
    }
    let attach_prog_pin_path = match obj.get("attachProgPinPath") {
        None => None,
        Some(v) => {
            let path = v
                .as_str()
                .ok_or("reusePortSteering.attachProgPinPath must be a string")?;
            if !path.starts_with('/') {
                return Err(
                    "reusePortSteering.attachProgPinPath must be an absolute bpffs path"
                        .to_string(),
                );
            }
            Some(path.to_string())
        }
    };
    Ok(Some(ReusePortSteering {
        sock_array_pin_path: sock_array_pin_path.to_string(),
        key: key as u32,
        attach_prog_pin_path,
    }))
}

#[cfg(test)]
#[path = "reuseport_steering_tests.rs"]
mod tests;

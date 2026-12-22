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

use crate::error::{WtCode, WtError, WtResult};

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
pub(crate) const STEERING_UNSUPPORTED: &str = "reusePortSteering requires Linux (BPF reuseport sockarrays); \
     this platform does not provide them";

pub(crate) const fn steering_supported() -> bool {
    cfg!(target_os = "linux")
}

impl ReusePortSteering {
    pub(crate) fn validate(&self) -> WtResult<()> {
        if !steering_supported() {
            return Err(WtError::new(
                WtCode::EUnsupportedArgument,
                STEERING_UNSUPPORTED.to_string(),
            ));
        }
        for (name, path) in [
            ("sockArrayPinPath", Some(&self.sock_array_pin_path)),
            ("attachProgPinPath", self.attach_prog_pin_path.as_ref()),
        ] {
            if path.is_some_and(|path| !path.starts_with('/')) {
                return Err(WtError::new(
                    WtCode::EInvalidArgument,
                    format!("reusePortSteering.{name} must be an absolute bpffs path"),
                ));
            }
        }
        Ok(())
    }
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

#[cfg(test)]
#[path = "reuseport_steering_tests.rs"]
mod tests;

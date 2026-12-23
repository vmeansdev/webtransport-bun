//! Which send errors cost one datagram and which end the batched socket.

use std::io;

// Linux EIO. libc exposes the value on every supported target, but this
// helper is also compiled by non-Linux unit tests where libc is not imported.
#[cfg(any(target_os = "linux", test))]
pub(super) const EIO_RAW_OS_ERROR: i32 = 5;
/// A datagram larger than the path or the socket allows. quinn's MTU probes
/// meet it, and quinn-udp counts it as a lost packet, not a failed socket.
#[cfg(unix)]
pub(super) const EMSGSIZE_RAW_OS_ERROR: i32 = libc::EMSGSIZE;
#[cfg(windows)]
pub(super) const EMSGSIZE_RAW_OS_ERROR: i32 = 10040; // WSAEMSGSIZE

pub(super) fn is_oversized(error: &io::Error) -> bool {
    error.raw_os_error() == Some(EMSGSIZE_RAW_OS_ERROR)
}

/// Kernel buffers exhausted for the moment.
#[cfg(unix)]
pub(super) const ENOBUFS_RAW_OS_ERROR: i32 = libc::ENOBUFS;
#[cfg(windows)]
pub(super) const ENOBUFS_RAW_OS_ERROR: i32 = 10055; // WSAENOBUFS

/// A packet filter refused this datagram (an iptables or nftables REJECT, a
/// BPF cgroup hook): Linux reports EPERM, Windows WSAEACCES.
#[cfg(unix)]
const EPERM_RAW_OS_ERROR: i32 = libc::EPERM;
#[cfg(windows)]
const EPERM_RAW_OS_ERROR: i32 = 10013; // WSAEACCES

/// The kernel would not take this datagram's arguments (a source address or
/// control message the route rejects). A GSO batch refused this way goes to
/// the one-at-a-time fallback first; EINVAL there drops only that segment.
#[cfg(unix)]
const EINVAL_RAW_OS_ERROR: i32 = libc::EINVAL;
#[cfg(windows)]
const EINVAL_RAW_OS_ERROR: i32 = 10022; // WSAEINVAL

/// A refusal that says nothing about the socket: buffer pressure, a peer or
/// route an ICMP error reported unreachable, a packet filter, or arguments
/// the kernel would not take for this one datagram. quinn-udp logs these and
/// treats the packet as lost; retransmission and timeouts recover it. Every
/// other error still ends the endpoint.
pub(super) fn is_transient(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(ENOBUFS_RAW_OS_ERROR | EPERM_RAW_OS_ERROR | EINVAL_RAW_OS_ERROR)
    ) || matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkUnreachable
    )
}

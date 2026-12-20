//! Priority bypass: try a reflector send directly on the socket, else hand it
//! to the flusher ring.

use super::*;

#[cfg_attr(
    not(any(target_os = "linux", test)),
    expect(
        dead_code,
        reason = "off Linux the priority send always falls back, so only GsoFallback is built; dispatch still handles every outcome"
    )
)]
pub(super) enum PrioritySend {
    Sent,
    WouldBlock,
    GsoFallback,
    /// Refused as too large: skipped, as a lost packet.
    Oversized,
    /// Refused by a transient error: skipped, as a lost packet.
    TransientDropped,
    Error(io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RingEnqueue {
    Accepted,
    Full,
    Disconnected,
}

pub(super) fn dispatch_priority_or_ring<D, Q, R, C, B>(
    has_priority: bool,
    direct: D,
    enqueue: Q,
    restore: R,
    clear: C,
    block: B,
) -> io::Result<()>
where
    D: FnOnce() -> PrioritySend,
    Q: FnOnce() -> RingEnqueue,
    R: FnOnce(),
    C: FnOnce(),
    B: FnOnce(),
{
    let mut restored = false;
    if has_priority {
        match direct() {
            PrioritySend::Sent => {
                crate::datagram_reflector::record_ring_bypassed();
                return Ok(());
            }
            PrioritySend::WouldBlock => {
                crate::datagram_reflector::record_ring_direct_blocked();
                restore();
                restored = true;
            }
            PrioritySend::GsoFallback => {
                crate::datagram_reflector::record_ring_gso_fallback();
                restore();
                restored = true;
            }
            PrioritySend::Oversized => return Ok(()),
            PrioritySend::TransientDropped => return Ok(()),
            PrioritySend::Error(error) => {
                crate::datagram_reflector::record_ring_direct_error();
                return Err(error);
            }
        }
    }
    match enqueue() {
        RingEnqueue::Accepted => {
            if restored {
                clear();
            }
            Ok(())
        }
        RingEnqueue::Full => {
            block();
            Err(io::ErrorKind::WouldBlock.into())
        }
        RingEnqueue::Disconnected => {
            if restored {
                clear();
            }
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "UDP flusher disconnected",
            ))
        }
    }
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn classify_priority_send<F>(
    segment_size: Option<usize>,
    contents_len: usize,
    send: F,
) -> PrioritySend
where
    F: FnOnce() -> io::Result<usize>,
{
    if segment_size.is_some_and(|segment| segment < contents_len) {
        return PrioritySend::GsoFallback;
    }
    match send() {
        Ok(sent) if sent == contents_len => PrioritySend::Sent,
        Ok(_) => PrioritySend::Error(io::Error::new(
            io::ErrorKind::WriteZero,
            "reflector ring bypass sent a partial UDP datagram",
        )),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => PrioritySend::WouldBlock,
        Err(error) if is_oversized(&error) => {
            OVERSIZED.fetch_add(1, Ordering::Relaxed);
            PrioritySend::Oversized
        }
        Err(error) if is_transient(&error) => {
            TRANSIENT_DROPPED.fetch_add(1, Ordering::Relaxed);
            PrioritySend::TransientDropped
        }
        Err(error) => PrioritySend::Error(error),
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn try_send_priority(
    _socket: &std::net::UdpSocket,
    _transmit: &Transmit<'_>,
) -> PrioritySend {
    PrioritySend::GsoFallback
}

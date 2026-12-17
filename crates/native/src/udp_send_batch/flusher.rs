//! Priority bypass dispatch, flusher loop, and fallback send path.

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

/// Drain the ring: block for the first transmit, gather more for at most
/// `wait` or until the batch is full, flush the lot, then release any driver
/// the full ring parked.
pub(super) fn flusher_loop(
    rx: Receiver<QueuedTransmit>,
    socket: std::net::UdpSocket,
    batch: usize,
    wait: Duration,
    backpressure: &Backpressure,
) {
    let state = match wtransport::quinn::udp::UdpSocketState::new((&socket).into()) {
        Ok(state) => state,
        Err(error) => {
            backpressure.fail(error);
            return;
        }
    };
    run_flusher(rx, batch, wait, backpressure, |pending| {
        flush(&socket, &state, pending, backpressure)
    });
}

pub(super) fn run_flusher<F>(
    rx: Receiver<QueuedTransmit>,
    batch: usize,
    wait: Duration,
    backpressure: &Backpressure,
    mut flush_batch: F,
) where
    F: FnMut(&[QueuedTransmit]) -> io::Result<()>,
{
    let mut pending: Vec<QueuedTransmit> = Vec::with_capacity(batch);
    loop {
        if backpressure.check().is_err() {
            return;
        }
        let mut first = match rx.recv_timeout(CONTROL_POLL) {
            Ok(first) => first,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                backpressure.fail(io::ErrorKind::BrokenPipe.into());
                return;
            }
        };
        first.dequeued();
        pending.push(first);
        let deadline = Instant::now() + wait;
        while pending.len() < batch {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let next = if remaining.is_zero() {
                rx.try_recv().ok()
            } else {
                rx.recv_timeout(remaining.min(CONTROL_POLL)).ok()
            };
            match next {
                Some(mut next) => {
                    next.dequeued();
                    pending.push(next);
                }
                None => break,
            }
        }
        MAX_BATCH_SEEN.fetch_max(pending.len() as u64, Ordering::Relaxed);
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| flush_batch(&pending)))
                .unwrap_or_else(|_| Err(io::Error::other("UDP flusher panicked")));
        if let Err(error) = outcome {
            // Publish the terminal disposition before either accepted storage
            // owner (pending or rx) is dropped.
            backpressure.fail(error);
            ERRORS.fetch_add(pending.len() as u64, Ordering::Relaxed);
            return;
        }
        pending.clear();
        backpressure.drained();
    }
}

/// Retain each unsent segment across EAGAIN. In particular, do not call the
/// inner Tokio socket here: quinn-udp's `send` converts hard errors to Ok.
/// Its fallible `try_send` preserves ancillary metadata without hiding loss.
pub(super) fn send_one_fallback(
    socket: &std::net::UdpSocket,
    state: &wtransport::quinn::udp::UdpSocketState,
    transmit: &OwnedTransmit,
    backpressure: &Backpressure,
) -> io::Result<()> {
    FALLBACK.fetch_add(1, Ordering::Relaxed);
    let interval = std::cell::RefCell::new(None::<Interval>);
    drive_fallback(
        transmit,
        |segment| {
            backpressure.check()?;
            let send = || state.try_send(socket.into(), segment);
            #[cfg(test)]
            let send = || {
                if BLOCK_NEXT_FALLBACK.replace(false) {
                    Err(io::ErrorKind::WouldBlock.into())
                } else {
                    send()
                }
            };
            let result = send();
            if result.is_ok() {
                if let Some(wait) = interval.borrow_mut().take() {
                    wait.finish();
                }
            }
            result
        },
        || {
            if interval.borrow().is_none() {
                *interval.borrow_mut() = backpressure
                    .diagnostics
                    .as_ref()
                    .and_then(|diag| diag.start(IntervalKind::FlusherEagain));
            }
            wait_writable(socket, backpressure)
        },
    )
}

pub(super) fn drive_fallback<S, W>(
    transmit: &OwnedTransmit,
    mut send: S,
    mut wait: W,
) -> io::Result<()>
where
    S: FnMut(&Transmit<'_>) -> io::Result<()>,
    W: FnMut() -> io::Result<()>,
{
    let segment_size = transmit
        .segment_size
        .unwrap_or(transmit.contents.len())
        .max(1);
    let mut offset = 0;
    loop {
        let end = transmit.contents.len().min(offset + segment_size);
        let mut segment = transmit.as_transmit();
        segment.contents = &transmit.contents[offset..end];
        segment.segment_size = None;
        match send(&segment) {
            Ok(()) => offset = end,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if is_oversized(&error) => {
                OVERSIZED.fetch_add(1, Ordering::Relaxed);
                offset = end;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait()?;
                continue;
            }
            Err(error) => return Err(error),
        }
        if offset == transmit.contents.len() {
            return Ok(());
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn wait_writable(
    _socket: &std::net::UdpSocket,
    backpressure: &Backpressure,
) -> io::Result<()> {
    // No platform reactor is owned by this thread. A bounded control wait is
    // cancellable and avoids retrying a nonblocking send in a tight loop.
    backpressure.wait_control(Duration::from_millis(1))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn flush(
    socket: &std::net::UdpSocket,
    state: &wtransport::quinn::udp::UdpSocketState,
    pending: &[QueuedTransmit],
    backpressure: &Backpressure,
) -> io::Result<()> {
    for transmit in pending {
        send_one_fallback(socket, state, transmit, backpressure)?;
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static BLOCK_NEXT_FALLBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
#[path = "flusher_tests.rs"]
mod tests;

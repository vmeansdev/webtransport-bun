//! Server session datagram receive, batch read, and discard operations.

use super::*;
use crate::datagram_batch::DATAGRAM_BATCH_MAX;

/// Clamp a caller-supplied batch size into range. Out-of-range values are
/// corrected silently: a rejected async N-API call leaks its self-reference
/// under Bun, so user input must never become an `Err`.
pub(super) fn clamp_batch_max(max: u32) -> usize {
    max.clamp(1, DATAGRAM_BATCH_MAX) as usize
}

/// Wait for one datagram, waking on session close rather than only on the
/// sender being dropped.
///
/// A datagram that is already queued is returned without touching the
/// `Notify` at all: registering a waiter costs two waiter-list lock
/// acquisitions (`enable()` plus the drop-time deregister), which the batch
/// path amortizes over up to 256 payloads but the max=1 lane would pay per
/// datagram. The sticky flag is still read first, so a newly entered read on a
/// closed session reports EOF instead of draining what is left queued.
///
/// Once the queue is empty the registration order matters: the `Notified`
/// future is created and `enable()`d before the sticky flag is re-read, so a
/// close landing in that window is still delivered as a wake (tokio's `Notify`
/// stores no permit for a future that has not registered). A spurious wake
/// loops and rechecks; only the sticky flag ends the wait.
async fn recv_datagram_slot(
    rx: &mut tokio::sync::mpsc::Receiver<session_registry::DatagramSlot>,
    lifecycle_closed: &std::sync::atomic::AtomicBool,
    lifecycle_notify: &Notify,
) -> Option<session_registry::DatagramSlot> {
    if lifecycle_closed.load(Ordering::Acquire) {
        return None;
    }
    match rx.try_recv() {
        Ok(slot) => return Some(slot),
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return None,
        Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {}
    }

    loop {
        let notified = lifecycle_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        if lifecycle_closed.load(Ordering::Acquire) {
            return None;
        }
        tokio::select! {
            // Biased so a close that races a queued datagram wins
            // deterministically: a closed session discards what is still
            // queued instead of draining it first.
            biased;
            _ = notified => {}
            slot = rx.recv() => return slot,
        }
    }
}

/// Read up to `max` datagrams with one blocking wait: park for the first, then
/// take whatever else is already queued. Never yields an empty batch — the
/// result is a non-empty batch or `None` for EOF/close.
pub(super) async fn read_datagram_batch_from_state(
    dgram_rx: &tokio::sync::Mutex<tokio::sync::mpsc::Receiver<session_registry::DatagramSlot>>,
    lifecycle_closed: &std::sync::atomic::AtomicBool,
    lifecycle_notify: &Notify,
    max: u32,
) -> Option<Vec<bytes::Bytes>> {
    let cap = clamp_batch_max(max);
    let mut rx = dgram_rx.lock().await;
    let first = recv_datagram_slot(&mut rx, lifecycle_closed, lifecycle_notify).await?;

    let mut batch = Vec::with_capacity(cap);
    batch.push(first.take());
    while batch.len() < cap {
        let Ok(slot) = rx.try_recv() else {
            break;
        };
        batch.push(slot.take());
    }
    Some(batch)
}

pub(crate) async fn read_datagram_batch_for_session(
    id: &str,
    max: u32,
) -> Result<Option<Vec<bytes::Bytes>>> {
    let Some((dgram_rx, lifecycle_closed, lifecycle_notify)) =
        session_registry::get_datagram_read_state(id)
    else {
        return Ok(None);
    };
    Ok(read_datagram_batch_from_state(&dgram_rx, &lifecycle_closed, &lifecycle_notify, max).await)
}

pub(crate) async fn read_datagram_for_session(id: &str) -> Result<Option<bytes::Bytes>> {
    Ok(read_datagram_batch_for_session(id, 1)
        .await?
        .and_then(|batch| batch.into_iter().next()))
}

pub(crate) async fn discard_datagram_for_session(
    id: &str,
    timeout: Option<Duration>,
) -> Result<Option<bool>> {
    let Some((dgram_rx, lifecycle_closed, lifecycle_notify)) =
        session_registry::get_datagram_read_state(id)
    else {
        return Ok(None);
    };
    // A parked payload reader may already own the queue. The caller's
    // timeout covers acquisition and receive together.
    let deadline = timeout.map(|limit| Instant::now() + limit);
    let Some(mut rx) = stream_discard::lock_with_deadline(&dgram_rx, deadline).await else {
        return Ok(Some(false));
    };
    let next = match deadline {
        Some(deadline) => {
            match tokio::time::timeout_at(
                deadline,
                recv_datagram_slot(&mut rx, &lifecycle_closed, &lifecycle_notify),
            )
            .await
            {
                Ok(slot) => slot,
                Err(_) => return Ok(Some(false)),
            }
        }
        None => recv_datagram_slot(&mut rx, &lifecycle_closed, &lifecycle_notify).await,
    };
    match next {
        Some(slot) => {
            slot.discard();
            Ok(Some(true))
        }
        None => Ok(None),
    }
}

/// Consume queued datagrams until the session closes or the bounded deadline
/// expires, without crossing the NAPI boundary once per payload.
///
/// The wait is the same lifecycle-aware one the read path uses. Waiting on the
/// channel alone would end only when every sender is dropped, so a deadline-free
/// drain on a session that has already been closed would keep its N-API promise
/// unsettled — and an unsettled promise keeps the host event loop referenced
/// long after `server.close()` has resolved.
///
/// The load/evidence drain is a black-hole consumer: it needs delivery counts,
/// not payload bytes. Keeping this loop on the native runtime avoids creating a
/// Tokio task and JavaScript promise for every low-rate datagram while retaining
/// the same channel ownership and reservation-release semantics as the single
/// item helper above.
pub(crate) async fn discard_datagrams_for_session(
    id: &str,
    timeout: Option<Duration>,
) -> Result<Option<u64>> {
    let Some((dgram_rx, lifecycle_closed, lifecycle_notify)) =
        session_registry::get_datagram_read_state(id)
    else {
        return Ok(None);
    };
    let deadline = timeout.map(|limit| Instant::now() + limit);
    let Some(mut rx) = stream_discard::lock_with_deadline(&dgram_rx, deadline).await else {
        return Ok(Some(0));
    };
    let mut discarded = 0u64;
    loop {
        let next = match deadline {
            Some(deadline) => {
                match tokio::time::timeout_at(
                    deadline,
                    recv_datagram_slot(&mut rx, &lifecycle_closed, &lifecycle_notify),
                )
                .await
                {
                    Ok(slot) => slot,
                    Err(_) => return Ok(Some(discarded)),
                }
            }
            None => recv_datagram_slot(&mut rx, &lifecycle_closed, &lifecycle_notify).await,
        };
        match next {
            Some(slot) => {
                slot.discard();
                discarded = discarded.saturating_add(1);
            }
            None => {
                return Ok(if discarded == 0 {
                    None
                } else {
                    Some(discarded)
                })
            }
        }
    }
}

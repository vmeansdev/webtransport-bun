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
#[cfg(test)]
pub(super) async fn read_datagram_batch_from_state(
    dgram_rx: &tokio::sync::Mutex<tokio::sync::mpsc::Receiver<session_registry::DatagramSlot>>,
    lifecycle_closed: &std::sync::atomic::AtomicBool,
    lifecycle_notify: &Notify,
    max: u32,
) -> Option<Vec<bytes::Bytes>> {
    let take = session_registry::DatagramSlot::take;
    read_datagram_batch_as(dgram_rx, lifecycle_closed, lifecycle_notify, max, take).await
}

/// [`read_datagram_batch_from_state`], each datagram as `take` makes it. A
/// slot kept whole keeps its bytes reserved.
async fn read_datagram_batch_as<T>(
    dgram_rx: &tokio::sync::Mutex<tokio::sync::mpsc::Receiver<session_registry::DatagramSlot>>,
    lifecycle_closed: &std::sync::atomic::AtomicBool,
    lifecycle_notify: &Notify,
    max: u32,
    mut take: impl FnMut(session_registry::DatagramSlot) -> T,
) -> Option<Vec<T>> {
    let cap = clamp_batch_max(max);
    let mut rx = dgram_rx.lock().await;
    let first = recv_datagram_slot(&mut rx, lifecycle_closed, lifecycle_notify).await?;

    let mut batch = Vec::with_capacity(cap);
    batch.push(take(first));
    while batch.len() < cap {
        let Ok(slot) = rx.try_recv() else {
            break;
        };
        batch.push(take(slot));
    }
    Some(batch)
}

pub async fn read_datagram_batch_for_session(
    sessions: &SessionRegistry,
    id: &str,
    max: u32,
) -> WtResult<Option<Vec<bytes::Bytes>>> {
    Ok(read_datagrams_held(sessions, id, max, session_registry::DatagramSlot::take).await)
}

/// [`read_datagram_batch_for_session`] with each datagram still reserved when
/// `hold` gets it.
pub(crate) async fn read_datagrams_held<T>(
    sessions: &SessionRegistry,
    id: &str,
    max: u32,
    hold: impl FnMut(session_registry::DatagramSlot) -> T,
) -> Option<Vec<T>> {
    let state = sessions.get_datagram_read_state(id)?;
    read_datagram_batch_as(&state.rx, &state.closed, &state.closed_notify, max, hold).await
}

/// The one-datagram lane: the batch read with `max = 1`, without the batch's
/// allocation on every datagram.
pub async fn read_datagram_for_session(
    sessions: &SessionRegistry,
    id: &str,
) -> WtResult<Option<bytes::Bytes>> {
    let Some(session_registry::DatagramReadState {
        rx: dgram_rx,
        closed: lifecycle_closed,
        closed_notify: lifecycle_notify,
    }) = sessions.get_datagram_read_state(id)
    else {
        return Ok(None);
    };
    let mut rx = dgram_rx.lock().await;
    Ok(
        recv_datagram_slot(&mut rx, &lifecycle_closed, &lifecycle_notify)
            .await
            .map(session_registry::DatagramSlot::take),
    )
}

// timeout_at polls its work before its timer. Do not let a ready queue
// consume late arrivals while the runtime is catching up. Keep the timer
// outside this guard so it still schedules a wake when there is no input.
async fn before_deadline<T>(deadline: Instant, receive: impl std::future::Future<Output = T>) -> T {
    let mut receive = std::pin::pin!(receive);
    std::future::poll_fn(|cx| {
        if Instant::now() >= deadline {
            std::task::Poll::Pending
        } else {
            receive.as_mut().poll(cx)
        }
    })
    .await
}

// Zero means one nonblocking poll. Freeze the available count so a
// concurrent producer cannot keep the zero-timeout operation running.
fn discard_ready(
    rx: &tokio::sync::Mutex<tokio::sync::mpsc::Receiver<session_registry::DatagramSlot>>,
    closed: &std::sync::atomic::AtomicBool,
    max: usize,
) -> Option<u64> {
    let Ok(mut rx) = rx.try_lock() else {
        return Some(0);
    };
    let mut count = 0;
    for _ in 0..rx.len().min(max).max(1) {
        if closed.load(Ordering::Acquire) {
            return (count > 0).then_some(count);
        }
        match rx.try_recv() {
            Ok(slot) => {
                slot.discard();
                count += 1;
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                return (count > 0).then_some(count);
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
        }
    }
    Some(count)
}

pub async fn discard_datagram_for_session(
    sessions: &SessionRegistry,
    id: &str,
    timeout: Option<Duration>,
) -> WtResult<Option<bool>> {
    let Some(session_registry::DatagramReadState {
        rx: dgram_rx,
        closed: lifecycle_closed,
        closed_notify: lifecycle_notify,
    }) = sessions.get_datagram_read_state(id)
    else {
        return Ok(None);
    };
    // A parked payload reader may already own the queue. The caller's
    // timeout covers acquisition and receive together.
    if timeout == Some(Duration::ZERO) {
        return Ok(discard_ready(&dgram_rx, &lifecycle_closed, 1).map(|count| count != 0));
    }
    let deadline = timeout.map(|limit| Instant::now() + limit);
    let Some(mut rx) = stream_discard::lock_with_deadline(&dgram_rx, deadline).await else {
        return Ok(Some(false));
    };
    let next = match deadline {
        Some(deadline) => {
            match tokio::time::timeout_at(
                deadline,
                before_deadline(
                    deadline,
                    recv_datagram_slot(&mut rx, &lifecycle_closed, &lifecycle_notify),
                ),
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
pub async fn discard_datagrams_for_session(
    sessions: &SessionRegistry,
    id: &str,
    timeout: Option<Duration>,
) -> WtResult<Option<u64>> {
    let Some(session_registry::DatagramReadState {
        rx: dgram_rx,
        closed: lifecycle_closed,
        closed_notify: lifecycle_notify,
    }) = sessions.get_datagram_read_state(id)
    else {
        return Ok(None);
    };
    if timeout == Some(Duration::ZERO) {
        return Ok(discard_ready(&dgram_rx, &lifecycle_closed, usize::MAX));
    }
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
                    before_deadline(
                        deadline,
                        recv_datagram_slot(&mut rx, &lifecycle_closed, &lifecycle_notify),
                    ),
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
                });
            }
        }
    }
}

//! Datagram send admission: reserving queued-byte credit for one send, parking
//! in send-line order while the session and server budgets are full.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::time::Instant;

use super::{SendLinePlace, SessionMetrics};
use crate::server_metrics::{ReserveQueuedBytes, ServerMetrics};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramCapacityError {
    Closed,
    Timeout,
    /// Parking this send would take the session's waiting payload bytes past
    /// `max_queued_bytes_per_session`.
    QueueFull,
}

/// The budgets and wakes one session's datagram sends reserve against.
#[derive(Clone, Copy)]
pub struct DatagramCapacity<'a> {
    pub metrics: &'a Arc<ServerMetrics>,
    pub session_metrics: &'a Arc<SessionMetrics>,
    pub lifecycle_closed: &'a Arc<AtomicBool>,
    pub limits: &'a crate::limits::Limits,
}

/// Reserve datagram queue credit without losing capacity or lifecycle wakes.
///
/// A send that cannot reserve at once parks, but only while the payload bytes
/// of every parked send on the session stay within
/// `max_queued_bytes_per_session`; past that it fails with `QueueFull` and
/// never counts a wait. Sends take budget in
/// [`DatagramSendLine`](super::DatagramSendLine) order: a send with a `place`
/// waits for the front, one without goes ahead only while no send is waiting
/// and otherwise joins the back on its first wait.
pub async fn reserve_datagram_capacity(
    capacity: DatagramCapacity<'_>,
    reserved: u64,
    deadline: Instant,
    place: Option<&SendLinePlace>,
    fits_path: impl Fn() -> bool,
) -> std::result::Result<(), DatagramCapacityError> {
    let DatagramCapacity {
        metrics,
        session_metrics,
        lifecycle_closed,
        limits,
    } = capacity;
    let mut joined = None;
    let mut first = !place.is_some_and(|p| p.parked_at_call);
    loop {
        let session_notified = session_metrics.capacity_notify.notified();
        tokio::pin!(session_notified);
        session_notified.as_mut().enable();
        // Registered before the check like the session wake, then dropped
        // again unless the global budget is what this send waits for: a send
        // held by its own session or by the line can only be freed by its
        // session, so the server-wide wake must not reach it. Parked sends
        // held by their sessions used to wake on every stream release of the
        // server and slowed its round trips twelvefold at 1024 of them.
        let mut owner_notified = std::pin::pin!(Some(metrics.datagram_capacity_notify.notified()));
        if let Some(owner) = owner_notified.as_mut().as_pin_mut() {
            owner.enable();
        }

        if lifecycle_closed.load(Ordering::Acquire) {
            return Err(DatagramCapacityError::Closed);
        }

        let at_front = match place.or(joined.as_ref()) {
            Some(place) => place.is_front(),
            None => session_metrics.datagram_send_line.is_empty(),
        };
        // A ready wake can win the timer race when both are ready on poll.
        // Only a never-parked element may try immediate credit at expiry.
        if !first && Instant::now() >= deadline {
            metrics
                .backpressure_timeout_count
                .fetch_add(1, Ordering::Relaxed);
            return Err(DatagramCapacityError::Timeout);
        }
        let refused = at_front.then(|| {
            metrics.try_reserve_queued_bytes_with_session(
                &session_metrics.queued_bytes,
                reserved,
                limits.max_queued_bytes_global,
                limits.max_queued_bytes_per_session,
            )
        });
        if refused.is_some_and(|r| r.is_ok()) {
            if lifecycle_closed.load(Ordering::Acquire) {
                metrics.release_datagram_capacity(session_metrics, reserved);
                return Err(DatagramCapacityError::Closed);
            }
            if let Some(place) = place {
                place.uncharge(reserved);
            }
            return Ok(());
        }

        // Budget cannot help a payload the path will never carry. One parked at
        // its call was checked there.
        if first && !fits_path() {
            return Err(DatagramCapacityError::QueueFull);
        }

        let waiting = match place {
            Some(place) => place,
            None => joined.get_or_insert_with(|| SendLinePlace::join(session_metrics)),
        };
        waiting.charge(reserved, limits.max_queued_bytes_per_session)?;

        // Each send that has to wait counts once, however often it is woken.
        if first {
            metrics
                .backpressure_wait_count
                .fetch_add(1, Ordering::Relaxed);
        }
        first = false;

        let now = Instant::now();
        if now >= deadline {
            metrics
                .backpressure_timeout_count
                .fetch_add(1, Ordering::Relaxed);
            return Err(DatagramCapacityError::Timeout);
        }

        if !matches!(refused, Some(ReserveQueuedBytes::Global)) {
            owner_notified.set(None);
        }
        let remain = deadline.saturating_duration_since(now);
        if tokio::time::timeout(remain, async {
            let owner = async {
                match owner_notified.as_mut().as_pin_mut() {
                    Some(owner) => owner.await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = &mut session_notified => {},
                _ = owner => {},
            }
        })
        .await
        .is_err()
        {
            if lifecycle_closed.load(Ordering::Acquire) {
                return Err(DatagramCapacityError::Closed);
            }
            metrics
                .backpressure_timeout_count
                .fetch_add(1, Ordering::Relaxed);
            return Err(DatagramCapacityError::Timeout);
        }
    }
}

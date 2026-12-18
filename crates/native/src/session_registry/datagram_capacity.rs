//! Datagram send admission: reserving queued-byte credit for one send, parking
//! in send-line order while the session and server budgets are full.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;
use tokio::time::Instant;

use super::{SendLinePlace, SessionMetrics};
use crate::server_metrics::ServerMetrics;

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
    pub session_notify: &'a Arc<Notify>,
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
        session_notify,
        lifecycle_closed,
        limits,
    } = capacity;
    let mut joined = None;
    let mut first = !place.is_some_and(|p| p.parked_at_call);
    loop {
        let session_notified = session_notify.notified();
        tokio::pin!(session_notified);
        session_notified.as_mut().enable();
        // Exception (P1, provisional): every parked send waits on the
        // owner-wide notify, so one release wakes every parked send of the
        // server. A global-budget release can unblock any session's sender,
        // so that tier needs an owner-wide wake; each woken send re-checks in
        // O(1) and re-parks. Provisional: it rests on the 3.8 benchmark with
        // parked waiters, which has not run yet; running it is the first
        // expiry check. Expires if that benchmark puts the wake cost above
        // its measured uncertainty, or a profile shows wake storms at scale.
        let owner_notified = metrics.datagram_capacity_notify.notified();
        tokio::pin!(owner_notified);
        owner_notified.as_mut().enable();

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
        if at_front
            && metrics
                .try_reserve_queued_bytes_with_session(
                    &session_metrics.queued_bytes,
                    reserved,
                    limits.max_queued_bytes_global,
                    limits.max_queued_bytes_per_session,
                )
                .is_ok()
        {
            if lifecycle_closed.load(Ordering::Acquire) {
                metrics.release_datagram_capacity(
                    &session_metrics.queued_bytes,
                    session_notify,
                    reserved,
                );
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
            None => {
                joined.get_or_insert_with(|| SendLinePlace::join(session_metrics, session_notify))
            }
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

        let remain = deadline.saturating_duration_since(now);
        if tokio::time::timeout(remain, async {
            tokio::select! {
                _ = &mut session_notified => {},
                _ = &mut owner_notified => {},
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

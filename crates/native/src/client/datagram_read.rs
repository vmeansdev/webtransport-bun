//! Client datagram receive state, forwarder loop, and post-close accounting settle.

use super::{
    clamp_client_batch_max, drain_and_refund_queued_datagrams, lock_drain_and_refund,
    mark_client_closed_and_notify, try_reserve_client_queued_bytes, ClientMetrics,
    FORWARDER_EXIT_WAIT,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, Mutex as TokioMutex, Notify};

pub(super) enum FirstDatagram {
    Item(bytes::Bytes),
    /// The session closed. Whatever is still queued is dropped, not drained.
    Closed,
    /// Every sender is gone and nothing is left.
    Disconnected,
}

/// Wait for one datagram, waking on session close rather than only on the
/// senders being dropped.
///
/// An already-queued datagram is returned without touching the `Notify` at
/// all: registering a waiter costs two waiter-list lock acquisitions, which
/// the batch path amortizes over up to 256 payloads but the max=1 lane would
/// pay per datagram. The sticky flag is still read first, so a read entered
/// after a close reports EOF instead of draining the remainder.
///
/// Once the queue is empty the registration order matters: the `Notified` is
/// created and `enable()`d before the sticky flag is re-read, so a close
/// landing in that window is still delivered as a wake (tokio's `Notify`
/// stores no permit for a future that has not registered). The select is
/// `biased` so a close racing a queued datagram wins deterministically rather
/// than by coin flip.
pub(super) async fn recv_first_datagram(
    rx: &mut mpsc::Receiver<bytes::Bytes>,
    closed: &AtomicBool,
    lifecycle_notify: &Notify,
) -> FirstDatagram {
    if closed.load(Ordering::Acquire) {
        return FirstDatagram::Closed;
    }
    match rx.try_recv() {
        Ok(bytes) => return FirstDatagram::Item(bytes),
        Err(mpsc::error::TryRecvError::Disconnected) => return FirstDatagram::Disconnected,
        Err(mpsc::error::TryRecvError::Empty) => {}
    }

    loop {
        let notified = lifecycle_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        if closed.load(Ordering::Acquire) {
            return FirstDatagram::Closed;
        }
        tokio::select! {
            biased;
            // A spurious wake loops and rechecks; only the sticky flag ends
            // the wait.
            _ = notified => {}
            received = rx.recv() => {
                return match received {
                    Some(bytes) => FirstDatagram::Item(bytes),
                    None => FirstDatagram::Disconnected,
                };
            }
        }
    }
}

/// Everything a datagram read needs, cloned out of the handle so a parked read
/// never holds an exclusive napi borrow of it.
#[derive(Clone)]
pub(crate) struct ClientDatagramReadState {
    pub(super) rx: Arc<TokioMutex<mpsc::Receiver<bytes::Bytes>>>,
    pub(super) metrics: Arc<ClientMetrics>,
    pub(super) closed: Arc<AtomicBool>,
    pub(super) lifecycle_notify: Arc<Notify>,
}

impl ClientDatagramReadState {
    /// Read up to `max` datagrams with one blocking wait: park for the first,
    /// then take whatever else is already queued. Never yields an empty batch —
    /// the result is a non-empty batch or `None` for EOF/close.
    pub(crate) async fn read_batch(&self, max: u32) -> Option<Vec<bytes::Bytes>> {
        let cap = clamp_client_batch_max(max);
        let mut rx = self.rx.lock().await;

        let first = match recv_first_datagram(&mut rx, &self.closed, &self.lifecycle_notify).await {
            FirstDatagram::Item(bytes) => bytes,
            FirstDatagram::Closed => {
                // Reader-owned drain: still holding the guard, so nothing can
                // slip between observing the close and settling the bytes.
                drain_and_refund_queued_datagrams(&mut rx, &self.metrics);
                return None;
            }
            FirstDatagram::Disconnected => return None,
        };

        let mut batch = Vec::with_capacity(cap);
        self.refund(&first);
        batch.push(first);
        while batch.len() < cap {
            let Ok(bytes) = rx.try_recv() else {
                break;
            };
            self.refund(&bytes);
            batch.push(bytes);
        }
        Some(batch)
    }

    /// The legacy single-datagram lane, expressed as the max=1 extraction over
    /// the same routine so both lanes share one close and accounting path.
    pub(crate) async fn read_one(&self) -> Option<bytes::Bytes> {
        self.read_batch(1).await?.into_iter().next()
    }

    fn refund(&self, bytes: &[u8]) {
        self.metrics
            .queued_bytes
            .fetch_sub(bytes.len() as u64, Ordering::Relaxed);
    }
}

// Signals that the receive forwarder's body has finished.
pub(super) struct ForwarderDoneGuard(Option<oneshot::Sender<()>>);

impl ForwarderDoneGuard {
    pub(super) fn new() -> (Self, oneshot::Receiver<()>) {
        let (tx, rx) = oneshot::channel();
        (Self(Some(tx)), rx)
    }
}

impl Drop for ForwarderDoneGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

/// Move received datagrams onto the handle's receive channel, charging their
/// bytes at enqueue and refunding anything charged but not handed over.
///
/// `next_datagram` yields wire payloads until the connection ends. Three
/// properties make close teardown bounded:
///
/// * the receive wait ends on the close as well as on the connection's end,
///   since the session can end long before its connection does;
/// * the sticky flag is checked with `Acquire` before each charge, which
///   shrinks — but does not close — the window in which a charge lands after a
///   drain, because check → charge → send straddles an `.await`;
/// * the enqueue is interruptible. A full channel is an ordinary backpressure
///   state (256 slots x ~1150 B fills long before the per-session byte budget
///   binds) and closing the QUIC connection neither frees a slot nor drops the
///   receiver, so an uninterruptible `send().await` would park forever and
///   deadlock the terminal task's wait against the only task that can free a
///   slot.
///
/// On exit, and only if the session is already closed, the forwarder takes the
/// receiver mutex and drains once itself. That runs in its own task strictly
/// after its last possible charge, so it settles the residual case of a
/// descheduled-but-live forwarder charging after the terminal task's final
/// drain. Drains are idempotent under the mutex, so this strengthens rather
/// than replaces the terminal sequence.
pub(super) async fn run_client_datagram_forwarder<S, F>(
    mut next_datagram: S,
    tx: mpsc::Sender<bytes::Bytes>,
    rx: Arc<TokioMutex<mpsc::Receiver<bytes::Bytes>>>,
    metrics: Arc<ClientMetrics>,
    budget_bytes: u64,
    closed: Arc<AtomicBool>,
    lifecycle_notify: Arc<Notify>,
) where
    S: FnMut() -> F,
    F: std::future::Future<Output = Option<bytes::Bytes>>,
{
    loop {
        let close_wake = lifecycle_notify.notified();
        tokio::pin!(close_wake);
        close_wake.as_mut().enable();
        if closed.load(Ordering::Acquire) {
            break;
        }
        // The receive is cancel-safe. A peer that ends the session but keeps
        // the QUIC connection (a wasm server does) never ends it, so only the
        // close can end this wait in time.
        let received = tokio::select! {
            biased;
            _ = close_wake => continue,
            received = next_datagram() => received,
        };
        let Some(bytes) = received else {
            break;
        };
        if closed.load(Ordering::Acquire) {
            break;
        }
        let sz = bytes.len() as u64;
        if !try_reserve_client_queued_bytes(&metrics, budget_bytes, sz) {
            metrics.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        let notified = lifecycle_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if closed.load(Ordering::Acquire) {
            metrics.queued_bytes.fetch_sub(sz, Ordering::Relaxed);
            break;
        }
        let handed_over = tokio::select! {
            biased;
            // `Sender::send` is cancel-safe: a cancelled send delivers
            // nothing, so refunding here cannot double-count.
            _ = notified => false,
            result = tx.send(bytes) => result.is_ok(),
        };
        if !handed_over {
            metrics.queued_bytes.fetch_sub(sz, Ordering::Relaxed);
            break;
        }
        // Counted only once the datagram is actually in the reader's queue, so
        // a handover cancelled by a close is not reported as received.
        metrics.datagrams_in.fetch_add(1, Ordering::Relaxed);
    }

    // Release the last sender before contending for the receiver mutex. On an
    // ordinary end-of-connection exit there is no close to wake a parked
    // reader, and that reader holds the mutex; the disconnect is what lets it
    // finish, and it is also what turns the drained-empty queue into EOF.
    drop(tx);

    // Only a closed session discards what is still queued. On a clean
    // end-of-connection exit the sticky flag is still false — the terminal task
    // has not run yet — and a reader is fully entitled to the remainder, so
    // draining here would silently destroy up to a full channel of deliverable
    // datagrams. The close case still cannot strand bytes: the terminal task
    // always runs on connection end and drains after setting the flag.
    if closed.load(Ordering::Acquire) {
        lock_drain_and_refund(&rx, &metrics).await;
    }
}

/// Settle every receive-side byte after a session ends, in the one order that
/// leaves no charge outstanding.
///
/// 1. Store the sticky flag and fire the lifecycle notify, so parked readers
///    return EOF and a send-parked forwarder unparks.
/// 2. Drain immediately. This is the primary deadlock breaker: it frees
///    channel capacity for a forwarder parked on a full channel. It must come
///    before the wait — a `Notified` created after `notify_waiters()` has
///    already fired receives no permit, so the notify alone is not a
///    guaranteed unpark path.
/// 3. `after_first_drain` runs here rather than after the wait, so the
///    JS-visible close callback keeps its current latency even when the
///    forwarder has panicked and the wait must time out.
/// 4. Wait, bounded, for the forwarder to signal exit.
/// 5. Drain again. The forwarder is the sole receive-side charger, so once it
///    has exited no further charge or enqueue is possible and this drain is
///    genuinely final.
pub(super) async fn settle_client_receive_accounting_after_close(
    rx: &TokioMutex<mpsc::Receiver<bytes::Bytes>>,
    metrics: &ClientMetrics,
    closed: &AtomicBool,
    lifecycle_notify: &Notify,
    forwarder_done: oneshot::Receiver<()>,
    after_first_drain: impl FnOnce(),
) {
    mark_client_closed_and_notify(closed, lifecycle_notify);
    // LOAD-BEARING INVARIANT: every holder of the `dgram_recv_rx` mutex must
    // observe the sticky flag and release promptly. This lock is untimed, and
    // the JS-visible close callback below sits behind it — unlike the
    // forwarder wait, there is no timeout to catch a holder that parks
    // indefinitely after the flag is set. Today the only holders are the read
    // routine (whose wait ends on the flag) and the two drains (which never
    // await while holding it). Do not add a holder that can outlive the flag.
    lock_drain_and_refund(rx, metrics).await;
    after_first_drain();
    if tokio::time::timeout(FORWARDER_EXIT_WAIT, forwarder_done)
        .await
        .is_err()
    {
        eprintln!(
            "webtransport-native: client receive forwarder did not signal exit within {:?}; \
             draining anyway",
            FORWARDER_EXIT_WAIT
        );
    }
    lock_drain_and_refund(rx, metrics).await;
}

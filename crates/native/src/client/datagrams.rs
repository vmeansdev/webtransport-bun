//! Client datagram send state, budget reservation, and queue drain helpers.

use super::{ClientLinePlace, ClientMetrics, ClientSendLine, SessionTransport, until_ended};
use crate::datagram_batch::DATAGRAM_BATCH_MAX;
use crate::error::{WtError, WtResult};
use crate::session::SendRefusal;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, watch};

pub(super) fn try_reserve_client_queued_bytes(
    metrics: &ClientMetrics,
    budget_bytes: u64,
    n: u64,
) -> bool {
    metrics
        .queued_bytes
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current
                .checked_add(n)
                .and_then(|next| (next <= budget_bytes).then_some(next))
        })
        .is_ok()
}

/// Slots in the client's receive datagram channel. Named because the batch
/// path's capacity conservation is asserted against it: a held batch must
/// release exactly its own slots back to the forwarder and no more.
pub(crate) const CLIENT_DATAGRAM_RECV_CAPACITY: usize = 256;

/// Queued-slot depth at or above which the forwarder copies instead of
/// retaining the transport buffer. Retention pins the datagram's GRO parent
/// (one recvmsg allocation shared by up to 64 segments), so a deep, slowly
/// drained queue could hold many parents alive; a shallow one cannot.
/// The guard BOUNDS that exposure, it does not close the payload-vs-backing
/// accounting gap (charging happens before send, so depth is an estimate).
const CLIENT_DATAGRAM_RETAIN_MAX_DEPTH: usize = 64;

static RETAIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// `WEBTRANSPORT_CLIENT_DATAGRAM_RETAIN=0` restores copy-always delivery.
/// `connect` resolves it on the JavaScript thread before any worker reads it.
pub(crate) fn client_datagram_retain_enabled() -> bool {
    *RETAIN.get_or_init(|| {
        crate::process::knob("WEBTRANSPORT_CLIENT_DATAGRAM_RETAIN").as_deref() != Some("0")
    })
}

#[cfg(any(test, feature = "test-seams"))]
pub(crate) fn retain_knob_resolved() -> bool {
    RETAIN.get().is_some()
}

/// The server's transport-retention policy, applied at the client forwarder:
/// small payloads are copied out so a tiny datagram cannot pin an MTU/GRO
/// backing in the queue; large ones keep the refcounted transport buffer and
/// pay their one copy at the napi arraybuffer instead.
pub(super) fn client_recv_payload(
    dgram: wtransport::datagram::Datagram,
    queue_depth: usize,
) -> bytes::Bytes {
    let payload = dgram.payload();
    if client_datagram_retain_enabled()
        && payload.len() >= crate::session_registry::TRANSPORT_ZERO_COPY_MIN_PAYLOAD
        && queue_depth < CLIENT_DATAGRAM_RETAIN_MAX_DEPTH
    {
        payload
    } else {
        bytes::Bytes::from(payload.to_vec())
    }
}

/// How long the terminal task waits for the receive forwarder to signal exit
/// before running its final drain anyway. The receive wait watches close,
/// and handoff never waits for a slot. A descheduled forwarder also drains
/// on its own exit in case it outlives this deadline.
pub(super) const FORWARDER_EXIT_WAIT: tokio::time::Duration = tokio::time::Duration::from_secs(1);

/// The client half of the datagram send path, detached from the handle so a
/// spawned future can own it. Resolved once per N-API call; a batch shares it
/// across its elements, and `closed` stays live because it is the handle's own
/// flag rather than a copy of it.
pub(super) struct ClientDatagramSendState {
    pub(super) tx: mpsc::Sender<Vec<u8>>,
    pub(super) closed: Arc<AtomicBool>,
    pub(super) client_metrics: Arc<ClientMetrics>,
    pub(super) datagram_budget_bytes: u64,
    pub(super) backpressure_timeout_ms: u64,
    pub(super) max_datagram_size: usize,
    pub(super) line: Arc<ClientSendLine>,
    pub(super) transport: Arc<SessionTransport>,
}

impl ClientDatagramSendState {
    /// One datagram against an already-resolved state and deadline.
    ///
    /// The client fails fast on budget rather than parking on a governor — that
    /// asymmetry with the server is pre-existing and deliberate, and the batch
    /// path inherits each handle's per-datagram semantics element by element
    /// rather than inventing a third behavior.
    ///
    /// `place` is the send's place in the session's send line, taken at the
    /// call: the send waits for its turn before it may wait for the channel.
    pub(super) async fn send_one(
        &self,
        bytes: Vec<u8>,
        deadline: tokio::time::Instant,
        place: Option<&ClientLinePlace>,
    ) -> WtResult<()> {
        if let Some(place) = place
            && !place.wait_turn(deadline).await
        {
            return Err(self.backpressure_timeout());
        }
        if self.closed.load(Ordering::Relaxed) {
            return Err(WtError::exact("E_SESSION_CLOSED"));
        }
        if self.is_oversized(bytes.len()) {
            return Err(WtError::exact("E_QUEUE_FULL"));
        }
        let sz = bytes.len() as u64;
        if !try_reserve_client_queued_bytes(&self.client_metrics, self.datagram_budget_bytes, sz) {
            return Err(WtError::exact("E_QUEUE_FULL"));
        }
        // The queued-byte reservation now counts these bytes.
        if let Some(place) = place {
            place.uncharge(sz);
        }
        match tokio::time::timeout_at(deadline, self.tx.send(bytes)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_send_err)) => {
                self.client_metrics
                    .queued_bytes
                    .fetch_sub(sz, Ordering::Relaxed);
                crate::report_channel_failure("client datagram enqueue");
                Err(WtError::exact("E_SESSION_CLOSED"))
            }
            Err(_elapsed) => {
                self.client_metrics
                    .queued_bytes
                    .fetch_sub(sz, Ordering::Relaxed);
                Err(self.backpressure_timeout())
            }
        }
    }

    /// Over the configured maximum or what the path carries now.
    fn is_oversized(&self, len: usize) -> bool {
        len > self.max_datagram_size
            || self
                .transport
                .max_datagram_size()
                .is_some_and(|path| len > path)
    }

    fn backpressure_timeout(&self) -> WtError {
        self.client_metrics
            .log(crate::client_log::ClientLogEvent::BackpressureTimeout(
                crate::client_log::BackpressureOp::DatagramSend,
            ));
        WtError::exact("E_BACKPRESSURE_TIMEOUT")
    }

    /// The non-parking twin of [`send_one`](Self::send_one).
    ///
    /// A full channel is the one condition the parking path would have waited
    /// out, so it — and only it — reports `WouldBlock` for the caller to retry
    /// on the promise path.
    pub(super) fn try_send_one(&self, bytes: &[u8]) -> std::result::Result<(), SendRefusal> {
        if self.closed.load(Ordering::Relaxed) {
            return Err(SendRefusal::SessionClosed);
        }
        if self.is_oversized(bytes.len()) {
            return Err(SendRefusal::QueueFull);
        }
        // Behind a waiting send this one waits too, so it cannot overtake it.
        if !self.line.is_empty() {
            return Err(SendRefusal::WouldBlock);
        }
        let sz = bytes.len() as u64;
        if !try_reserve_client_queued_bytes(&self.client_metrics, self.datagram_budget_bytes, sz) {
            return Err(SendRefusal::QueueFull);
        }
        match self.tx.try_send(bytes.to_vec()) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.client_metrics
                    .queued_bytes
                    .fetch_sub(sz, Ordering::Relaxed);
                Err(SendRefusal::WouldBlock)
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.client_metrics
                    .queued_bytes
                    .fetch_sub(sz, Ordering::Relaxed);
                crate::report_channel_failure("client datagram enqueue");
                Err(SendRefusal::SessionClosed)
            }
        }
    }
}

/// Moves admitted datagrams from the session's channel to the connection until
/// the session ends, then gives back the budget of whatever is still queued.
pub(super) async fn run_client_datagram_sender(
    conn: wtransport::Connection,
    mut queued: mpsc::Receiver<Vec<u8>>,
    metrics: Arc<ClientMetrics>,
    mut ended: watch::Receiver<bool>,
) {
    use wtransport::error::SendDatagramError;
    while let Some(bytes) = until_ended(&mut ended, queued.recv()).await {
        metrics
            .queued_bytes
            .fetch_sub(bytes.len() as u64, Ordering::Relaxed);
        match conn.send_datagram(bytes.as_slice()) {
            Ok(()) => {
                metrics.datagrams_out.fetch_add(1, Ordering::Relaxed);
            }
            // The path shrank after this one was admitted; later ones may fit.
            Err(SendDatagramError::TooLarge) => {}
            Err(SendDatagramError::NotConnected | SendDatagramError::UnsupportedByPeer) => break,
        }
    }
    close_and_release(&mut queued, &metrics);
}

/// Closes the channel before draining it. A send racing the session end
/// either lands before the close, and is drained here, or gets `Closed` and
/// gives its own reservation back, so no bytes stay counted.
pub(super) fn close_and_release(queued: &mut mpsc::Receiver<Vec<u8>>, metrics: &ClientMetrics) {
    queued.close();
    while let Ok(bytes) = queued.try_recv() {
        metrics
            .queued_bytes
            .fetch_sub(bytes.len() as u64, Ordering::Relaxed);
    }
}

/// Clamp a caller-supplied batch size into range. Out-of-range values are
/// corrected silently: a rejected async N-API call leaks its self-reference
/// under Bun, so user input must never become an `Err`.
pub(super) fn clamp_client_batch_max(max: u32) -> usize {
    max.clamp(1, DATAGRAM_BATCH_MAX) as usize
}

/// Store the sticky close flag and wake every parked datagram reader and the
/// receive forwarder. The `Release` store is paired with the `Acquire` loads
/// in the read routine and the forwarder, so a waker that observes the flag
/// also observes everything that led to the close.
pub(super) fn mark_client_closed_and_notify(closed: &AtomicBool, lifecycle_notify: &Notify) {
    closed.store(true, Ordering::Release);
    lifecycle_notify.notify_waiters();
}

/// Drop every datagram still queued and give its reserved bytes back.
///
/// The receive reservation is charged at enqueue and refunded on reader take;
/// there is no `DatagramSlot` whose `Drop` could refund a discarded one, so a
/// dropped datagram would otherwise strand its bytes in `queued_bytes` on a
/// live handle. Holding the receiver mutex is what makes this safe to call
/// from several places: each item is removable exactly once by exactly one
/// holder, and the remover is the refunder, so a double refund is
/// structurally impossible.
pub(super) fn drain_and_refund_queued_datagrams(
    rx: &mut mpsc::Receiver<bytes::Bytes>,
    metrics: &ClientMetrics,
) -> usize {
    let mut drained = 0;
    while let Ok(bytes) = rx.try_recv() {
        metrics
            .queued_bytes
            .fetch_sub(bytes.len() as u64, Ordering::Relaxed);
        drained += 1;
    }
    drained
}

pub(super) async fn lock_drain_and_refund(
    rx: &TokioMutex<mpsc::Receiver<bytes::Bytes>>,
    metrics: &ClientMetrics,
) -> usize {
    let mut guard = rx.lock().await;
    drain_and_refund_queued_datagrams(&mut guard, metrics)
}

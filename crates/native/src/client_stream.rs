//! Stream handles: bridge wtransport QUIC streams to napi async read/write.
//!
//! Architecture:
//! - Write bridge: receives StreamCmd (Data/Finish) from a bounded mpsc channel and
//!   selects on an out-of-band abort so a reset never queues behind stalled data.
//! - Read bridge: sends Vec<u8> to a bounded mpsc channel; selects on a stop_sending oneshot.
//! - read() awaits directly on the napi runtime (cross-runtime channel waker).

use crate::error::{from_reason as wt_from_reason, WtResult};
use napi::Result;
use napi_derive::napi;
use once_cell::sync::Lazy;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use tokio::sync::{mpsc, oneshot, Mutex as TokioMutex, Notify, OwnedSemaphorePermit, Semaphore};

use crate::read_ownership::{ReadOwnership, ReadOwnershipState};
use crate::stream_fault::StreamFault;
use crate::stream_sink::{
    clock_now_ns, resolve_sink_options, run_sink_task, try_acquire_sink_slot, Deframer,
    NativeStreamSinkOptions, SinkClock, SinkCounters, SinkExitGuard, SinkRing, SinkSource,
    SinkStop, SinkTaskConfig, StreamSinkOpenInfo, StreamSinkStatsSnapshot,
};
use crate::RUNTIME;
use napi::threadsafe_function::{ErrorStrategy, ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Env, JsTypedArray, TypedArrayType};

/// Which tokio runtime a handle's lazily-created bridges spawn on. Eagerly
/// bridged handles never consult this; deferred handles must land their
/// late-spawned read/write bridges on the same runtime that drives their
/// connection (server sessions on `RUNTIME`, client connections on
/// `CLIENT_RUNTIME`).
#[derive(Clone, Copy)]
pub enum BridgeRuntime {
    Server,
    Client,
}

impl BridgeRuntime {
    fn get(self) -> &'static tokio::runtime::Runtime {
        match self {
            Self::Server => &RUNTIME,
            Self::Client => &crate::CLIENT_RUNTIME,
        }
    }
}

/// Deliver a Finish without loss: try_send fast path, falling back to an async
/// send when the write channel is momentarily full. Dropping it silently turns
/// a graceful FIN into a data-truncating RESET. The fallback task ends when the
/// bridge exits (its receiver drops), including after an out-of-band reset.
fn send_ctrl_lossless(tx: &Option<mpsc::Sender<StreamCmd>>, cmd: StreamCmd) {
    let Some(tx) = tx.as_ref() else { return };
    match tx.try_send(cmd) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(cmd)) => {
            let tx = tx.clone();
            RUNTIME.spawn(async move {
                let _ = tx.send(cmd).await;
            });
        }
        // Channel closed: bridge already gone, stream is finished/reset anyway.
        Err(mpsc::error::TrySendError::Closed(_)) => {}
    }
}

/// Out-of-band reset for a write bridge. A reset must take effect even while
/// the bridge is parked in `write_all` on QUIC flow control with a full command
/// queue behind it, so it cannot travel through that queue. The code is stored
/// before the notify, and `Notify::notify_one` keeps a permit, so a signal
/// fired while the bridge is busy elsewhere is still seen on its next select.
struct SendAbort {
    code: AtomicU64,
    notify: Notify,
}

impl SendAbort {
    const UNSET: u64 = u64::MAX;

    fn new() -> Self {
        Self {
            code: AtomicU64::new(Self::UNSET),
            notify: Notify::new(),
        }
    }

    /// First reset wins; later ones are ignored.
    fn fire(&self, code: u32) {
        let _ = self.code.compare_exchange(
            Self::UNSET,
            u64::from(code),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.notify.notify_one();
    }

    fn code(&self) -> Option<u32> {
        match self.code.load(Ordering::Acquire) {
            Self::UNSET => None,
            code => Some(code as u32),
        }
    }

    /// Resolves once a reset has been fired (immediately if one already was).
    async fn fired(&self) -> u32 {
        loop {
            if let Some(code) = self.code() {
                return code;
            }
            self.notify.notified().await;
        }
    }
}

/// Run `fut` unless a reset fires first; `Err(code)` means the reset won and
/// `fut` was dropped mid-flight.
async fn abortable<F: std::future::Future>(
    abort: &SendAbort,
    fut: F,
) -> std::result::Result<F::Output, u32> {
    tokio::select! {
        biased;
        code = abort.fired() => Err(code),
        out = fut => Ok(out),
    }
}

/// Failure slot plus abort signal for one stream's write half.
pub struct WriteState {
    fault: Mutex<Option<StreamFault>>,
    abort: SendAbort,
}

impl WriteState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            fault: Mutex::new(None),
            abort: SendAbort::new(),
        })
    }

    fn fault(&self) -> Option<StreamFault> {
        self.fault.lock().ok().and_then(|guard| *guard)
    }

    /// The first failure sticks.
    fn record_fault(&self, fault: StreamFault) {
        if let Ok(mut guard) = self.fault.lock() {
            if guard.is_none() {
                *guard = Some(fault);
            }
        }
    }
}

/// Time left before `deadline`, or `None` when the stream has no budget (and so
/// no configured backpressure timeout).
fn remaining_until(deadline: Option<tokio::time::Instant>) -> Option<tokio::time::Duration> {
    deadline.map(|d| d.saturating_duration_since(tokio::time::Instant::now()))
}

/// Enqueue a command for the write bridge within the backpressure deadline.
/// A command that cannot be enqueued in time is dropped (a data chunk releases
/// its byte reservation) and reported as `E_BACKPRESSURE_TIMEOUT`. A closed
/// queue means the bridge is gone: the failure it recorded in `state` before
/// closing (a peer STOP_SENDING, a failed write) is what ended the half, and a
/// bridge that recorded none was reset locally.
async fn enqueue_before(
    tx: &mpsc::Sender<StreamCmd>,
    cmd: StreamCmd,
    deadline: Option<tokio::time::Instant>,
    state: Option<&WriteState>,
    budget: Option<&StreamBudget>,
) -> Result<()> {
    let sent = match remaining_until(deadline) {
        None => tx.send(cmd).await,
        Some(left) => match tokio::time::timeout(left, tx.send(cmd)).await {
            Ok(sent) => sent,
            Err(_) => {
                if let Some(b) = budget {
                    b.note_backpressure_timeout();
                }
                return Err(wt_from_reason("E_BACKPRESSURE_TIMEOUT"));
            }
        },
    };
    sent.map_err(|_| {
        state
            .and_then(WriteState::fault)
            .unwrap_or(StreamFault::Code("E_STREAM_RESET"))
            .into_napi()
    })
}

/// The point by which one admission step (reservation or enqueue) must finish.
fn admission_deadline(budget: Option<&StreamBudget>) -> Option<tokio::time::Instant> {
    budget.map(|b| {
        tokio::time::Instant::now() + tokio::time::Duration::from_millis(b.backpressure_timeout_ms)
    })
}

/// Commands sent from JS to the write bridge task. A reset is not one of them:
/// it is signalled through [`SendAbort`] so it cannot queue behind stalled data.
pub enum StreamCmd {
    /// Outbound stream data carrying its own byte-budget reservation, so a
    /// buffered write released on teardown cannot leak the budget.
    Data(StreamChunk),
    Finish,
    FinishWithAck(oneshot::Sender<std::result::Result<(), StreamFault>>),
}

/// Drop action for a stream bridge.
///
/// The hot accept path creates one guard per stream. Keeping the action as a
/// small enum avoids boxing a unique closure (and its allocation) for every
/// short-lived accepted stream.
enum StreamGuardAction {
    Client {
        metrics: Arc<crate::client::ClientMetrics>,
        bidi: bool,
    },
    Server {
        metrics: Arc<crate::server_metrics::ServerMetrics>,
        session: Arc<crate::session_registry::SessionMetrics>,
        bidi: bool,
        capacity_notify: Option<Arc<Notify>>,
    },
}

/// Refuses a peer-opened bidirectional stream: resets our half and stops the
/// peer's, both with WebTransport application code 0. Dropping the receive
/// half instead would make quinn send STOP_SENDING with raw code 0, outside
/// the WebTransport range.
pub(crate) fn refuse_peer_bidi((mut send, recv): (wtransport::SendStream, wtransport::RecvStream)) {
    let _ = send.reset(0);
    recv.stop(0);
}

/// Begin opening a stream only if the peer's QUIC stream credit allows it
/// now; otherwise refuse with `E_LIMIT_EXCEEDED` instead of waiting (W3C: an
/// open without `waitUntilAvailable` rejects when no stream is available, and
/// a waiting open is bounded by its caller). The first await of wtransport's
/// `open_bi`/`open_uni` is quinn's credit check, which decides on its first
/// poll and is cancel-safe, so a refused attempt opens nothing.
pub(crate) fn open_with_credit<T>(
    open: impl std::future::Future<Output = std::result::Result<T, wtransport::error::ConnectionError>>,
) -> std::result::Result<T, String> {
    use std::task::{Context, Poll, Waker};
    let mut open = std::pin::pin!(open);
    match open.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(Ok(opening)) => Ok(opening),
        Poll::Ready(Err(e)) => Err(crate::error::connection_error_message(&e)),
        Poll::Pending => Err(crate::error::peer_stream_credit_message()),
    }
}

/// The stream slot itself: released once, when the last [`StreamGuard`]
/// sharing it drops.
struct SlotRelease {
    action: StreamGuardAction,
    abandoned: AtomicBool,
}

/// One holder of a stream slot. A unidirectional stream has one; a
/// bidirectional stream has one per half ([`StreamGuard::share`]), so the
/// slot comes back only when both halves are done.
pub struct StreamGuard {
    slot: Arc<SlotRelease>,
    /// Set when the handle that owns this guard is finalised by the garbage
    /// collector with this half still open; see [`StreamGuard::mark_abandoned`].
    abandoned: bool,
    /// The same mark for a guard that has moved into a bridge task, where the
    /// handle can no longer reach it. Allocated only when a bridge starts.
    abandoned_watch: Option<Arc<AtomicBool>>,
}

impl StreamGuard {
    fn new(action: StreamGuardAction) -> Self {
        Self {
            slot: Arc::new(SlotRelease {
                action,
                abandoned: AtomicBool::new(false),
            }),
            abandoned: false,
            abandoned_watch: None,
        }
    }

    /// Releases a slot taken by `ClientMetrics::try_admit_stream`.
    pub fn client(metrics: Arc<crate::client::ClientMetrics>, bidi: bool) -> Self {
        Self::new(StreamGuardAction::Client { metrics, bidi })
    }

    pub fn server(
        metrics: Arc<crate::server_metrics::ServerMetrics>,
        session: Arc<crate::session_registry::SessionMetrics>,
        bidi: bool,
        capacity_notify: Option<Arc<Notify>>,
    ) -> Self {
        Self::new(StreamGuardAction::Server {
            metrics,
            session,
            bidi,
            capacity_notify,
        })
    }

    /// A second holder of the same slot, for the other half of a
    /// bidirectional stream. Its abandoned mark is its own.
    pub fn share(&self) -> Self {
        Self {
            slot: Arc::clone(&self.slot),
            abandoned: false,
            abandoned_watch: None,
        }
    }

    /// Records that the slot is being given back by garbage collection: the
    /// application dropped the stream with this half still open. Counted in
    /// `streamsAbandoned` when the slot is released.
    pub fn mark_abandoned(&mut self) {
        self.abandoned = true;
    }

    /// A flag the owning handle keeps once the guard moves into a bridge task;
    /// setting it has the effect of [`StreamGuard::mark_abandoned`].
    pub fn abandoned_watch(&mut self) -> Arc<AtomicBool> {
        Arc::clone(
            self.abandoned_watch
                .get_or_insert_with(|| Arc::new(AtomicBool::new(false))),
        )
    }
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let abandoned = self.abandoned
            || self
                .abandoned_watch
                .as_ref()
                .is_some_and(|watch| watch.load(Ordering::Acquire));
        if abandoned {
            self.slot.abandoned.store(true, Ordering::Release);
        }
    }
}

impl Drop for SlotRelease {
    fn drop(&mut self) {
        let abandoned = self.abandoned.load(Ordering::Acquire);
        match &self.action {
            StreamGuardAction::Client { metrics, bidi } => {
                metrics.streams_active.fetch_sub(1, Ordering::Relaxed);
                if abandoned {
                    metrics.record_stream_abandoned();
                }
                let counter = if *bidi {
                    &metrics.streams_bidi_active
                } else {
                    &metrics.streams_uni_active
                };
                counter.fetch_sub(1, Ordering::AcqRel);
            }
            StreamGuardAction::Server {
                metrics,
                session,
                bidi,
                capacity_notify,
            } => {
                metrics.streams_active.fetch_sub(1, Ordering::Relaxed);
                let counter = if *bidi {
                    &session.streams_bidi_active
                } else {
                    &session.streams_uni_active
                };
                counter.fetch_sub(1, Ordering::Relaxed);
                if abandoned {
                    metrics.record_stream_abandoned();
                    session.streams_abandoned.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(notify) = capacity_notify {
                    notify.notify_waiters();
                }
            }
        }
    }
}

/// Byte-accounted budget for stream data in transit through channels.
/// Three-level reservation: global → session → stream.
/// Reserve before enqueue, release after dequeue.
///
/// Sending and receiving draw on separate halves of the session and global
/// caps (`direction`), and a bidi stream's two directions have separate
/// per-stream counters. With one shared budget, writes queued faster than the
/// peer drained them filled it, the receive side could no longer reserve,
/// nothing was read, and both peers stalled until E_BACKPRESSURE_TIMEOUT. Each
/// direction gets the whole per-stream cap; the halved session and global caps
/// keep the worst case at the configured totals.
#[derive(Clone)]
pub struct StreamBudget {
    pub server_metrics: Arc<crate::server_metrics::ServerMetrics>,
    pub session_metrics: Arc<crate::session_registry::SessionMetrics>,
    pub stream_queued: Arc<AtomicU64>,
    pub max_global: u64,
    pub max_session: u64,
    pub max_stream: u64,
    /// Notified whenever budget is released, so a recv loop parked on a full
    /// budget can wake and retry instead of resetting the stream (lossless
    /// backpressure). Defaults via `StreamBudget::new_notify()`.
    pub capacity_notify: Arc<tokio::sync::Notify>,
    /// Max time a send may park waiting for budget headroom before yielding
    /// E_BACKPRESSURE_TIMEOUT (reliable-stream backpressure bound).
    pub backpressure_timeout_ms: u64,
    /// Which half of the session and global caps this budget draws on.
    pub direction: BudgetDirection,
    /// A client session's log, told when a wait on this budget times out.
    pub(crate) client_log: Option<Arc<crate::client_log::ClientLog>>,
}

/// The direction a stream budget accounts for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BudgetDirection {
    /// Bytes received from the peer and queued for JavaScript.
    Receive,
    /// Bytes written by JavaScript and queued for the transport.
    Send,
}

/// Configuration retained by an accepted stream before JS consumes it.
///
/// Accepted server streams can be created and released without ever starting
/// a read/write bridge. Keep only the shared metrics and scalar limits in that
/// deferred state; the per-stream counter and notifier are allocated when the
/// first bridge actually starts.
#[derive(Clone)]
pub struct DeferredStreamBudgetConfig {
    server_metrics: Arc<crate::server_metrics::ServerMetrics>,
    session_metrics: Arc<crate::session_registry::SessionMetrics>,
    max_global: u64,
    max_session: u64,
    max_stream: u64,
    backpressure_timeout_ms: u64,
}

impl DeferredStreamBudgetConfig {
    pub fn new(
        server_metrics: Arc<crate::server_metrics::ServerMetrics>,
        session_metrics: Arc<crate::session_registry::SessionMetrics>,
        max_global: u64,
        max_session: u64,
        max_stream: u64,
        backpressure_timeout_ms: u64,
    ) -> Self {
        Self {
            server_metrics,
            session_metrics,
            max_global,
            max_session,
            max_stream,
            backpressure_timeout_ms,
        }
    }

    fn materialize(self) -> StreamBudget {
        StreamBudget {
            server_metrics: self.server_metrics,
            session_metrics: self.session_metrics,
            stream_queued: Arc::new(AtomicU64::new(0)),
            max_global: self.max_global,
            max_session: self.max_session,
            max_stream: self.max_stream,
            capacity_notify: StreamBudget::new_notify(),
            direction: BudgetDirection::Receive,
            backpressure_timeout_ms: self.backpressure_timeout_ms,
            client_log: None,
        }
    }
}

/// Fallback re-check interval for budget waits: bounds how long a stream can
/// stay parked when a *sibling* stream freed shared global/session budget (whose
/// release notifies its own per-stream notifier, not the waiter's).
const BUDGET_POLL_INTERVAL: tokio::time::Duration = tokio::time::Duration::from_millis(50);
// Read streams in bounded chunks. A per-bridge scratch buffer is retained for
// the lifetime of each accepted stream, so keep it below the app-level queue
// budget while preserving arbitrary payload delivery through repeated reads.
pub(crate) const STREAM_READ_BUFFER_BYTES: usize = 4 * 1024;

/// Consume a QUIC receive stream without allocating a bridge or copying the
/// payload into a JS-visible buffer. The caller owns the stream accounting
/// guard and decides how to report the result.
pub(crate) async fn discard_recv_stream(
    mut recv_stream: wtransport::RecvStream,
    scratch: &mut [u8],
) -> std::result::Result<(), String> {
    loop {
        match recv_stream.read(scratch).await {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(()),
            Err(error) => return Err(StreamFault::from_read(&error).code().to_string()),
        }
    }
}

/// Consume a native black-hole stream to EOF without copying payload bytes
/// into an application buffer. Quinn's chunk API hands out the received bytes
/// for the duration of the loop iteration; dropping each chunk immediately
/// preserves full delivery/error accounting while avoiding a temporary copy.
pub(crate) async fn discard_recv_stream_zero_copy(
    mut recv_stream: wtransport::RecvStream,
) -> std::result::Result<(), String> {
    loop {
        match recv_stream
            .quic_stream_mut()
            .read_chunk(STREAM_READ_BUFFER_BYTES, true)
            .await
        {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(()),
            Err(error) => {
                return Err(StreamFault::from_quic_read(&error).code().to_string());
            }
        }
    }
}

const STREAM_CHANNEL_CAPACITY: usize = 256;

// Accepted server streams are exposed lazily, but a probe or application can
// still call `read()` on many of them at once. Keep the native receive bridge
// fan-out bounded so that each concurrent stream cannot create an unbounded
// burst of Tokio tasks, channels, and scratch buffers. Streams beyond this
// limit remain in their deferred state and naturally apply QUIC backpressure
// until an earlier bridge completes or is disposed.
const DEFERRED_READ_BRIDGE_CAPACITY: usize = 64;
static DEFERRED_READ_BRIDGES: Lazy<Arc<Semaphore>> =
    Lazy::new(|| Arc::new(Semaphore::new(DEFERRED_READ_BRIDGE_CAPACITY)));

// These counters intentionally track the NAPI stream-handle objects, not the
// Tokio bridge tasks.  The server drain metrics already prove that bridge
// owners and their task guards have gone away; these counters tell us whether
// the JS-visible native handles are still retained after the facade closes.
static LIVE_BIDI_HANDLES: AtomicUsize = AtomicUsize::new(0);
static LIVE_UNI_SEND_HANDLES: AtomicUsize = AtomicUsize::new(0);
static LIVE_UNI_RECV_HANDLES: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn live_native_stream_handles() -> (usize, usize, usize) {
    (
        LIVE_BIDI_HANDLES.load(Ordering::Relaxed),
        LIVE_UNI_SEND_HANDLES.load(Ordering::Relaxed),
        LIVE_UNI_RECV_HANDLES.load(Ordering::Relaxed),
    )
}

impl StreamBudget {
    fn note_backpressure_timeout(&self) {
        if let Some(log) = &self.client_log {
            log.emit(crate::client_log::ClientLogEvent::BackpressureTimeout(
                match self.direction {
                    BudgetDirection::Send => crate::client_log::BackpressureOp::StreamWrite,
                    BudgetDirection::Receive => crate::client_log::BackpressureOp::StreamRead,
                },
            ));
        }
    }

    /// Fresh capacity notifier for a new stream budget.
    pub fn new_notify() -> Arc<tokio::sync::Notify> {
        Arc::new(tokio::sync::Notify::new())
    }

    /// Reserve `n` bytes, parking (lossless backpressure) until capacity frees
    /// or the backpressure deadline elapses. Returns true iff reserved.
    ///
    /// `capacity_notify` is per-stream, but the global/session tiers of the
    /// budget are shared across sibling streams whose releases notify their own
    /// notifier, not this one. So each wait is also capped at
    /// `BUDGET_POLL_INTERVAL` to re-check the shared tiers even when only a
    /// sibling freed capacity — the own-notify fast path still wakes
    /// immediately for the common case.
    pub async fn reserve_or_wait(&self, n: u64) -> bool {
        let deadline = tokio::time::Instant::now()
            + tokio::time::Duration::from_millis(self.backpressure_timeout_ms);
        self.reserve_or_wait_until(n, deadline).await
    }

    async fn reserve_or_wait_until(&self, n: u64, deadline: tokio::time::Instant) -> bool {
        loop {
            if self.try_reserve(n) {
                return true;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                self.note_backpressure_timeout();
                return false;
            }
            // Register wakeup before re-checking so a release() between the
            // failed try_reserve and the await cannot be lost.
            let notified = self.capacity_notify.notified();
            tokio::pin!(notified);
            if self.try_reserve(n) {
                return true;
            }
            let wait = (deadline - now).min(BUDGET_POLL_INTERVAL);
            let _ = tokio::time::timeout(wait, notified).await;
        }
    }
}

enum RecvReserveOutcome {
    Reserved,
    TimedOut,
    Stopped(Option<u32>),
}

/// Bounded receive-side reservation: parks until capacity frees, the
/// backpressure deadline elapses, or the JS side stops the stream.
///
/// The deadline is load-bearing for memory: an abandoned reader frees no
/// capacity, so an unbounded park left the bridge task alive forever, kept
/// the pending JS `read()` unsettled, and its napi self-reference pinned the
/// stream handle (plus its native channels and budget) across session close
/// and every GC. A reader that consumes anything within
/// `backpressure_timeout_ms` keeps the stream.
async fn reserve_for_recv(
    budget: &StreamBudget,
    sz: u64,
    stop_rx: &mut oneshot::Receiver<u32>,
) -> RecvReserveOutcome {
    let _probe = await_probe::enter(&await_probe::BRIDGE_BUDGET_WAIT);
    tokio::select! {
        reserved = budget.reserve_or_wait(sz) => {
            if reserved {
                RecvReserveOutcome::Reserved
            } else {
                RecvReserveOutcome::TimedOut
            }
        }
        code = stop_rx => RecvReserveOutcome::Stopped(code.ok()),
    }
}

impl StreamBudget {
    /// The largest single reservation this budget can ever grant.
    pub fn max_reservation(&self) -> u64 {
        self.max_stream
            .min(Self::half(self.max_session))
            .min(Self::half(self.max_global))
    }

    /// Each direction's share of a session or global cap.
    fn half(cap: u64) -> u64 {
        (cap / 2).max(1)
    }

    fn global_counter(&self) -> &AtomicU64 {
        match self.direction {
            BudgetDirection::Receive => &self.server_metrics.queued_bytes_global,
            BudgetDirection::Send => &self.server_metrics.queued_bytes_global_send,
        }
    }

    fn session_counter(&self) -> &AtomicU64 {
        match self.direction {
            BudgetDirection::Receive => &self.session_metrics.queued_bytes,
            BudgetDirection::Send => &self.session_metrics.queued_bytes_send,
        }
    }

    /// The budget the send direction of the same stream reserves against: the
    /// same limits, its own per-stream counter and notifier, and the send
    /// halves of the session and global caps.
    pub fn for_send(&self) -> StreamBudget {
        StreamBudget {
            stream_queued: Arc::new(AtomicU64::new(0)),
            capacity_notify: StreamBudget::new_notify(),
            direction: BudgetDirection::Send,
            ..self.clone()
        }
    }

    fn try_counter(counter: &AtomicU64, n: u64, max: u64) -> bool {
        counter
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |c| {
                c.checked_add(n)
                    .and_then(|next| (next <= max).then_some(next))
            })
            .is_ok()
    }

    pub fn try_reserve(&self, n: u64) -> bool {
        let global = self.global_counter();
        let session = self.session_counter();
        if !Self::try_counter(global, n, Self::half(self.max_global)) {
            return false;
        }
        if !Self::try_counter(session, n, Self::half(self.max_session)) {
            global.fetch_sub(n, Ordering::Relaxed);
            return false;
        }
        if !Self::try_counter(&self.stream_queued, n, self.max_stream) {
            session.fetch_sub(n, Ordering::Relaxed);
            global.fetch_sub(n, Ordering::Relaxed);
            return false;
        }
        true
    }

    pub fn release(&self, n: u64) {
        self.stream_queued.fetch_sub(n, Ordering::Relaxed);
        self.session_counter().fetch_sub(n, Ordering::Relaxed);
        self.global_counter().fetch_sub(n, Ordering::Relaxed);
        // Wake any recv loop parked waiting for budget headroom.
        self.capacity_notify.notify_waiters();
    }
}

/// A queued inbound stream chunk that owns its byte-budget reservation.
///
/// Mirrors `DatagramSlot`: the three-tier (global/session/stream) reservation
/// is released exactly once — when the consumer drops the chunk after dequeue,
/// or when the read channel is dropped on stream/session teardown (buffered
/// chunks release their own bytes). This makes the reservation impossible to
/// leak on any teardown path.
pub struct StreamChunk {
    data: StreamData,
    budget: Option<StreamBudget>,
    reserved: u64,
}

enum StreamData {
    Owned(Vec<u8>),
    Shared(bytes::Bytes),
}

impl StreamChunk {
    pub fn new(data: Vec<u8>, budget: Option<StreamBudget>, reserved: u64) -> Self {
        Self {
            data: StreamData::Owned(data),
            budget,
            reserved,
        }
    }

    /// A chunk over the transport's refcounted buffer. Only the synchronous
    /// deferred-read path uses this: the chunk is taken immediately, so the
    /// parent recv buffer is never pinned in a queue.
    pub fn new_shared(data: bytes::Bytes, budget: Option<StreamBudget>, reserved: u64) -> Self {
        Self {
            data: StreamData::Shared(data),
            budget,
            reserved,
        }
    }

    /// Move the payload out. The reservation is still released when the chunk is
    /// dropped at the end of the caller's scope.
    pub fn take(mut self) -> Vec<u8> {
        match std::mem::replace(&mut self.data, StreamData::Owned(Vec::new())) {
            StreamData::Owned(v) => v,
            StreamData::Shared(b) => b.to_vec(),
        }
    }

    /// Move the payload out refcounted, copy-free from either arm.
    pub fn take_bytes(mut self) -> bytes::Bytes {
        match std::mem::replace(&mut self.data, StreamData::Owned(Vec::new())) {
            StreamData::Owned(v) => bytes::Bytes::from(v),
            StreamData::Shared(b) => b,
        }
    }

    /// Borrow the payload while keeping the reservation held (write bridge: the
    /// budget stays reserved until the write completes and the chunk drops).
    pub fn as_bytes(&self) -> &[u8] {
        match &self.data {
            StreamData::Owned(v) => v,
            StreamData::Shared(b) => b,
        }
    }
}

impl Drop for StreamChunk {
    fn drop(&mut self) {
        if self.reserved > 0 {
            if let Some(ref b) = self.budget {
                b.release(self.reserved);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Receive-side chunk batching
// ---------------------------------------------------------------------------

/// Upper bound on one batched crossing, whatever the caller asks for. Beyond
/// this a larger budget buys nothing — the engine allocation per crossing grows
/// with it — and one stream could pin an arbitrarily large payload.
pub(crate) const STREAM_BATCH_MAX_BYTES: usize = 1024 * 1024;

/// The byte budget for one batched crossing, reconciled against the per-stream
/// receive window.
///
/// `max_stream` is `maxQueuedBytesPerStream`, the same limit `transport_memory`
/// derives `stream_receive_window` from, so a budget above it can never be
/// filled and only inflates the JS-side allocation. The floor is one byte, not
/// zero: a batch that cannot fit anything would park forever on its first chunk
/// (the datagram park-forever class, 5ad0245).
fn resolve_batch_budget(requested: u32, budget: Option<&StreamBudget>) -> usize {
    let window = budget
        .map(|b| usize::try_from(b.max_stream).unwrap_or(usize::MAX))
        .unwrap_or(STREAM_BATCH_MAX_BYTES);
    let cap = STREAM_BATCH_MAX_BYTES.min(window).max(1);
    (requested as usize).clamp(1, cap)
}

/// Poll a future exactly once, taking its output only if it is already ready.
///
/// This is the "take only what is already there" primitive for the deferred
/// direct path, which has no queue of its own to `try_recv` from. Quinn
/// documents `read_chunk` as cancel-safe, so a `Pending` poll consumes nothing
/// and dropping the future loses no data. The noop waker it registers replaces
/// quinn's blocked-reader entry for this stream, which is harmless: we hold the
/// stream exclusively, and the next read registers a real waker before parking,
/// re-reading the assembler from scratch.
fn poll_once<F: std::future::Future>(fut: F) -> Option<F::Output> {
    let mut fut = std::pin::pin!(fut);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match fut.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(value) => Some(value),
        std::task::Poll::Pending => None,
    }
}

/// One receive-side crossing's worth of stream data, delivered to JavaScript as
/// a single `Uint8Array`.
///
/// The chunks stay alive until `to_napi_value` has copied them into the engine's
/// allocation, so every three-tier byte reservation behind them is released on
/// JS consumption and never at coalesce time. The copy into that allocation is
/// the only copy the bytes pay, which is what keeps coalescing compatible with
/// the refcounted-payload flow.
pub struct CoalescedChunks {
    chunks: Vec<StreamChunk>,
    len: usize,
}

impl CoalescedChunks {
    /// Total payload bytes across the chunks.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[cfg(test)]
    pub(crate) fn for_tests(bytes: Vec<u8>) -> Self {
        Self::new(vec![StreamChunk::new(bytes, None, 0)])
    }

    #[cfg(test)]
    pub(crate) fn from_chunks_for_tests(chunks: Vec<StreamChunk>) -> Self {
        Self::new(chunks)
    }

    fn new(chunks: Vec<StreamChunk>) -> Self {
        let len = chunks.iter().map(|chunk| chunk.as_bytes().len()).sum();
        Self { chunks, len }
    }

    fn copy_to(&self, dst: &mut [u8]) {
        let mut at = 0;
        for chunk in &self.chunks {
            let bytes = chunk.as_bytes();
            dst[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        }
    }

    /// The bytes as one owned allocation, for the external-handover arm. Taken
    /// by reference so the chunks — and their reservations — outlive the
    /// handover itself.
    fn to_contiguous(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len);
        for chunk in &self.chunks {
            out.extend_from_slice(chunk.as_bytes());
        }
        out
    }
}

impl napi::bindgen_prelude::TypeName for CoalescedChunks {
    fn type_name() -> &'static str {
        "Uint8Array"
    }

    fn value_type() -> napi::ValueType {
        napi::ValueType::Object
    }
}

impl napi::bindgen_prelude::ToNapiValue for CoalescedChunks {
    unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
        use crate::payload_buffer::{
            empty_payload_value, engine_owned_arraybuffer, engine_owned_buffer,
            external_payload_to_napi_value, payload_delivery_mode, plan_delivery,
            PayloadDeliveryPlan,
        };
        let len = val.len;
        match plan_delivery(len, payload_delivery_mode()) {
            PayloadDeliveryPlan::Empty => unsafe { empty_payload_value(env) },
            PayloadDeliveryPlan::EngineOwnedArrayBuffer => unsafe {
                engine_owned_arraybuffer(env, len, |dst| val.copy_to(dst))
            },
            PayloadDeliveryPlan::EngineOwnedBufferCopy => unsafe {
                engine_owned_buffer(env, len, |dst| val.copy_to(dst))
            },
            PayloadDeliveryPlan::ExternalAccounted => unsafe {
                external_payload_to_napi_value(env, val.to_contiguous(), len)
            },
        }
    }
}

/// The pieces of a receive handle a bridged batch read needs. Both stream
/// handles carry the same shape, so the batch lane is written once.
struct BridgeReadCtx<'a> {
    read_rx: &'a Mutex<Option<Arc<TokioMutex<mpsc::Receiver<StreamChunk>>>>>,
    read_error_slot: Option<&'a ReadErrorSlot>,
    deferred_read_error_slot: &'a Mutex<Option<ReadErrorSlot>>,
    read_abort: &'a Notify,
    read_aborted: &'a AtomicBool,
}

/// Take everything already queued on a receive bridge, up to `max_bytes`.
///
/// Parks only for the first chunk — H7's rule: no timer, no fill wait, so a
/// batch is exactly what had already arrived by the time the first chunk did.
/// A closed channel is never consumed here: `try_recv` leaves the terminal
/// state on the receiver, so the next read re-observes it as EOF or the stored
/// error code. Bytes first, terminal event separate, never merged.
async fn read_bridge_batch(
    ctx: BridgeReadCtx<'_>,
    max_bytes: usize,
) -> Result<Option<CoalescedChunks>> {
    let read_rx = ctx
        .read_rx
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream read lock poisoned"))?
        .as_ref()
        .cloned()
        .ok_or_else(|| wt_from_reason("E_STREAM_RESET"))?;
    let mut rx = read_rx.lock().await;
    let read_abort = ctx.read_abort.notified();
    tokio::pin!(read_abort);
    if ctx.read_aborted.load(Ordering::Acquire) {
        return Err(wt_from_reason("E_STREAM_RESET"));
    }
    let first = tokio::select! {
        value = rx.recv() => value,
        _ = &mut read_abort => {
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
    };
    let Some(first) = first else {
        let deferred_slot = ctx
            .deferred_read_error_slot
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        if let Some(slot) = ctx.read_error_slot.or(deferred_slot.as_ref()) {
            if let Ok(guard) = slot.lock() {
                if let Some(fault) = *guard {
                    return Err(fault.into_napi());
                }
            }
        }
        return Ok(None);
    };

    let mut total = first.as_bytes().len();
    let mut chunks = vec![first];
    while total < max_bytes {
        let Ok(chunk) = rx.try_recv() else {
            break;
        };
        total += chunk.as_bytes().len();
        chunks.push(chunk);
    }
    Ok(Some(CoalescedChunks::new(chunks)))
}

/// The pieces of a receive handle a deferred-direct batch read needs.
struct DirectReadCtx<'a> {
    ownership: &'a ReadOwnership,
    deferred_recv: &'a Mutex<Option<(wtransport::RecvStream, StreamGuard)>>,
    budget: &'a Mutex<Option<StreamBudget>>,
    deferred_budget: &'a Mutex<Option<DeferredStreamBudgetConfig>>,
    read_abort: &'a Notify,
    read_aborted: &'a AtomicBool,
    deferred_terminal: &'a TerminalLatch,
    /// Bytes handed to JS by deferred-direct reads; the base a later native
    /// sink resumes its `streamByteOffset` from (RFC_STREAM_SINK §6).
    direct_bytes_consumed: &'a AtomicU64,
}

/// Where the terminal event of a deferred-direct stream is remembered when a
/// batch runs into it while it still has bytes to hand back.
///
/// The batch contract is bytes-then-terminal: a batch that meets EOF or a reset
/// delivers the bytes it has and leaves the terminal event for the next call.
/// For EOF that needs no bookkeeping — quinn latches `all_data_read` and every
/// later read re-reports `Ok(None)`. A reset is *not* sticky the same way:
/// `poll_read_generic` sets `all_data_read` alongside `reset` on the no-data
/// reset branch and then short-circuits on `all_data_read` before it ever
/// consults `reset`, so the second read of a reset stream reports a clean EOF.
/// Reading the error is therefore consuming it, and the batch loop has to hold
/// on to what it consumed.
///
/// Sticky by construction: the first terminal code wins and is never cleared,
/// so every read after the batch that swallowed it reports the same event
/// rather than a truncation dressed up as a clean end of stream.
#[derive(Default)]
struct TerminalLatch(Mutex<Option<StreamFault>>);

impl TerminalLatch {
    /// Remember `fault` unless something terminal is already remembered.
    fn set(&self, fault: StreamFault) {
        if let Ok(mut slot) = self.0.lock() {
            slot.get_or_insert(fault);
        }
    }

    /// The remembered terminal fault, if a batch consumed one.
    fn get(&self) -> Option<StreamFault> {
        self.0.lock().ok().and_then(|slot| *slot)
    }
}

/// What one poll of the batch loop's `read_chunk` means for the batch.
enum BatchStep {
    /// Bytes to add to the batch.
    Take(bytes::Bytes),
    /// Nothing more is available right now; end the batch, nothing consumed.
    Stop,
    /// A terminal event was consumed by this poll. End the batch, hand back the
    /// bytes already collected, and remember the code for the next read.
    Terminal(StreamFault),
}

/// Classify a single `poll_once(read_chunk(..))` result.
///
/// `Pending` and EOF end the batch with nothing to remember. An `Err` is the
/// case the lever originally dropped on the floor: polling it to completion
/// consumes it, so it must be carried out of the loop rather than discarded.
fn classify_batch_poll(
    polled: Option<
        std::result::Result<Option<wtransport::quinn::Chunk>, wtransport::quinn::ReadError>,
    >,
) -> BatchStep {
    match polled {
        None => BatchStep::Stop,
        Some(Ok(None)) => BatchStep::Stop,
        Some(Ok(Some(chunk))) => BatchStep::Take(chunk.bytes),
        Some(Err(error)) => BatchStep::Terminal(StreamFault::from_quic_read(&error)),
    }
}

/// The batched twin of `read_deferred_direct`: park for the first chunk exactly
/// as the single-chunk lane does, then take whatever else quinn's assembler
/// already holds without ever waiting for more.
///
/// Returns `Ok(None)` when the stream is not deferred (the caller falls back to
/// the bridge), `Ok(Some(None))` at EOF, `Ok(Some(Some(batch)))` with data.
async fn read_deferred_direct_batch(
    ctx: DirectReadCtx<'_>,
    requested_bytes: u32,
) -> Result<Option<Option<CoalescedChunks>>> {
    // A terminal event an earlier batch consumed is reported here, before the
    // stream is touched: quinn cannot re-report a reset, so this latch is the
    // only remaining record of it.
    if let Some(fault) = ctx.deferred_terminal.get() {
        return Err(fault.into_napi());
    }
    // The ownership gate replaces "was the deferred slot occupied" as the
    // direct-read admission check: only a `Deferred` readable half may be
    // read directly, and claiming it is atomic, so a concurrent sink open or
    // second reader observes `DirectReadActive` instead of an ambiguous
    // empty slot.
    if !ctx.ownership.begin_direct_read() {
        return Ok(None);
    }
    let pending = ctx
        .deferred_recv
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
        .take();
    let Some((mut recv_stream, guard)) = pending else {
        // Teardown emptied the slot between the claim and the take.
        ctx.ownership.direct_read_lost();
        return Ok(None);
    };
    if ctx.read_aborted.load(Ordering::Acquire) {
        recv_stream.stop(0);
        drop(guard);
        ctx.ownership.end_direct_read_consumed();
        return Err(wt_from_reason("E_STREAM_RESET"));
    }

    let budget = installed_budget(ctx.budget, ctx.deferred_budget)?;
    let max_bytes = resolve_batch_budget(requested_bytes, budget.as_ref());

    let notified = ctx.read_abort.notified();
    tokio::pin!(notified);
    let _probe_direct = await_probe::enter(&await_probe::DIRECT_QUINN_READ);
    let first_len = max_bytes.min(STREAM_READ_BUFFER_BYTES);
    let result = tokio::select! {
        value = recv_stream.quic_stream_mut().read_chunk(first_len, true) => value,
        _ = &mut notified => {
            recv_stream.stop(0);
            drop(guard);
            ctx.ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
    };
    let read_result = match result {
        Ok(value) => value,
        Err(error) => {
            drop(guard);
            ctx.ownership.end_direct_read_consumed();
            return Err(StreamFault::from_quic_read(&error).into_napi());
        }
    };
    let Some(chunk_bytes) = read_result.map(|chunk| chunk.bytes) else {
        drop(guard);
        ctx.ownership.end_direct_read_consumed();
        return Ok(Some(None));
    };
    let n = chunk_bytes.len();
    if let Some(ref b) = budget {
        if should_reset_on_oversized_chunk(n as u64, &Some(b.clone())) {
            recv_stream.stop(0);
            drop(guard);
            ctx.ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
        if !{
            let _probe = await_probe::enter(&await_probe::DIRECT_BUDGET_WAIT);
            b.reserve_or_wait(n as u64).await
        } {
            recv_stream.stop(0);
            drop(guard);
            ctx.ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_BACKPRESSURE_TIMEOUT"));
        }
    }
    if ctx.read_aborted.load(Ordering::Acquire) {
        if let Some(ref b) = budget {
            b.release(n as u64);
        }
        recv_stream.stop(0);
        drop(guard);
        ctx.ownership.end_direct_read_consumed();
        return Err(wt_from_reason("E_STREAM_RESET"));
    }

    let mut total = n;
    let mut chunks = vec![StreamChunk::new_shared(
        chunk_bytes,
        budget.clone(),
        n as u64,
    )];
    while total < max_bytes {
        let want = (max_bytes - total).min(STREAM_READ_BUFFER_BYTES);
        // Reserve before reading, never after: reserving afterwards would leave
        // a chunk in hand with nowhere to account it, and parking on the budget
        // mid-batch is exactly the wait this lever exists to remove. The excess
        // over what the read actually yields is given straight back.
        if let Some(ref b) = budget {
            if !b.try_reserve(want as u64) {
                break;
            }
        }
        let polled = poll_once(recv_stream.quic_stream_mut().read_chunk(want, true));
        // Pending means nothing more is queued, and EOF genuinely is sticky in
        // quinn — both end the batch with nothing to carry. A reset is not
        // sticky, so polling it consumed it: latch it for the next read instead
        // of dropping it, which would downgrade a reset to a clean EOF.
        let step = classify_batch_poll(polled);
        let chunk_bytes = match step {
            BatchStep::Take(bytes) => bytes,
            BatchStep::Stop => {
                if let Some(ref b) = budget {
                    b.release(want as u64);
                }
                break;
            }
            BatchStep::Terminal(fault) => {
                if let Some(ref b) = budget {
                    b.release(want as u64);
                }
                ctx.deferred_terminal.set(fault);
                break;
            }
        };
        let taken = chunk_bytes.len();
        if let Some(ref b) = budget {
            b.release((want - taken) as u64);
        }
        total += taken;
        chunks.push(StreamChunk::new_shared(
            chunk_bytes,
            budget.clone(),
            taken as u64,
        ));
    }

    let batch = CoalescedChunks::new(chunks);
    ctx.direct_bytes_consumed
        .fetch_add(total as u64, Ordering::Relaxed);
    let mut deferred = ctx
        .deferred_recv
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?;
    if ctx.read_aborted.load(Ordering::Acquire) {
        recv_stream.stop(0);
        drop(guard);
        ctx.ownership.end_direct_read_consumed();
    } else {
        *deferred = Some((recv_stream, guard));
        ctx.ownership.end_direct_read_keep();
    }
    Ok(Some(Some(batch)))
}

// ---------------------------------------------------------------------------
// Native stream sink surface (RFC_STREAM_SINK phase 3)
// ---------------------------------------------------------------------------

/// Per-handle record of an opened sink. The task owns the transport stream
/// and the ring writer; this is the main thread's view of it. The SAB
/// reference is the lifetime anchor for the ring memory: it is released only
/// on the JS thread, only after the task's exit was observed
/// (`sink_release_buffer`), so a native writer never outlives its buffer.
pub(crate) struct ActiveSink {
    stop: Arc<SinkStop>,
    exited: Arc<SinkStop>,
    counters: Arc<SinkCounters>,
    buffer_ref: SinkBufferRef,
}

/// The sink's SharedArrayBuffer pin, shared between the handle (the
/// `sinkReleaseBuffer` fast path) and the task's exit callback. Whichever
/// takes the `Option` first unrefs it; the other finds it empty.
type SinkBufferRef = Arc<Mutex<Option<CountedRef>>>;

/// Strong N-API references to sink buffers that have not been unref'd yet.
/// `napi::Ref` does not unref on drop, so this is the only witness that every
/// reference taken at open is eventually given back.
static SINK_BUFFER_REFS_LIVE: AtomicUsize = AtomicUsize::new(0);

/// Live sink-buffer references in this process. Unconditionally compiled like
/// the other `*_for_tests` / snapshot seams in this crate (the
/// `webtransport_test_seams` feature is not enabled by any build the TS suites
/// load); the cost is one atomic.
#[napi]
pub fn sink_buffer_refs_live_for_tests() -> u32 {
    SINK_BUFFER_REFS_LIVE.load(Ordering::Acquire) as u32
}

struct CountedRef(napi::Ref<()>);

impl CountedRef {
    fn new(env: Env, sab: &JsTypedArray) -> Result<Self> {
        let inner = env.create_reference(sab)?;
        SINK_BUFFER_REFS_LIVE.fetch_add(1, Ordering::AcqRel);
        Ok(Self(inner))
    }

    fn release(mut self, env: Env) {
        let _ = self.0.unref(env);
        SINK_BUFFER_REFS_LIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Take the pin out of `slot` and unref it. Idempotent; JS thread only.
fn release_sink_buffer_ref(env: Env, slot: &Mutex<Option<CountedRef>>) {
    let taken = match slot.lock() {
        Ok(mut guard) => guard.take(),
        Err(poisoned) => poisoned.into_inner().take(),
    };
    if let Some(buffer_ref) = taken {
        buffer_ref.release(env);
    }
}

/// The pieces of a receive handle a sink open needs; both handle shapes
/// carry them, so the open path is written once (DirectReadCtx precedent).
struct SinkOpenCtx<'a> {
    ownership: &'a ReadOwnership,
    deferred_recv: &'a Mutex<Option<(wtransport::RecvStream, StreamGuard)>>,
    deferred_terminal: &'a TerminalLatch,
    direct_bytes_consumed: &'a AtomicU64,
    sink: &'a Mutex<Option<Arc<ActiveSink>>>,
    runtime: BridgeRuntime,
}

fn sink_of(slot: &Mutex<Option<Arc<ActiveSink>>>) -> Option<Arc<ActiveSink>> {
    slot.lock().ok().and_then(|guard| guard.clone())
}

fn fire_sink_stop(slot: &Mutex<Option<Arc<ActiveSink>>>) {
    if let Some(sink) = sink_of(slot) {
        sink.stop.fire();
    }
}

/// Open a native read sink on a deferred readable half. Sync and
/// reject-free: every failure comes back as its code string, and a failure
/// after the ownership claim rolls the stream back into the deferred slot.
fn open_read_sink_common(
    env: Env,
    sab: JsTypedArray,
    options: NativeStreamSinkOptions,
    ctx: SinkOpenCtx<'_>,
) -> napi::bindgen_prelude::Either<StreamSinkOpenInfo, String> {
    use napi::bindgen_prelude::Either;
    if sink_of(ctx.sink).is_some() {
        return Either::B("E_SINK_ALREADY_OPEN".to_string());
    }
    // A latched terminal means reads already consumed the stream's end; a
    // sink must not open past it (the latch is invisible to the ring).
    if ctx.deferred_terminal.get().is_some() {
        return Either::B("E_SINK_READ_ACTIVE".to_string());
    }
    let resolved = match resolve_sink_options(&options) {
        Ok(resolved) => resolved,
        Err(code) => return Either::B(code),
    };
    let framing = match resolved.framing.clone().map(Deframer::new).transpose() {
        Ok(framing) => framing,
        Err(code) => return Either::B(code),
    };
    let Some(slot) = try_acquire_sink_slot() else {
        return Either::B("E_SINK_LIMIT".to_string());
    };
    if let Err(state) = ctx.ownership.try_claim_sink() {
        return Either::B(
            match state {
                ReadOwnershipState::DirectReadActive | ReadOwnershipState::Bridged => {
                    "E_SINK_READ_ACTIVE"
                }
                ReadOwnershipState::Sink => "E_SINK_ALREADY_OPEN",
                _ => "E_STREAM_RESET",
            }
            .to_string(),
        );
    }
    let pending = match ctx.deferred_recv.lock() {
        Ok(mut guard) => guard.take(),
        Err(_) => {
            ctx.ownership.release_sink_claim();
            return Either::B("E_INTERNAL: deferred stream lock poisoned".to_string());
        }
    };
    let Some((recv_stream, stream_guard)) = pending else {
        // Teardown emptied the slot between the claim and the take.
        ctx.ownership.mark_consumed();
        return Either::B("E_STREAM_RESET".to_string());
    };
    // Failure past this point puts the stream back before releasing the
    // claim, preserving the Deferred => slot-occupied invariant.
    let rollback = |recv_stream: wtransport::RecvStream, stream_guard: StreamGuard| {
        if let Ok(mut guard) = ctx.deferred_recv.lock() {
            *guard = Some((recv_stream, stream_guard));
        }
        ctx.ownership.release_sink_claim();
    };
    let sab_ref = match CountedRef::new(env, &sab) {
        Ok(sab_ref) => sab_ref,
        Err(_) => {
            rollback(recv_stream, stream_guard);
            return Either::B("E_SINK_INTERNAL: buffer reference failed".to_string());
        }
    };
    let value = match sab.into_value() {
        Ok(value) => value,
        Err(_) => {
            sab_ref.release(env);
            rollback(recv_stream, stream_guard);
            return Either::B("E_SINK_BAD_BUFFER: not a typed array".to_string());
        }
    };
    if value.typedarray_type != TypedArrayType::Uint8 || value.byte_offset != 0 {
        sab_ref.release(env);
        rollback(recv_stream, stream_guard);
        return Either::B(
            "E_SINK_BAD_BUFFER: expected a Uint8Array view from offset 0".to_string(),
        );
    }
    // The task's exit callback: queued from the task once it has stopped
    // writing, run on the JS thread, where the pin can be dropped. Unref'd so
    // an idle callback never holds the event loop open.
    let buffer_ref: SinkBufferRef = Arc::new(Mutex::new(Some(sab_ref)));
    let release_tsfn = match create_sink_release_tsfn(env) {
        Ok(tsfn) => tsfn,
        Err(_) => {
            release_sink_buffer_ref(env, &buffer_ref);
            rollback(recv_stream, stream_guard);
            return Either::B("E_SINK_INTERNAL: buffer release callback failed".to_string());
        }
    };
    let bytes: &[u8] = value.as_ref();
    let ring = match unsafe {
        SinkRing::init(
            bytes.as_ptr() as *mut u8,
            bytes.len(),
            resolved.data_capacity,
            resolved.flags,
            resolved.mode,
        )
    } {
        Ok(ring) => ring,
        Err(code) => {
            release_sink_buffer_ref(env, &buffer_ref);
            rollback(recv_stream, stream_guard);
            return Either::B(code);
        }
    };
    let counters = Arc::new(SinkCounters::default());
    let stop = Arc::new(SinkStop::new());
    let exited = Arc::new(SinkStop::new());
    let config = SinkTaskConfig {
        clock: resolved.clock,
        framing,
        backpressure_timeout: resolved.backpressure_timeout,
        idle_timeout: resolved.idle_timeout,
        base_offset: ctx.direct_bytes_consumed.load(Ordering::Relaxed),
    };
    let active = Arc::new(ActiveSink {
        stop: Arc::clone(&stop),
        exited: Arc::clone(&exited),
        counters: Arc::clone(&counters),
        buffer_ref: Arc::clone(&buffer_ref),
    });
    let on_exit = move || {
        // NonBlocking on an unbounded queue never waits. A failed call (the
        // event loop is already gone) has nobody left to unref for.
        let _ = release_tsfn.call(buffer_ref, ThreadsafeFunctionCallMode::NonBlocking);
    };
    // Contain a panic in the task body: `exit` still fires on unwind, so
    // `exited` is never lost and the pin is still released.
    let runtime = ctx.runtime.get();
    let _entered = runtime.enter();
    crate::panic_guard::spawn_quic_task_scoped(
        crate::panic_guard::PanicScope::LogOnly,
        run_sink_task(
            SinkSource::Quic(recv_stream),
            ring,
            config,
            counters,
            stop,
            SinkExitGuard::new(exited, on_exit),
            (stream_guard, slot),
        ),
    );
    if let Ok(mut guard) = ctx.sink.lock() {
        *guard = Some(active);
    }
    Either::A(StreamSinkOpenInfo {
        data_capacity: resolved.data_capacity,
        flags: resolved.flags,
        monotonic_anchor_us: clock_now_ns(SinkClock::Monotonic) as f64 / 1000.0,
        wall_anchor_us: clock_now_ns(SinkClock::Wall) as f64 / 1000.0,
    })
}

/// Await the sink task's exit, bounded. Never rejects; false = still
/// running at the deadline.
async fn wait_sink_exit(sink: Arc<ActiveSink>, timeout_ms: f64) -> bool {
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms.max(0.0) as u64);
    loop {
        if sink.exited.fired() {
            return true;
        }
        let notified = sink.exited.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if sink.exited.fired() {
            return true;
        }
        tokio::select! {
            _ = &mut notified => {}
            _ = tokio::time::sleep_until(deadline) => return sink.exited.fired(),
        }
    }
}

fn sink_release_buffer_common(env: Env, slot: &Mutex<Option<Arc<ActiveSink>>>) -> bool {
    let Some(sink) = sink_of(slot) else {
        return true;
    };
    if !sink.exited.fired() {
        return false;
    }
    release_sink_buffer_ref(env, &sink.buffer_ref);
    true
}

/// The JS function a threadsafe function needs as its target; the native-side
/// callback does the work, so this does nothing (returns undefined).
unsafe extern "C" fn sink_release_noop(
    _env: napi::sys::napi_env,
    _info: napi::sys::napi_callback_info,
) -> napi::sys::napi_value {
    std::ptr::null_mut()
}

/// A threadsafe no-op JS function whose native-side callback unrefs the sink
/// buffer pin passed as its value.
fn create_sink_release_tsfn(
    env: Env,
) -> Result<ThreadsafeFunction<SinkBufferRef, ErrorStrategy::Fatal>> {
    let noop = env.create_function("wtSinkRelease", sink_release_noop)?;
    let mut tsfn: ThreadsafeFunction<SinkBufferRef, ErrorStrategy::Fatal> = noop
        .create_threadsafe_function(
            0,
            |ctx: napi::threadsafe_function::ThreadSafeCallContext<SinkBufferRef>| {
                release_sink_buffer_ref(ctx.env, &ctx.value);
                Ok(Vec::<napi::JsUnknown>::new())
            },
        )?;
    tsfn.unref(&env)?;
    Ok(tsfn)
}

fn sink_stats_common(slot: &Mutex<Option<Arc<ActiveSink>>>) -> Option<StreamSinkStatsSnapshot> {
    sink_of(slot).map(|sink| StreamSinkStatsSnapshot {
        bytes_in: sink.counters.bytes_in.load(Ordering::Relaxed) as f64,
        records: sink.counters.records.load(Ordering::Relaxed) as f64,
        pending_partial_bytes: sink.counters.pending_partial_bytes.load(Ordering::Relaxed) as f64,
        task_state: sink.counters.task_state.load(Ordering::Acquire),
        exited: sink.exited.fired(),
    })
}

// ---------------------------------------------------------------------------
// Bidi stream handle
// ---------------------------------------------------------------------------

/// Shared state of a stream's write half: its failure (E_STOP_SENDING,
/// E_STREAM_RESET) and the out-of-band abort the write bridge selects on.
type WriteErrorSlot = Arc<WriteState>;
/// A bidi send half's share of the stream slot, reachable from both the
/// handle and the write bridge so whichever is done first gives it back.
type SendSlot = Arc<Mutex<Option<StreamGuard>>>;

/// A bidi send half nobody has written yet, shared with its idle watcher.
type LazySend = Arc<Mutex<Option<wtransport::SendStream>>>;

fn release_send_slot(slot: &SendSlot) {
    let share = match slot.lock() {
        Ok(mut guard) => guard.take(),
        Err(poisoned) => poisoned.into_inner().take(),
    };
    drop(share);
}
/// Shared slot for the read half's failure (E_STREAM_RESET, E_SESSION_CLOSED).
type ReadErrorSlot = Arc<Mutex<Option<StreamFault>>>;
type ReadBridgeParts = (
    mpsc::Receiver<StreamChunk>,
    oneshot::Sender<u32>,
    Option<ReadErrorSlot>,
);

/// Only a handle JS never received, whose send half nobody finished or
/// materialised, is aborted on drop. A delivered handle dropped while its
/// session lives (finalised by GC after a read-only use) keeps quinn's FIN.
fn should_abort_undelivered_send(delivered: bool, finished: bool, has_lazy_send: bool) -> bool {
    !delivered && !finished && has_lazy_send
}

/// Abort the send half of a handle that is dropped without JS ever receiving it.
///
/// Dropping a quinn `SendStream` that was never finished sends a FIN while the
/// connection is still up. A stream the application never accepted (it sat in
/// the accept queue when the session ended) therefore looked, to the peer, like
/// a stream the application had completed: the peer's pending read ended with a
/// clean EOF. Reset it with `WT_SESSION_GONE` instead, which the peer reads as
/// the session ending (see `StreamFault::from_quic_read`).
fn abort_undelivered_send(
    lazy_send_stream: &Mutex<Option<wtransport::SendStream>>,
    delivered: &AtomicBool,
    finished: &AtomicBool,
) {
    let Ok(mut lazy) = lazy_send_stream.lock() else {
        return;
    };
    if !should_abort_undelivered_send(
        delivered.load(Ordering::Acquire),
        finished.load(Ordering::Acquire),
        lazy.is_some(),
    ) {
        return;
    }
    if let Some(mut send) = lazy.take() {
        let _ = send
            .quic_stream_mut()
            .reset(crate::stream_fault::WT_SESSION_GONE.into());
    }
}

/// Splits a write into pieces the budget can actually reserve. A write larger
/// than `maxQueuedBytesPerStream` used to park on a reservation that could
/// never succeed and fail with E_BACKPRESSURE_TIMEOUT; queued piece by piece,
/// each piece waits for headroom like any other write.
fn write_pieces(bytes: Vec<u8>, budget: Option<&StreamBudget>) -> Vec<Vec<u8>> {
    let max = budget.map_or(0, StreamBudget::max_reservation);
    match usize::try_from(max) {
        Ok(max) if max > 0 && bytes.len() > max => bytes.chunks(max).map(<[u8]>::to_vec).collect(),
        _ => vec![bytes],
    }
}

fn should_reset_on_oversized_chunk(sz: u64, budget: &Option<StreamBudget>) -> bool {
    budget.as_ref().is_some_and(|b| sz > b.max_stream)
}

/// Budget in force for a deferred stream, materializing the retained config on
/// first use. Whichever half of the stream is touched first — a read or a write
/// — installs the budget, and both then share the same per-stream counter.
fn installed_budget(
    budget: &Mutex<Option<StreamBudget>>,
    deferred: &Mutex<Option<DeferredStreamBudgetConfig>>,
) -> Result<Option<StreamBudget>> {
    let mut budget_guard = budget
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream budget lock poisoned"))?;
    if let Some(existing) = budget_guard.as_ref() {
        return Ok(Some(existing.clone()));
    }
    let materialized = deferred
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred budget lock poisoned"))?
        .take()
        .map(DeferredStreamBudgetConfig::materialize);
    if let Some(ref value) = materialized {
        *budget_guard = Some(value.clone());
    }
    Ok(materialized)
}

/// Await-point accounting for leak forensics: each counter tracks how many
/// futures are CURRENTLY inside a given await. A counter that still holds
/// thousands after teardown names the stuck await pinning napi handles.
/// Guards decrement on drop, so cancelled futures are accounted correctly.
pub(crate) mod await_probe {
    use std::sync::atomic::{AtomicI64, Ordering};

    pub static READ_METHOD: AtomicI64 = AtomicI64::new(0);
    pub static WRITE_METHOD: AtomicI64 = AtomicI64::new(0);
    pub static FINISH_METHOD: AtomicI64 = AtomicI64::new(0);
    pub static PERMIT_WAIT: AtomicI64 = AtomicI64::new(0);
    pub static RX_MUTEX: AtomicI64 = AtomicI64::new(0);
    pub static RX_RECV: AtomicI64 = AtomicI64::new(0);
    pub static DIRECT_QUINN_READ: AtomicI64 = AtomicI64::new(0);
    pub static DIRECT_BUDGET_WAIT: AtomicI64 = AtomicI64::new(0);
    pub static BRIDGE_SELECT: AtomicI64 = AtomicI64::new(0);
    pub static BRIDGE_BUDGET_WAIT: AtomicI64 = AtomicI64::new(0);
    pub static BRIDGE_SEND: AtomicI64 = AtomicI64::new(0);

    pub struct Guard(&'static AtomicI64);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Relaxed);
        }
    }
    pub fn enter(counter: &'static AtomicI64) -> Guard {
        counter.fetch_add(1, Ordering::Relaxed);
        Guard(counter)
    }
    pub fn snapshot() -> Vec<(&'static str, i64)> {
        [
            ("readMethod", &READ_METHOD),
            ("writeMethod", &WRITE_METHOD),
            ("finishMethod", &FINISH_METHOD),
            ("permitWait", &PERMIT_WAIT),
            ("rxMutex", &RX_MUTEX),
            ("rxRecv", &RX_RECV),
            ("directQuinnRead", &DIRECT_QUINN_READ),
            ("directBudgetWait", &DIRECT_BUDGET_WAIT),
            ("bridgeSelect", &BRIDGE_SELECT),
            ("bridgeBudgetWait", &BRIDGE_BUDGET_WAIT),
            ("bridgeSend", &BRIDGE_SEND),
        ]
        .iter()
        .map(|(name, counter)| (*name, counter.load(Ordering::Relaxed)))
        .collect()
    }
}

async fn acquire_deferred_read_bridge_permit(
    read_abort: &Notify,
    read_aborted: &AtomicBool,
) -> Result<OwnedSemaphorePermit> {
    if read_aborted.load(Ordering::Acquire) {
        return Err(wt_from_reason("E_STREAM_RESET"));
    }
    let notified = read_abort.notified();
    tokio::pin!(notified);
    let _probe = await_probe::enter(&await_probe::PERMIT_WAIT);
    tokio::select! {
        permit = DEFERRED_READ_BRIDGES.clone().acquire_owned() => permit
            .map_err(|_| wt_from_reason("E_SESSION_CLOSED")),
        _ = &mut notified => Err(wt_from_reason("E_STREAM_RESET")),
    }
}

/// Accepted server streams start in a deferred state. Once JS actually reads
/// or writes one, the corresponding bridge is started lazily so unread streams
/// do not retain a task, channel, or scratch buffer for their whole lifetime.
#[napi]
pub struct ClientBidiStreamHandle {
    /// Authoritative state of the readable half; the deferred/bridge slots
    /// below are storage, this gate decides which path a read takes.
    read_ownership: ReadOwnership,
    /// Runtime for lazily-spawned read/write bridges (see [`BridgeRuntime`]).
    bridge_runtime: BridgeRuntime,
    /// Bytes delivered to JS by deferred-direct reads (sink offset base).
    direct_bytes_consumed: AtomicU64,
    /// Opened native sink, if any (RFC_STREAM_SINK).
    sink: Mutex<Option<Arc<ActiveSink>>>,
    read_rx: Mutex<Option<Arc<TokioMutex<mpsc::Receiver<StreamChunk>>>>>,
    write_tx: Mutex<Option<mpsc::Sender<StreamCmd>>>,
    lazy_send_stream: LazySend,
    /// Dropped to end the idle send half's watcher; see
    /// [`ClientBidiStreamHandle::watch_idle_send_half`].
    idle_send_watch: Mutex<Option<oneshot::Sender<()>>>,
    /// The send half's share of the stream slot (the receive half holds the
    /// other). Emptied when the send half ends: by its write bridge, by a
    /// reset while it is lazy, or by `dispose`.
    send_slot: SendSlot,
    deferred_recv: Mutex<Option<(wtransport::RecvStream, StreamGuard)>>,
    /// Terminal event a batch consumed while still holding bytes; see
    /// [`TerminalLatch`].
    deferred_terminal: TerminalLatch,
    stop_tx: std::sync::Mutex<Option<oneshot::Sender<u32>>>,
    budget: Mutex<Option<StreamBudget>>,
    /// Send-direction budget, derived from `budget` on the first write.
    send_budget: Mutex<Option<StreamBudget>>,
    deferred_budget: Mutex<Option<DeferredStreamBudgetConfig>>,
    write_error_slot: Mutex<Option<WriteErrorSlot>>,
    read_error_slot: Option<ReadErrorSlot>,
    deferred_read_error_slot: Mutex<Option<ReadErrorSlot>>,
    /// Wakes a pending napi `read()` when JS resets/stops the readable half.
    /// The channel receiver alone is insufficient here: the bridge can still
    /// own its sender while the native handle is retained by the async napi
    /// method future.
    read_abort: Notify,
    read_aborted: AtomicBool,
    /// Set once finish/reset is issued so a subsequent write is rejected
    /// deterministically (a closed stream never accepts more data), instead of
    /// racing into the channel behind the FIN.
    finished: AtomicBool,
    /// False only for a server-accepted stream still sitting in the accept
    /// queue; set by `mark_delivered` when it is handed to JS. Decides whether
    /// dropping the handle may abort an untouched send half.
    delivered: AtomicBool,
    /// Set once `dispose()` releases the native resources. The N-API wrapper
    /// can outlive its transport use until JS finalization, so resource release
    /// and the live-handle diagnostic must be idempotent.
    released: AtomicBool,
    /// Reaches the slot guard after it moved into a bridge task, so a
    /// finalised handle can still mark the stream abandoned.
    slot_watch: std::sync::OnceLock<Arc<AtomicBool>>,
}

impl ClientBidiStreamHandle {
    pub fn new(
        read_rx: mpsc::Receiver<StreamChunk>,
        write_tx: mpsc::Sender<StreamCmd>,
        stop_tx: oneshot::Sender<u32>,
    ) -> Self {
        LIVE_BIDI_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::bridged(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(Some(Arc::new(TokioMutex::new(read_rx)))),
            write_tx: Mutex::new(Some(write_tx)),
            lazy_send_stream: Arc::new(Mutex::new(None)),
            idle_send_watch: Mutex::new(None),
            send_slot: Arc::new(Mutex::new(None)),
            deferred_recv: Mutex::new(None),
            deferred_terminal: TerminalLatch::default(),
            stop_tx: std::sync::Mutex::new(Some(stop_tx)),
            budget: Mutex::new(None),
            send_budget: Mutex::new(None),
            deferred_budget: Mutex::new(None),
            write_error_slot: Mutex::new(None),
            read_error_slot: None,
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    pub fn new_with_budget(
        read_rx: mpsc::Receiver<StreamChunk>,
        write_tx: mpsc::Sender<StreamCmd>,
        stop_tx: oneshot::Sender<u32>,
        budget: Option<StreamBudget>,
    ) -> Self {
        Self::new_with_budget_and_slot(read_rx, write_tx, stop_tx, budget, None, None)
    }

    pub fn new_with_budget_and_slot(
        read_rx: mpsc::Receiver<StreamChunk>,
        write_tx: mpsc::Sender<StreamCmd>,
        stop_tx: oneshot::Sender<u32>,
        budget: Option<StreamBudget>,
        write_error_slot: Option<WriteErrorSlot>,
        read_error_slot: Option<ReadErrorSlot>,
    ) -> Self {
        LIVE_BIDI_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::bridged(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(Some(Arc::new(TokioMutex::new(read_rx)))),
            write_tx: Mutex::new(Some(write_tx)),
            lazy_send_stream: Arc::new(Mutex::new(None)),
            idle_send_watch: Mutex::new(None),
            send_slot: Arc::new(Mutex::new(None)),
            deferred_recv: Mutex::new(None),
            deferred_terminal: TerminalLatch::default(),
            stop_tx: std::sync::Mutex::new(Some(stop_tx)),
            budget: Mutex::new(budget),
            send_budget: Mutex::new(None),
            deferred_budget: Mutex::new(None),
            write_error_slot: Mutex::new(write_error_slot),
            read_error_slot,
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Construct an accepted server bidi stream without starting its receive
    /// bridge. The bridge starts on the first `read()` call, so unread streams
    /// remain a small bounded handle rather than retaining a task and scratch
    /// buffer for their entire transport lifetime.
    pub fn new_deferred(
        recv_stream: wtransport::RecvStream,
        send_stream: wtransport::SendStream,
        guard: StreamGuard,
        budget: Option<DeferredStreamBudgetConfig>,
    ) -> Self {
        LIVE_BIDI_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            write_tx: Mutex::new(None),
            lazy_send_stream: Arc::new(Mutex::new(Some(send_stream))),
            idle_send_watch: Mutex::new(None),
            send_slot: Arc::new(Mutex::new(Some(guard.share()))),
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            stop_tx: std::sync::Mutex::new(None),
            budget: Mutex::new(None),
            send_budget: Mutex::new(None),
            deferred_budget: Mutex::new(budget),
            write_error_slot: Mutex::new(None),
            read_error_slot: None,
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(false),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Construct a deferred bidi stream whose budget is already materialized
    /// (client-opened/-accepted and server-created streams size their budget
    /// at open time), pinning lazily-spawned bridges to the given runtime.
    /// Same laziness as `new_deferred`: no task, channel, or scratch buffer
    /// exists until JS first reads or writes.
    pub fn new_deferred_with_budget(
        recv_stream: wtransport::RecvStream,
        send_stream: wtransport::SendStream,
        guard: StreamGuard,
        budget: StreamBudget,
        runtime: BridgeRuntime,
    ) -> Self {
        LIVE_BIDI_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: runtime,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            write_tx: Mutex::new(None),
            lazy_send_stream: Arc::new(Mutex::new(Some(send_stream))),
            idle_send_watch: Mutex::new(None),
            send_slot: Arc::new(Mutex::new(Some(guard.share()))),
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            stop_tx: std::sync::Mutex::new(None),
            budget: Mutex::new(Some(budget)),
            send_budget: Mutex::new(None),
            deferred_budget: Mutex::new(None),
            write_error_slot: Mutex::new(None),
            read_error_slot: None,
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Consume a deferred server receive stream to EOF without creating a
    /// JavaScript stream bridge. This is used by bounded load/evidence drains
    /// that need acceptance and delivery accounting but do not need payloads.
    /// Reading to EOF is important: dropping the QUIC handle early resets the
    /// peer and turns an otherwise successful stream into a delivery error.
    pub async fn discard_incoming(
        &mut self,
        scratch: &mut [u8],
    ) -> std::result::Result<(), String> {
        let pending = self
            .deferred_recv
            .lock()
            .map_err(|_| "E_INTERNAL: deferred stream lock poisoned".to_string())?
            .take();
        let mut result = Ok(());
        if let Some((recv_stream, _guard)) = pending {
            result = discard_recv_stream(recv_stream, scratch).await;
        }
        self.dispose_resources();
        self.release_live_counter();
        result
    }

    /// Read deferred server streams directly until a bridge is needed. The
    /// common accepted-stream path reads a small number of chunks and then
    /// cancels/resets; materializing a Tokio task, channel, and scratch-buffer
    /// allocation for that path creates avoidable allocator churn. The receive
    /// stream stays deferred after each successful read, so normal multi-read
    /// consumers retain the same semantics without a per-stream bridge.
    async fn read_deferred_direct(
        &self,
    ) -> Result<Option<Option<crate::payload_buffer::PayloadBuffer>>> {
        // A reset a batch already consumed is reported here too: mixing
        // `read()` and `readBatch()` on one stream must not lose it.
        if let Some(fault) = self.deferred_terminal.get() {
            return Err(fault.into_napi());
        }
        // Ownership gate: see `read_deferred_direct_batch` — only a
        // `Deferred` readable half may be read directly.
        if !self.read_ownership.begin_direct_read() {
            return Ok(None);
        }
        let pending = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
            .take();
        let Some((mut recv_stream, guard)) = pending else {
            self.read_ownership.direct_read_lost();
            return Ok(None);
        };
        if self.read_aborted.load(Ordering::Acquire) {
            recv_stream.stop(0);
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }

        let notified = self.read_abort.notified();
        tokio::pin!(notified);
        // read_chunk hands out the transport's refcounted bytes: no 4 KiB
        // stack scratch inflating the boxed future, no copy-out. One quinn
        // assembler chunk per call (the coalescing read() could merge several),
        // so chunk sizes JS observes may be smaller, never larger.
        let _probe_direct = await_probe::enter(&await_probe::DIRECT_QUINN_READ);
        let result = tokio::select! {
            value = recv_stream.quic_stream_mut().read_chunk(STREAM_READ_BUFFER_BYTES, true) => value,
            _ = &mut notified => {
                recv_stream.stop(0);
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(wt_from_reason("E_STREAM_RESET"));
            }
        };
        let read_result = match result {
            Ok(value) => value,
            Err(error) => {
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(StreamFault::from_quic_read(&error).into_napi());
            }
        };
        let Some(chunk_bytes) = read_result.map(|chunk| chunk.bytes) else {
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
            return Ok(Some(None));
        };
        let n = chunk_bytes.len();
        let budget = installed_budget(&self.budget, &self.deferred_budget)?;
        if let Some(ref b) = budget {
            if should_reset_on_oversized_chunk(n as u64, &Some(b.clone())) {
                recv_stream.stop(0);
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(wt_from_reason("E_STREAM_RESET"));
            }
            if !{
                let _probe = await_probe::enter(&await_probe::DIRECT_BUDGET_WAIT);
                b.reserve_or_wait(n as u64).await
            } {
                recv_stream.stop(0);
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(wt_from_reason("E_BACKPRESSURE_TIMEOUT"));
            }
        }
        if self.read_aborted.load(Ordering::Acquire) {
            if let Some(ref b) = budget {
                b.release(n as u64);
            }
            recv_stream.stop(0);
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
        let chunk = StreamChunk::new_shared(chunk_bytes, budget, n as u64);
        let value = chunk.take_bytes().into();
        self.direct_bytes_consumed
            .fetch_add(n as u64, Ordering::Relaxed);
        let mut deferred = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?;
        if self.read_aborted.load(Ordering::Acquire) {
            recv_stream.stop(0);
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
        } else {
            *deferred = Some((recv_stream, guard));
            self.read_ownership.end_direct_read_keep();
        }
        Ok(Some(Some(value)))
    }

    fn write_state(&self) -> Option<WriteErrorSlot> {
        self.write_error_slot.lock().ok()?.clone()
    }

    fn write_state_or_init(&self) -> Result<WriteErrorSlot> {
        let mut slot = self
            .write_error_slot
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: write error lock poisoned"))?;
        Ok(slot.get_or_insert_with(WriteState::new).clone())
    }

    fn end_idle_send_watch(&self) {
        if let Ok(mut watch) = self.idle_send_watch.lock() {
            watch.take();
        }
    }

    /// The budget whose backpressure timeout bounds a control command's enqueue.
    fn send_budget_for_deadline(&self) -> Option<StreamBudget> {
        let send = self.send_budget.lock().ok()?.clone();
        send.or_else(|| self.budget.lock().ok()?.clone())
    }

    fn ensure_write_tx(&self) -> Result<mpsc::Sender<StreamCmd>> {
        let mut tx_guard = self
            .write_tx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream write lock poisoned"))?;
        if let Some(tx) = tx_guard.as_ref() {
            return Ok(tx.clone());
        }
        let taken = self
            .lazy_send_stream
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: lazy stream lock poisoned"))?
            .take();
        let Some(send_stream) = taken else {
            // The idle watcher may have ended the half on the peer's
            // STOP_SENDING; it records why before it takes the stream.
            return Err(match self.write_state().and_then(|state| state.fault()) {
                Some(fault) => fault.into_napi(),
                None => napi::Error::from_reason("E_STREAM_RESET"),
            });
        };
        self.end_idle_send_watch();
        let write_error_slot = self.write_state_or_init()?;
        let (write_tx, write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
        spawn_bidi_write_bridge_on(
            self.bridge_runtime.get(),
            send_stream,
            Arc::clone(&self.send_slot),
            write_rx,
            write_error_slot,
        );
        *tx_guard = Some(write_tx.clone());
        Ok(write_tx)
    }

    /// Handle one ordered load/evidence bidi probe without crossing the N-API
    /// stream-wrapper boundary. The public stream methods remain unchanged;
    /// this helper is only used by the internal native probe harness.
    pub(crate) async fn handle_native_probe(&self) -> Result<()> {
        let result = async {
            let payload = self.read_deferred_direct().await?.flatten();
            let Some(payload) = payload else {
                self.reset(0)?;
                return Ok(());
            };
            if payload.as_ref().starts_with(b"probe:bidi-reset:") {
                self.reset(42)?;
            } else if payload.as_ref().starts_with(b"probe:bidi-echo:") {
                self.write_bytes(payload.into_vec()).await?;
                self.finish_wait_inner().await?;
            } else {
                self.reset(0)?;
            }
            Ok(())
        }
        .await;
        let _ = self.dispose();
        result
    }

    /// Called once the receive half has ended or left JavaScript's hands (a
    /// read saw the peer's FIN or reset, a local stop, a sink took it). A send
    /// half nobody has written still holds a slot share, and nothing else
    /// would notice the peer's STOP_SENDING for it, so the slot would stay
    /// held until the session ends or the handle is collected. Watch for that
    /// STOP_SENDING without materialising a write bridge (no command queue
    /// until the first write); see [`watch_lazy_send_stop`]. Started at most
    /// once, and ended by a write, a reset or `dispose`.
    fn watch_idle_send_half(&self) {
        if self.finished.load(Ordering::Acquire) {
            return;
        }
        let Ok(lazy) = self.lazy_send_stream.lock() else {
            return;
        };
        let Some(send_stream) = lazy.as_ref() else {
            return;
        };
        let Ok(mut watch) = self.idle_send_watch.lock() else {
            return;
        };
        if watch.is_some() {
            return;
        }
        let Ok(state) = self.write_state_or_init() else {
            return;
        };
        let (cancel_tx, cancel_rx) = oneshot::channel();
        *watch = Some(cancel_tx);
        self.bridge_runtime.get().spawn(watch_lazy_send_stop(
            send_stream.quic_stream().stopped(),
            cancel_rx,
            Arc::clone(&self.lazy_send_stream),
            Arc::clone(&self.send_slot),
            state,
        ));
    }

    fn abort_read(&self) {
        self.read_aborted.store(true, Ordering::Release);
        self.read_abort.notify_waiters();
    }

    async fn ensure_deferred_read_bridge(&self) -> Result<()> {
        let has_pending = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
            .is_some();
        if !has_pending {
            return Ok(());
        }

        let permit =
            acquire_deferred_read_bridge_permit(&self.read_abort, &self.read_aborted).await?;
        let pending = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
            .take();
        let Some((recv_stream, mut guard)) = pending else {
            drop(permit);
            return Ok(());
        };
        let _ = self.slot_watch.set(guard.abandoned_watch());
        // `installed_budget`, not a bare `deferred_budget.take()`: handles
        // with an already-materialized budget (client streams, server-created
        // streams) would otherwise hand the bridge an unbudgeted read loop,
        // and materializing through `installed_budget` keeps the handle's
        // copy so a later write shares the same counters.
        let budget = installed_budget(&self.budget, &self.deferred_budget)?;
        let (read_rx, stop_tx, read_error_slot) = spawn_recv_bridge_on_with_permit(
            self.bridge_runtime.get(),
            recv_stream,
            Some(guard),
            budget,
            Some(permit),
        );
        self.read_rx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream read lock poisoned"))?
            .replace(Arc::new(TokioMutex::new(read_rx)));
        self.stop_tx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream stop lock poisoned"))?
            .replace(stop_tx);
        self.deferred_read_error_slot
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred error lock poisoned"))?
            .replace(read_error_slot.expect("receive bridge always has an error slot"));
        self.read_ownership.mark_bridged();
        Ok(())
    }

    fn dispose_resources(&self) {
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.finished.store(true, Ordering::Release);
        self.abort_read();
        if let Ok(mut stop) = self.stop_tx.lock() {
            if let Some(tx) = stop.take() {
                let _ = tx.send(0);
            }
        }
        if let Ok(mut write) = self.write_tx.lock() {
            write.take();
        }
        if let Ok(mut lazy) = self.lazy_send_stream.lock() {
            lazy.take();
        }
        self.end_idle_send_watch();
        release_send_slot(&self.send_slot);
        if let Ok(mut deferred) = self.deferred_recv.lock() {
            deferred.take();
        }
        if let Ok(mut budget) = self.deferred_budget.lock() {
            budget.take();
        }
        if let Ok(mut budget) = self.budget.lock() {
            budget.take();
        }
        if let Ok(mut budget) = self.send_budget.lock() {
            budget.take();
        }
        if let Ok(mut read) = self.read_rx.lock() {
            read.take();
        }
    }

    /// The accept path calls this when the handle leaves the accept queue for JS.
    /// For a stream a create or accept call is about to return: it is not
    /// the application's until the call hands it to JS (`mark_delivered`).
    /// Dropped before that, by a session closing under the call, it was
    /// never abandoned.
    pub(crate) fn pending_delivery(self) -> Self {
        self.delivered.store(false, Ordering::Release);
        self
    }

    pub(crate) fn mark_delivered(&self) {
        self.delivered.store(true, Ordering::Release);
    }

    fn release_live_counter(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            LIVE_BIDI_HANDLES.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Called from a receive handle's finaliser. If the application was handed
/// the stream and never read it to the end, stopped it or disposed it, the
/// slot it holds is only now coming back, by garbage collection: mark the
/// guard so the release is counted as an abandoned stream.
fn mark_abandoned_receive(
    deferred_recv: &Mutex<Option<(wtransport::RecvStream, StreamGuard)>>,
    slot_watch: &std::sync::OnceLock<Arc<AtomicBool>>,
    handled: bool,
) {
    if handled {
        return;
    }
    if let Ok(mut deferred) = deferred_recv.lock() {
        if let Some((_, guard)) = deferred.as_mut() {
            guard.mark_abandoned();
            return;
        }
    }
    if let Some(watch) = slot_watch.get() {
        watch.store(true, Ordering::Release);
    }
}

impl Drop for ClientBidiStreamHandle {
    fn drop(&mut self) {
        let dealt_with =
            !self.delivered.load(Ordering::Acquire) || self.released.load(Ordering::Acquire);
        mark_abandoned_receive(
            &self.deferred_recv,
            &self.slot_watch,
            dealt_with || self.read_aborted.load(Ordering::Acquire),
        );
        if !dealt_with && !self.finished.load(Ordering::Acquire) {
            if let Ok(mut slot) = self.send_slot.lock() {
                if let Some(slot) = slot.as_mut() {
                    slot.mark_abandoned();
                }
            }
        }
        abort_undelivered_send(&self.lazy_send_stream, &self.delivered, &self.finished);
        self.release_live_counter();
    }
}

#[napi]
impl ClientBidiStreamHandle {
    /// Never rejects: rejected async napi calls leak a strong self-ref on
    /// this handle under Bun (verified 1.3.14 and 1.4.0-canary), so errors
    /// resolve as their code string and the TS layer throws. Data resolves
    /// as PayloadBuffer, EOF as null.
    #[napi]
    pub async fn read(
        &self,
    ) -> napi::bindgen_prelude::Either3<
        crate::payload_buffer::PayloadBuffer,
        napi::bindgen_prelude::Null,
        String,
    > {
        use napi::bindgen_prelude::{Either3, Null};
        match self.read_inner().await {
            Ok(Some(payload)) => Either3::A(payload),
            Ok(None) => Either3::B(Null),
            Err(error) => Either3::C(error.reason.clone()),
        }
    }

    /// Read up to `max_bytes` of already-arrived stream data with one delivery
    /// call. Same never-reject contract as `read`, and the same value shapes:
    /// one `Uint8Array` for data, null for EOF, the error code string on
    /// failure.
    ///
    /// Parks for the first chunk, then coalesces whatever is already queued —
    /// no timer, no fill wait. Terminal events are never folded into a batch: a
    /// batch that runs into EOF or a reset delivers its bytes and leaves the
    /// terminal event for the next call.
    #[napi]
    pub async fn read_batch(
        &self,
        max_bytes: u32,
    ) -> napi::bindgen_prelude::Either3<CoalescedChunks, napi::bindgen_prelude::Null, String> {
        use napi::bindgen_prelude::{Either3, Null};
        match self.read_batch_inner(max_bytes).await {
            Ok(Some(batch)) => Either3::A(batch),
            Ok(None) => Either3::B(Null),
            Err(error) => Either3::C(error.reason.clone()),
        }
    }

    /// Feed this stream's receive half into a read group (`read_group.rs`):
    /// loop `readBatch(max_bytes)` — or `read()` when `max_bytes` is 0, the
    /// batch knob's off state — under the credit JavaScript `prepare`d for
    /// `key` and grants per outstanding pull, queueing each chunk, the EOF,
    /// or the error code under `key`. Resolves when the stream ends, its key
    /// is cancelled, or the group closes. Never rejects; an unknown group or
    /// a key already being fed resolves as an error string.
    #[napi]
    pub async fn feed_read_group(&self, group_id: u32, key: u32, max_bytes: u32) -> Option<String> {
        let Some(group) = crate::read_group::lookup_group(group_id) else {
            return Some("E_INVALID_ARGUMENT: unknown read group".to_string());
        };
        crate::read_group::run_feeder(group, key, || async move {
            use crate::read_group::FeedChunk;
            if max_bytes == 0 {
                Ok(self.read_inner().await?.map(FeedChunk::Single))
            } else {
                Ok(self
                    .read_batch_inner(max_bytes)
                    .await?
                    .map(FeedChunk::Batch))
            }
        })
        .await
    }

    async fn read_batch_inner(&self, max_bytes: u32) -> Result<Option<CoalescedChunks>> {
        let result = self.read_batch_once(max_bytes).await;
        if read_ended_receive_half(&result) {
            self.watch_idle_send_half();
        }
        result
    }

    async fn read_batch_once(&self, max_bytes: u32) -> Result<Option<CoalescedChunks>> {
        let _probe_method = await_probe::enter(&await_probe::READ_METHOD);
        if let Some(result) = read_deferred_direct_batch(
            DirectReadCtx {
                ownership: &self.read_ownership,
                deferred_recv: &self.deferred_recv,
                budget: &self.budget,
                deferred_budget: &self.deferred_budget,
                read_abort: &self.read_abort,
                read_aborted: &self.read_aborted,
                deferred_terminal: &self.deferred_terminal,
                direct_bytes_consumed: &self.direct_bytes_consumed,
            },
            max_bytes,
        )
        .await?
        {
            return Ok(result);
        }
        // A sink owns the readable half permanently; surface that as its
        // own code instead of the bridge path's E_STREAM_RESET. Raw
        // napi::Error, not wt_from_reason: sink codes are outside the WtCode
        // table and the read methods resolve the reason string verbatim.
        if self.read_ownership.state() == ReadOwnershipState::Sink {
            return Err(napi::Error::from_reason("E_SINK_ACTIVE"));
        }
        self.ensure_deferred_read_bridge().await?;
        let installed = installed_budget(&self.budget, &self.deferred_budget)?;
        read_bridge_batch(
            BridgeReadCtx {
                read_rx: &self.read_rx,
                read_error_slot: self.read_error_slot.as_ref(),
                deferred_read_error_slot: &self.deferred_read_error_slot,
                read_abort: &self.read_abort,
                read_aborted: &self.read_aborted,
            },
            resolve_batch_budget(max_bytes, installed.as_ref()),
        )
        .await
    }

    pub(crate) async fn read_inner(&self) -> Result<Option<crate::payload_buffer::PayloadBuffer>> {
        let result = self.read_once().await;
        if read_ended_receive_half(&result) {
            self.watch_idle_send_half();
        }
        result
    }

    async fn read_once(&self) -> Result<Option<crate::payload_buffer::PayloadBuffer>> {
        let _probe_method = await_probe::enter(&await_probe::READ_METHOD);
        if let Some(result) = self.read_deferred_direct().await? {
            return Ok(result);
        }
        // A sink owns the readable half permanently; surface that as its
        // own code instead of the bridge path's E_STREAM_RESET. Raw
        // napi::Error, not wt_from_reason: sink codes are outside the WtCode
        // table and the read methods resolve the reason string verbatim.
        if self.read_ownership.state() == ReadOwnershipState::Sink {
            return Err(napi::Error::from_reason("E_SINK_ACTIVE"));
        }
        self.ensure_deferred_read_bridge().await?;
        let read_rx = self
            .read_rx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream read lock poisoned"))?
            .as_ref()
            .cloned()
            .ok_or_else(|| wt_from_reason("E_STREAM_RESET"))?;
        let mut rx = {
            let _probe = await_probe::enter(&await_probe::RX_MUTEX);
            read_rx.lock().await
        };
        let read_abort = self.read_abort.notified();
        tokio::pin!(read_abort);
        if self.read_aborted.load(Ordering::Acquire) {
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
        let _probe_recv = await_probe::enter(&await_probe::RX_RECV);
        let result = match tokio::select! {
            value = rx.recv() => value,
            _ = &mut read_abort => {
                return Err(wt_from_reason("E_STREAM_RESET"));
            }
        } {
            // `chunk.take()` moves the payload out; the reservation is released
            // when the chunk drops at the end of this scope (see StreamChunk).
            Some(chunk) => Some(chunk.take().into()),
            None => {
                let deferred_slot = self
                    .deferred_read_error_slot
                    .lock()
                    .ok()
                    .and_then(|guard| guard.clone());
                if let Some(slot) = self.read_error_slot.as_ref().or(deferred_slot.as_ref()) {
                    if let Ok(guard) = slot.lock() {
                        if let Some(fault) = *guard {
                            return Err(fault.into_napi());
                        }
                    }
                }
                None
            }
        };
        Ok(result)
    }

    /// Never rejects (see read): resolves null on success, the error code
    /// string on failure.
    #[napi]
    pub async fn write(&self, chunk: napi::bindgen_prelude::Buffer) -> Option<String> {
        match self.write_inner(chunk).await {
            Ok(()) => None,
            Err(error) => Some(error.reason.clone()),
        }
    }

    pub(crate) async fn write_inner(&self, chunk: napi::bindgen_prelude::Buffer) -> Result<()> {
        self.write_bytes(chunk.to_vec()).await
    }

    async fn write_bytes(&self, bytes: Vec<u8>) -> Result<()> {
        let _probe_method = await_probe::enter(&await_probe::WRITE_METHOD);
        // A finished/reset stream never accepts more data: reject deterministically
        // rather than letting a late write race into the channel behind the FIN.
        if self.finished.load(Ordering::Acquire) {
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
        if let Ok(slot) = self.write_error_slot.lock() {
            if let Some(fault) = slot.as_ref().and_then(|state| state.fault()) {
                return Err(fault.into_napi());
            }
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let tx = self.ensure_write_tx()?;
        // An accepted stream that is only ever written keeps its budget deferred
        // until here: materialize it on this side too, otherwise a push-style
        // server bypasses the queue limits entirely.
        let budget = {
            let recv = installed_budget(&self.budget, &self.deferred_budget)?;
            let mut guard = self
                .send_budget
                .lock()
                .map_err(|_| napi::Error::from_reason("E_INTERNAL: send budget lock poisoned"))?;
            if guard.is_none() {
                *guard = recv.as_ref().map(StreamBudget::for_send);
            }
            guard.clone()
        };
        for bytes in write_pieces(bytes, budget.as_ref()) {
            let sz = bytes.len() as u64;
            // One deadline per piece covers both the byte reservation and the
            // command enqueue: a stalled peer fails the write at the configured
            // backpressure timeout, while a slow but draining one keeps a large
            // write moving piece by piece.
            let deadline = admission_deadline(budget.as_ref());
            if let (Some(b), Some(deadline)) = (budget.as_ref(), deadline) {
                // Reliable-stream backpressure: park until budget frees (lossless)
                // instead of erroring, bounded by the backpressure timeout.
                if !b.reserve_or_wait_until(sz, deadline).await {
                    return Err(wt_from_reason("E_BACKPRESSURE_TIMEOUT"));
                }
            }
            // Build the chunk NOW, immediately after reserving, so it owns the
            // reservation: every early return below (the finish re-check, a send
            // failure) drops it and releases the global/session/stream bytes.
            // Building it *after* the re-check would strand the bytes reserved by
            // reserve_or_wait when the re-check returns early — a budget leak.
            let chunk = StreamChunk::new(bytes, budget.clone(), sz);
            // Re-check after the (awaited) reservation: finish/reset issued during
            // the park must still win — `chunk` is dropped here (releasing its
            // bytes) instead of being written after the FIN.
            //
            // Deterministic under the single-runtime execution model: finish()/reset()
            // set `finished` synchronously *before* enqueuing their control command,
            // so a write issued after them is rejected above, and a write concurrent
            // with them (its future parked here) is rejected by this re-check. If the
            // send below parks on a full channel, tokio wakes waiters FIFO, so this
            // Data (registered first) is enqueued ahead of a later FIN — no reorder.
            // (WHATWG serializes write/close through the facade; this covers the raw
            // handle.)
            if self.finished.load(Ordering::Acquire) {
                return Err(wt_from_reason("E_STREAM_RESET"));
            }
            // On timeout or send failure the chunk drops here, releasing its
            // reservation, and nothing of it is ever written.
            enqueue_before(
                &tx,
                StreamCmd::Data(chunk),
                deadline,
                self.write_state().as_deref(),
                budget.as_ref(),
            )
            .await?;
        }
        Ok(())
    }

    /// Open a native read sink on this stream's readable half
    /// (RFC_STREAM_SINK). Sync and reject-free: failures resolve as their
    /// code string. On success the sink task owns the readable half
    /// permanently; `read()`/`readBatch()` resolve `E_SINK_ACTIVE`.
    #[napi]
    pub fn open_read_sink(
        &self,
        env: Env,
        sab: JsTypedArray,
        options: NativeStreamSinkOptions,
    ) -> napi::bindgen_prelude::Either<StreamSinkOpenInfo, String> {
        let opened = open_read_sink_common(
            env,
            sab,
            options,
            SinkOpenCtx {
                ownership: &self.read_ownership,
                deferred_recv: &self.deferred_recv,
                deferred_terminal: &self.deferred_terminal,
                direct_bytes_consumed: &self.direct_bytes_consumed,
                sink: &self.sink,
                runtime: self.bridge_runtime,
            },
        );
        // No read will ever see the receive half end now.
        if matches!(opened, napi::bindgen_prelude::Either::A(_)) {
            self.watch_idle_send_half();
        }
        opened
    }

    /// Signal the sink task to stop. Returns false when no sink is open.
    #[napi]
    pub fn sink_close_begin(&self) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => {
                sink.stop.fire();
                true
            }
            None => false,
        }
    }

    /// Await the sink task's exit (never rejects; false = deadline hit).
    #[napi]
    pub async fn sink_wait_exit(&self, timeout_ms: f64) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => wait_sink_exit(sink, timeout_ms).await,
            None => true,
        }
    }

    /// Release the SharedArrayBuffer reference after the task exited.
    /// Returns false (and holds the reference) while the task still runs.
    #[napi]
    pub fn sink_release_buffer(&self, env: Env) -> bool {
        sink_release_buffer_common(env, &self.sink)
    }

    #[napi]
    pub fn sink_stats(&self) -> Option<StreamSinkStatsSnapshot> {
        sink_stats_common(&self.sink)
    }

    /// Reset the send half (RESET_STREAM) and nothing else: the receive half
    /// keeps delivering until it ends or `stop_sending` stops it, as a W3C
    /// `writable.abort()` requires. Callers tearing down the whole stream
    /// call `stop_sending` as well, or `dispose`.
    #[napi]
    pub fn reset(&self, code: u32) -> WtResult<()> {
        self.finished.store(true, Ordering::Release);
        // Accepted server bidi streams keep their send half lazy until JS writes.
        // Resetting such a stream must not materialize a write bridge just to send
        // one terminal control frame: that bridge can outlive the JS wrapper during
        // session teardown and retain the native handle. Reset the transport-owned
        // send stream directly while it is still lazy; its slot share goes with it.
        if let Ok(mut lazy) = self.lazy_send_stream.lock() {
            if let Some(mut send_stream) = lazy.take() {
                drop(lazy);
                self.end_idle_send_watch();
                let _ = send_stream.reset(code);
                release_send_slot(&self.send_slot);
                return Ok(());
            }
        }
        // Out of band: the bridge may be parked in write_all with a full queue.
        if self.ensure_write_tx().is_ok() {
            if let Some(state) = self.write_state() {
                state.abort.fire(code);
            }
        }
        Ok(())
    }

    #[napi]
    pub fn stop_sending(&self, code: u32) -> WtResult<()> {
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.abort_read();
        if let Ok(mut guard) = self.stop_tx.lock() {
            if let Some(tx) = guard.take() {
                if tx.send(code).is_err() {
                    return Err(wt_from_reason("E_SESSION_CLOSED"));
                }
            }
        }
        if let Ok(mut deferred) = self.deferred_recv.lock() {
            if let Some((recv_stream, _guard)) = deferred.take() {
                recv_stream.stop(code);
            }
        }
        self.watch_idle_send_half();
        Ok(())
    }

    #[napi]
    pub fn finish(&self) -> WtResult<()> {
        self.finished.store(true, Ordering::Release);
        if let Ok(tx) = self.ensure_write_tx() {
            send_ctrl_lossless(&Some(tx), StreamCmd::Finish);
        }
        Ok(())
    }

    /// Never rejects (see read): resolves null on success, the error code
    /// string on failure.
    #[napi]
    pub async fn finish_wait(&self) -> Option<String> {
        match self.finish_wait_inner().await {
            Ok(()) => None,
            Err(error) => Some(error.reason.clone()),
        }
    }

    pub(crate) async fn finish_wait_inner(&self) -> Result<()> {
        let _probe_method = await_probe::enter(&await_probe::FINISH_METHOD);
        self.finished.store(true, Ordering::Release);
        let tx = self.ensure_write_tx()?;
        let state = self.write_state();
        let budget = self.send_budget_for_deadline();
        let deadline = admission_deadline(budget.as_ref());
        let (done_tx, done_rx) = oneshot::channel::<std::result::Result<(), StreamFault>>();
        enqueue_before(
            &tx,
            StreamCmd::FinishWithAck(done_tx),
            deadline,
            state.as_deref(),
            budget.as_ref(),
        )
        .await?;
        match done_rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(fault)) => Err(fault.into_napi()),
            Err(_) => Err(napi::Error::from_reason("E_STREAM_RESET")),
        }
    }

    /// Release transport channels and bridge ownership immediately. N-API
    /// finalization may be delayed by the JS runtime, so stream wrappers call
    /// this during deterministic teardown instead of relying on GC.
    #[napi]
    pub fn dispose(&self) -> WtResult<()> {
        self.dispose_resources();
        self.release_live_counter();
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Outgoing uni stream handle (write-only)
// ---------------------------------------------------------------------------

#[napi]
pub struct ClientUniSendHandle {
    write_tx: Mutex<Option<mpsc::Sender<StreamCmd>>>,
    budget: Option<StreamBudget>,
    write_error_slot: Option<WriteErrorSlot>,
    /// See `ClientBidiStreamHandle::finished`.
    finished: AtomicBool,
    /// False only for a server-created stream the create call has not yet
    /// handed to JS; see `ClientBidiStreamHandle::pending_delivery`.
    delivered: AtomicBool,
    released: AtomicBool,
    /// Reaches the slot guard after it moved into a bridge task, so a
    /// finalised handle can still mark the stream abandoned.
    slot_watch: std::sync::OnceLock<Arc<AtomicBool>>,
}

impl ClientUniSendHandle {
    pub fn new(write_tx: mpsc::Sender<StreamCmd>) -> Self {
        LIVE_UNI_SEND_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            write_tx: Mutex::new(Some(write_tx)),
            budget: None,
            write_error_slot: None,
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    pub fn new_with_budget(
        write_tx: mpsc::Sender<StreamCmd>,
        budget: Option<StreamBudget>,
    ) -> Self {
        Self::new_with_budget_and_slot(write_tx, budget, None)
    }

    pub fn new_with_budget_and_slot(
        write_tx: mpsc::Sender<StreamCmd>,
        budget: Option<StreamBudget>,
        write_error_slot: Option<WriteErrorSlot>,
    ) -> Self {
        LIVE_UNI_SEND_HANDLES.fetch_add(1, Ordering::Relaxed);
        let budget = budget.map(|b| b.for_send());
        Self {
            write_tx: Mutex::new(Some(write_tx)),
            budget,
            write_error_slot,
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Lets the finaliser mark the slot guard, which the write bridge owns.
    /// The stream starts undelivered: the create call marks it when it hands
    /// the handle to JS, so one dropped before that is not counted.
    pub fn watching_slot(self, watch: Arc<AtomicBool>) -> Self {
        let _ = self.slot_watch.set(watch);
        self.delivered.store(false, Ordering::Release);
        self
    }

    pub(crate) fn mark_delivered(&self) {
        self.delivered.store(true, Ordering::Release);
    }

    fn dispose_resources(&self) {
        self.finished.store(true, Ordering::Release);
        if let Ok(mut write) = self.write_tx.lock() {
            write.take();
        }
    }

    fn release_live_counter(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            LIVE_UNI_SEND_HANDLES.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for ClientUniSendHandle {
    fn drop(&mut self) {
        // Never finished, reset or disposed: the write bridge holds the slot
        // until this finaliser closes its channel.
        if self.delivered.load(Ordering::Acquire)
            && !self.finished.load(Ordering::Acquire)
            && !self.released.load(Ordering::Acquire)
        {
            if let Some(watch) = self.slot_watch.get() {
                watch.store(true, Ordering::Release);
            }
        }
        self.release_live_counter();
    }
}

#[napi]
impl ClientUniSendHandle {
    /// Never rejects (see read): resolves null on success, the error code
    /// string on failure.
    #[napi]
    pub async fn write(&self, chunk: napi::bindgen_prelude::Buffer) -> Option<String> {
        match self.write_inner(chunk).await {
            Ok(()) => None,
            Err(error) => Some(error.reason.clone()),
        }
    }

    pub(crate) async fn write_inner(&self, chunk: napi::bindgen_prelude::Buffer) -> Result<()> {
        self.write_bytes(chunk.to_vec()).await
    }

    async fn write_bytes(&self, bytes: Vec<u8>) -> Result<()> {
        if self.finished.load(Ordering::Acquire) {
            return Err(napi::Error::from_reason("E_STREAM_RESET"));
        }
        if let Some(fault) = self.write_error_slot.as_ref().and_then(|s| s.fault()) {
            return Err(fault.into_napi());
        }
        let tx = self
            .write_tx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream write lock poisoned"))?
            .as_ref()
            .cloned()
            .ok_or_else(|| napi::Error::from_reason("E_STREAM_RESET"))?;
        if bytes.is_empty() {
            return Ok(());
        }
        for bytes in write_pieces(bytes, self.budget.as_ref()) {
            let sz = bytes.len() as u64;
            // See the bidi write: one deadline per piece for reserve + enqueue.
            let deadline = admission_deadline(self.budget.as_ref());
            if let (Some(b), Some(deadline)) = (self.budget.as_ref(), deadline) {
                // Reliable-stream backpressure: park until budget frees (lossless)
                // instead of erroring, bounded by the backpressure timeout.
                if !b.reserve_or_wait_until(sz, deadline).await {
                    return Err(napi::Error::from_reason("E_BACKPRESSURE_TIMEOUT"));
                }
            }
            // Build the chunk immediately after reserving so it owns the reservation:
            // the finish re-check (and a send failure) below then drop it and release
            // the bytes. Building it after the re-check would leak the reservation.
            let chunk = StreamChunk::new(bytes, self.budget.clone(), sz);
            if self.finished.load(Ordering::Acquire) {
                return Err(napi::Error::from_reason("E_STREAM_RESET"));
            }
            // On timeout or send failure the chunk drops here, releasing its
            // reservation, and nothing of it is ever written.
            enqueue_before(
                &tx,
                StreamCmd::Data(chunk),
                deadline,
                self.write_error_slot.as_deref(),
                self.budget.as_ref(),
            )
            .await?;
        }
        Ok(())
    }

    #[napi]
    pub fn reset(&self, code: u32) -> WtResult<()> {
        self.finished.store(true, Ordering::Release);
        // Out of band: the bridge may be parked in write_all with a full queue.
        if let Some(state) = self.write_error_slot.as_ref() {
            state.abort.fire(code);
        }
        Ok(())
    }

    #[napi]
    pub fn finish(&self) -> WtResult<()> {
        self.finished.store(true, Ordering::Release);
        let tx = self
            .write_tx
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().cloned());
        send_ctrl_lossless(&tx, StreamCmd::Finish);
        Ok(())
    }

    /// Never rejects (see read): resolves null on success, the error code
    /// string on failure.
    #[napi]
    pub async fn finish_wait(&self) -> Option<String> {
        match self.finish_wait_inner().await {
            Ok(()) => None,
            Err(error) => Some(error.reason.clone()),
        }
    }

    pub(crate) async fn finish_wait_inner(&self) -> Result<()> {
        let _probe_method = await_probe::enter(&await_probe::FINISH_METHOD);
        self.finished.store(true, Ordering::Release);
        let tx = self
            .write_tx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream write lock poisoned"))?
            .as_ref()
            .cloned()
            .ok_or_else(|| napi::Error::from_reason("E_STREAM_RESET"))?;
        let deadline = admission_deadline(self.budget.as_ref());
        let (done_tx, done_rx) = oneshot::channel::<std::result::Result<(), StreamFault>>();
        enqueue_before(
            &tx,
            StreamCmd::FinishWithAck(done_tx),
            deadline,
            self.write_error_slot.as_deref(),
            self.budget.as_ref(),
        )
        .await?;
        match done_rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(fault)) => Err(fault.into_napi()),
            Err(_) => Err(napi::Error::from_reason("E_STREAM_RESET")),
        }
    }

    /// Release transport channels and bridge ownership immediately. N-API
    /// finalization may be delayed by the JS runtime, so stream wrappers call
    /// this during deterministic teardown instead of relying on GC.
    #[napi]
    pub fn dispose(&self) -> WtResult<()> {
        self.dispose_resources();
        self.release_live_counter();
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Incoming uni stream handle (read-only)
// ---------------------------------------------------------------------------

#[napi]
pub struct ClientUniRecvHandle {
    /// Authoritative state of the readable half; see [`ReadOwnership`].
    read_ownership: ReadOwnership,
    /// Runtime for the lazily-spawned read bridge (see [`BridgeRuntime`]).
    bridge_runtime: BridgeRuntime,
    /// Bytes delivered to JS by deferred-direct reads (sink offset base).
    direct_bytes_consumed: AtomicU64,
    /// Opened native sink, if any (RFC_STREAM_SINK).
    sink: Mutex<Option<Arc<ActiveSink>>>,
    read_rx: Mutex<Option<Arc<TokioMutex<mpsc::Receiver<StreamChunk>>>>>,
    stop_tx: std::sync::Mutex<Option<oneshot::Sender<u32>>>,
    read_error_slot: Option<ReadErrorSlot>,
    deferred_recv: Mutex<Option<(wtransport::RecvStream, StreamGuard)>>,
    /// Terminal event a batch consumed while still holding bytes; see
    /// [`TerminalLatch`].
    deferred_terminal: TerminalLatch,
    budget: Mutex<Option<StreamBudget>>,
    deferred_budget: Mutex<Option<DeferredStreamBudgetConfig>>,
    deferred_read_error_slot: Mutex<Option<ReadErrorSlot>>,
    read_abort: Notify,
    read_aborted: AtomicBool,
    /// False only for a server-accepted stream still sitting in the accept
    /// queue; set by `mark_delivered` when it is handed to JS.
    delivered: AtomicBool,
    released: AtomicBool,
    /// Reaches the slot guard after it moved into a bridge task, so a
    /// finalised handle can still mark the stream abandoned.
    slot_watch: std::sync::OnceLock<Arc<AtomicBool>>,
}

impl ClientUniRecvHandle {
    // Read-only handle: the recv bridge owns the budget and each buffered
    // StreamChunk carries its own reservation, so the handle does not retain one.
    pub fn new(read_rx: mpsc::Receiver<StreamChunk>, stop_tx: oneshot::Sender<u32>) -> Self {
        LIVE_UNI_RECV_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::bridged(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(Some(Arc::new(TokioMutex::new(read_rx)))),
            stop_tx: std::sync::Mutex::new(Some(stop_tx)),
            read_error_slot: None,
            deferred_recv: Mutex::new(None),
            deferred_terminal: TerminalLatch::default(),
            budget: Mutex::new(None),
            deferred_budget: Mutex::new(None),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    pub fn new_with_slot(
        read_rx: mpsc::Receiver<StreamChunk>,
        stop_tx: oneshot::Sender<u32>,
        read_error_slot: Option<ReadErrorSlot>,
    ) -> Self {
        LIVE_UNI_RECV_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::bridged(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(Some(Arc::new(TokioMutex::new(read_rx)))),
            stop_tx: std::sync::Mutex::new(Some(stop_tx)),
            read_error_slot,
            deferred_recv: Mutex::new(None),
            deferred_terminal: TerminalLatch::default(),
            budget: Mutex::new(None),
            deferred_budget: Mutex::new(None),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Construct an accepted server uni stream without starting its receive
    /// bridge. The bridge starts only when the application calls `read()`.
    pub fn new_deferred(
        recv_stream: wtransport::RecvStream,
        guard: StreamGuard,
        budget: Option<DeferredStreamBudgetConfig>,
    ) -> Self {
        LIVE_UNI_RECV_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            stop_tx: std::sync::Mutex::new(None),
            read_error_slot: None,
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            budget: Mutex::new(None),
            deferred_budget: Mutex::new(budget),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            delivered: AtomicBool::new(false),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Construct a deferred incoming uni stream whose budget is already
    /// materialized (client-accepted streams size their budget at accept
    /// time), pinning the lazily-spawned read bridge to the given runtime.
    pub fn new_deferred_with_budget(
        recv_stream: wtransport::RecvStream,
        guard: StreamGuard,
        budget: StreamBudget,
        runtime: BridgeRuntime,
    ) -> Self {
        LIVE_UNI_RECV_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: runtime,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            stop_tx: std::sync::Mutex::new(None),
            read_error_slot: None,
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            budget: Mutex::new(Some(budget)),
            deferred_budget: Mutex::new(None),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Consume a deferred server receive stream to EOF without creating a
    /// JavaScript stream bridge. See `ClientBidiStreamHandle::discard_incoming`.
    pub async fn discard_incoming(
        &mut self,
        scratch: &mut [u8],
    ) -> std::result::Result<(), String> {
        let pending = self
            .deferred_recv
            .lock()
            .map_err(|_| "E_INTERNAL: deferred stream lock poisoned".to_string())?
            .take();
        let mut result = Ok(());
        if let Some((recv_stream, _guard)) = pending {
            result = discard_recv_stream(recv_stream, scratch).await;
        }
        self.dispose_resources();
        self.release_live_counter();
        result
    }

    /// Read a deferred receive stream without creating a bridge task or
    /// channel. Accepted streams commonly deliver only one chunk before the
    /// JS facade cancels them, so keeping the transport receive state deferred
    /// avoids per-stream allocator churn while preserving repeated reads.
    async fn read_deferred_direct(
        &self,
    ) -> Result<Option<Option<crate::payload_buffer::PayloadBuffer>>> {
        // A reset a batch already consumed is reported here too: mixing
        // `read()` and `readBatch()` on one stream must not lose it.
        if let Some(fault) = self.deferred_terminal.get() {
            return Err(fault.into_napi());
        }
        // Ownership gate: see `read_deferred_direct_batch` — only a
        // `Deferred` readable half may be read directly.
        if !self.read_ownership.begin_direct_read() {
            return Ok(None);
        }
        let pending = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
            .take();
        let Some((mut recv_stream, guard)) = pending else {
            self.read_ownership.direct_read_lost();
            return Ok(None);
        };
        if self.read_aborted.load(Ordering::Acquire) {
            recv_stream.stop(0);
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }

        let notified = self.read_abort.notified();
        tokio::pin!(notified);
        // read_chunk hands out the transport's refcounted bytes: no 4 KiB
        // stack scratch inflating the boxed future, no copy-out. One quinn
        // assembler chunk per call (the coalescing read() could merge several),
        // so chunk sizes JS observes may be smaller, never larger.
        let _probe_direct = await_probe::enter(&await_probe::DIRECT_QUINN_READ);
        let result = tokio::select! {
            value = recv_stream.quic_stream_mut().read_chunk(STREAM_READ_BUFFER_BYTES, true) => value,
            _ = &mut notified => {
                recv_stream.stop(0);
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(wt_from_reason("E_STREAM_RESET"));
            }
        };
        let read_result = match result {
            Ok(value) => value,
            Err(error) => {
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(StreamFault::from_quic_read(&error).into_napi());
            }
        };
        let Some(chunk_bytes) = read_result.map(|chunk| chunk.bytes) else {
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
            return Ok(Some(None));
        };
        let n = chunk_bytes.len();
        let budget = installed_budget(&self.budget, &self.deferred_budget)?;
        if let Some(ref b) = budget {
            if should_reset_on_oversized_chunk(n as u64, &Some(b.clone())) {
                recv_stream.stop(0);
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(wt_from_reason("E_STREAM_RESET"));
            }
            if !{
                let _probe = await_probe::enter(&await_probe::DIRECT_BUDGET_WAIT);
                b.reserve_or_wait(n as u64).await
            } {
                recv_stream.stop(0);
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(wt_from_reason("E_BACKPRESSURE_TIMEOUT"));
            }
        }
        if self.read_aborted.load(Ordering::Acquire) {
            if let Some(ref b) = budget {
                b.release(n as u64);
            }
            recv_stream.stop(0);
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
        let chunk = StreamChunk::new_shared(chunk_bytes, budget, n as u64);
        let value = chunk.take_bytes().into();
        self.direct_bytes_consumed
            .fetch_add(n as u64, Ordering::Relaxed);
        let mut deferred = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?;
        if self.read_aborted.load(Ordering::Acquire) {
            recv_stream.stop(0);
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
        } else {
            *deferred = Some((recv_stream, guard));
            self.read_ownership.end_direct_read_keep();
        }
        Ok(Some(Some(value)))
    }

    fn dispose_resources(&self) {
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.read_aborted.store(true, Ordering::Release);
        self.read_abort.notify_waiters();
        if let Ok(mut stop) = self.stop_tx.lock() {
            if let Some(tx) = stop.take() {
                let _ = tx.send(0);
            }
        }
        if let Ok(mut read) = self.read_rx.lock() {
            read.take();
        }
        if let Ok(mut deferred) = self.deferred_recv.lock() {
            deferred.take();
        }
        if let Ok(mut budget) = self.budget.lock() {
            budget.take();
        }
        if let Ok(mut budget) = self.deferred_budget.lock() {
            budget.take();
        }
    }

    async fn ensure_deferred_read_bridge(&self) -> Result<()> {
        let has_pending = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
            .is_some();
        if !has_pending {
            return Ok(());
        }

        let permit =
            acquire_deferred_read_bridge_permit(&self.read_abort, &self.read_aborted).await?;
        let pending = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
            .take();
        let Some((recv_stream, mut guard)) = pending else {
            drop(permit);
            return Ok(());
        };
        let _ = self.slot_watch.set(guard.abandoned_watch());
        // `installed_budget`, not a bare take: see the bidi twin above.
        let budget = installed_budget(&self.budget, &self.deferred_budget)?;
        let (read_rx, stop_tx, read_error_slot) = spawn_uni_recv_bridge_on_with_permit(
            self.bridge_runtime.get(),
            recv_stream,
            Some(guard),
            budget,
            Some(permit),
        );
        self.read_rx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream read lock poisoned"))?
            .replace(Arc::new(TokioMutex::new(read_rx)));
        self.stop_tx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream stop lock poisoned"))?
            .replace(stop_tx);
        self.deferred_read_error_slot
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred error lock poisoned"))?
            .replace(read_error_slot.expect("receive bridge always has an error slot"));
        self.read_ownership.mark_bridged();
        Ok(())
    }

    /// Read one ordered load/evidence uni probe without creating a JS wrapper.
    pub(crate) async fn read_native_probe(
        &self,
    ) -> Result<Option<crate::payload_buffer::PayloadBuffer>> {
        Ok(self.read_deferred_direct().await?.flatten())
    }

    /// See `ClientBidiStreamHandle::pending_delivery`.
    pub(crate) fn pending_delivery(self) -> Self {
        self.delivered.store(false, Ordering::Release);
        self
    }

    pub(crate) fn mark_delivered(&self) {
        self.delivered.store(true, Ordering::Release);
    }

    fn release_live_counter(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            LIVE_UNI_RECV_HANDLES.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for ClientUniRecvHandle {
    fn drop(&mut self) {
        mark_abandoned_receive(
            &self.deferred_recv,
            &self.slot_watch,
            !self.delivered.load(Ordering::Acquire)
                || self.released.load(Ordering::Acquire)
                || self.read_aborted.load(Ordering::Acquire),
        );
        self.release_live_counter();
    }
}

#[napi]
impl ClientUniRecvHandle {
    /// Never rejects: rejected async napi calls leak a strong self-ref on
    /// this handle under Bun (verified 1.3.14 and 1.4.0-canary), so errors
    /// resolve as their code string and the TS layer throws. Data resolves
    /// as PayloadBuffer, EOF as null.
    #[napi]
    pub async fn read(
        &self,
    ) -> napi::bindgen_prelude::Either3<
        crate::payload_buffer::PayloadBuffer,
        napi::bindgen_prelude::Null,
        String,
    > {
        use napi::bindgen_prelude::{Either3, Null};
        match self.read_inner().await {
            Ok(Some(payload)) => Either3::A(payload),
            Ok(None) => Either3::B(Null),
            Err(error) => Either3::C(error.reason.clone()),
        }
    }

    /// Read up to `max_bytes` of already-arrived stream data with one delivery
    /// call. Same never-reject contract as `read`, and the same value shapes:
    /// one `Uint8Array` for data, null for EOF, the error code string on
    /// failure.
    ///
    /// Parks for the first chunk, then coalesces whatever is already queued —
    /// no timer, no fill wait. Terminal events are never folded into a batch: a
    /// batch that runs into EOF or a reset delivers its bytes and leaves the
    /// terminal event for the next call.
    #[napi]
    pub async fn read_batch(
        &self,
        max_bytes: u32,
    ) -> napi::bindgen_prelude::Either3<CoalescedChunks, napi::bindgen_prelude::Null, String> {
        use napi::bindgen_prelude::{Either3, Null};
        match self.read_batch_inner(max_bytes).await {
            Ok(Some(batch)) => Either3::A(batch),
            Ok(None) => Either3::B(Null),
            Err(error) => Either3::C(error.reason.clone()),
        }
    }

    /// Feed this stream's receive half into a read group (`read_group.rs`):
    /// loop `readBatch(max_bytes)` — or `read()` when `max_bytes` is 0, the
    /// batch knob's off state — under the credit JavaScript `prepare`d for
    /// `key` and grants per outstanding pull, queueing each chunk, the EOF,
    /// or the error code under `key`. Resolves when the stream ends, its key
    /// is cancelled, or the group closes. Never rejects; an unknown group or
    /// a key already being fed resolves as an error string.
    #[napi]
    pub async fn feed_read_group(&self, group_id: u32, key: u32, max_bytes: u32) -> Option<String> {
        let Some(group) = crate::read_group::lookup_group(group_id) else {
            return Some("E_INVALID_ARGUMENT: unknown read group".to_string());
        };
        crate::read_group::run_feeder(group, key, || async move {
            use crate::read_group::FeedChunk;
            if max_bytes == 0 {
                Ok(self.read_inner().await?.map(FeedChunk::Single))
            } else {
                Ok(self
                    .read_batch_inner(max_bytes)
                    .await?
                    .map(FeedChunk::Batch))
            }
        })
        .await
    }

    async fn read_batch_inner(&self, max_bytes: u32) -> Result<Option<CoalescedChunks>> {
        let _probe_method = await_probe::enter(&await_probe::READ_METHOD);
        if let Some(result) = read_deferred_direct_batch(
            DirectReadCtx {
                ownership: &self.read_ownership,
                deferred_recv: &self.deferred_recv,
                budget: &self.budget,
                deferred_budget: &self.deferred_budget,
                read_abort: &self.read_abort,
                read_aborted: &self.read_aborted,
                deferred_terminal: &self.deferred_terminal,
                direct_bytes_consumed: &self.direct_bytes_consumed,
            },
            max_bytes,
        )
        .await?
        {
            return Ok(result);
        }
        // A sink owns the readable half permanently; surface that as its
        // own code instead of the bridge path's E_STREAM_RESET. Raw
        // napi::Error, not wt_from_reason: sink codes are outside the WtCode
        // table and the read methods resolve the reason string verbatim.
        if self.read_ownership.state() == ReadOwnershipState::Sink {
            return Err(napi::Error::from_reason("E_SINK_ACTIVE"));
        }
        self.ensure_deferred_read_bridge().await?;
        let installed = installed_budget(&self.budget, &self.deferred_budget)?;
        read_bridge_batch(
            BridgeReadCtx {
                read_rx: &self.read_rx,
                read_error_slot: self.read_error_slot.as_ref(),
                deferred_read_error_slot: &self.deferred_read_error_slot,
                read_abort: &self.read_abort,
                read_aborted: &self.read_aborted,
            },
            resolve_batch_budget(max_bytes, installed.as_ref()),
        )
        .await
    }

    pub(crate) async fn read_inner(&self) -> Result<Option<crate::payload_buffer::PayloadBuffer>> {
        let _probe_method = await_probe::enter(&await_probe::READ_METHOD);
        if let Some(result) = self.read_deferred_direct().await? {
            return Ok(result);
        }
        // A sink owns the readable half permanently; surface that as its
        // own code instead of the bridge path's E_STREAM_RESET. Raw
        // napi::Error, not wt_from_reason: sink codes are outside the WtCode
        // table and the read methods resolve the reason string verbatim.
        if self.read_ownership.state() == ReadOwnershipState::Sink {
            return Err(napi::Error::from_reason("E_SINK_ACTIVE"));
        }
        self.ensure_deferred_read_bridge().await?;
        let read_rx = self
            .read_rx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream read lock poisoned"))?
            .as_ref()
            .cloned()
            .ok_or_else(|| wt_from_reason("E_STREAM_RESET"))?;
        let mut rx = {
            let _probe = await_probe::enter(&await_probe::RX_MUTEX);
            read_rx.lock().await
        };
        let read_abort = self.read_abort.notified();
        tokio::pin!(read_abort);
        if self.read_aborted.load(Ordering::Acquire) {
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
        let _probe_recv = await_probe::enter(&await_probe::RX_RECV);
        let result = match tokio::select! {
            value = rx.recv() => value,
            _ = &mut read_abort => {
                return Err(wt_from_reason("E_STREAM_RESET"));
            }
        } {
            // `chunk.take()` moves the payload out; the reservation is released
            // when the chunk drops at the end of this scope (see StreamChunk).
            Some(chunk) => Some(chunk.take().into()),
            None => {
                let deferred_slot = self
                    .deferred_read_error_slot
                    .lock()
                    .ok()
                    .and_then(|guard| guard.clone());
                if let Some(slot) = self.read_error_slot.as_ref().or(deferred_slot.as_ref()) {
                    if let Ok(guard) = slot.lock() {
                        if let Some(fault) = *guard {
                            return Err(fault.into_napi());
                        }
                    }
                }
                None
            }
        };
        Ok(result)
    }

    /// Open a native read sink on this stream (RFC_STREAM_SINK); see the
    /// bidi handle's twin for the contract.
    #[napi]
    pub fn open_read_sink(
        &self,
        env: Env,
        sab: JsTypedArray,
        options: NativeStreamSinkOptions,
    ) -> napi::bindgen_prelude::Either<StreamSinkOpenInfo, String> {
        open_read_sink_common(
            env,
            sab,
            options,
            SinkOpenCtx {
                ownership: &self.read_ownership,
                deferred_recv: &self.deferred_recv,
                deferred_terminal: &self.deferred_terminal,
                direct_bytes_consumed: &self.direct_bytes_consumed,
                sink: &self.sink,
                runtime: self.bridge_runtime,
            },
        )
    }

    #[napi]
    pub fn sink_close_begin(&self) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => {
                sink.stop.fire();
                true
            }
            None => false,
        }
    }

    #[napi]
    pub async fn sink_wait_exit(&self, timeout_ms: f64) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => wait_sink_exit(sink, timeout_ms).await,
            None => true,
        }
    }

    #[napi]
    pub fn sink_release_buffer(&self, env: Env) -> bool {
        sink_release_buffer_common(env, &self.sink)
    }

    #[napi]
    pub fn sink_stats(&self) -> Option<StreamSinkStatsSnapshot> {
        sink_stats_common(&self.sink)
    }

    #[napi]
    pub fn stop_sending(&self, code: u32) -> WtResult<()> {
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.read_aborted.store(true, Ordering::Release);
        self.read_abort.notify_waiters();
        if let Ok(mut guard) = self.stop_tx.lock() {
            if let Some(tx) = guard.take() {
                if tx.send(code).is_err() {
                    return Err(wt_from_reason("E_SESSION_CLOSED"));
                }
            }
        }
        if let Ok(mut deferred) = self.deferred_recv.lock() {
            if let Some((recv_stream, _guard)) = deferred.take() {
                recv_stream.stop(code);
            }
        }
        Ok(())
    }

    /// Release transport channels and bridge ownership immediately. N-API
    /// finalization may be delayed by the JS runtime, so stream wrappers call
    /// this during deterministic teardown instead of relying on GC.
    #[napi]
    pub fn dispose(&self) -> WtResult<()> {
        self.dispose_resources();
        self.release_live_counter();
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Bridge spawn functions
// ---------------------------------------------------------------------------

async fn finish_send_stream(
    send_stream: &mut wtransport::SendStream,
) -> std::result::Result<(), StreamFault> {
    send_stream
        .finish()
        .await
        .map_err(|error| StreamFault::from_write(&error))
}

/// What ended a write bridge's wait for its next command.
/// Whether a read result means the receive half is over for JavaScript: its
/// end or a stream error, not data. A session that ended takes the send half
/// with it, so there is nothing to watch for then.
fn read_ended_receive_half<T>(result: &Result<Option<T>>) -> bool {
    match result {
        Ok(Some(_)) => false,
        Ok(None) => true,
        Err(error) => !error
            .reason
            .starts_with(crate::stream_fault::E_SESSION_CLOSED),
    }
}

/// Waits for the peer's STOP_SENDING on a send half nobody has written. On
/// it, the half ends as the write bridge would end it: the fault is recorded
/// for the next write, RESET_STREAM goes out with the peer's code and the
/// slot share comes back. Ends without acting when cancelled, when a write
/// took the stream first, or when the stream or the connection is gone.
async fn watch_lazy_send_stop(
    stopped: impl std::future::Future<
        Output = std::result::Result<
            Option<wtransport::quinn::VarInt>,
            wtransport::quinn::StoppedError,
        >,
    >,
    cancel: oneshot::Receiver<()>,
    lazy: LazySend,
    slot: SendSlot,
    state: WriteErrorSlot,
) {
    let raw = tokio::select! {
        stop = stopped => match stop {
            Ok(Some(raw)) => raw,
            _ => return,
        },
        _ = cancel => return,
    };
    let code = crate::stream_fault::peer_app_code(raw.into_inner());
    let taken = match lazy.lock() {
        Ok(mut lazy) => {
            let taken = lazy.take();
            if taken.is_some() {
                state.record_fault(StreamFault::PeerStopped(code));
            }
            taken
        }
        Err(_) => None,
    };
    if let Some(mut send_stream) = taken {
        let _ = send_stream.reset(code);
        release_send_slot(&slot);
    }
}

enum Idle {
    Command(Option<StreamCmd>),
    Stopped(
        std::result::Result<Option<wtransport::quinn::VarInt>, wtransport::quinn::StoppedError>,
    ),
}

/// Drive one stream's write half until it finishes, fails or is reset.
///
/// Every await that can block on the peer (the next command, `write_all`, the
/// FIN ack) is raced against the out-of-band abort, so a reset takes effect
/// even with a full command queue behind a write stalled on flow control. On
/// abort the QUIC stream is reset with the caller's code, the queue is closed
/// and drained (dropping each queued chunk releases its byte reservation,
/// dropping a FIN ack sender fails its waiter), and parked writers see the
/// closed queue as `E_STREAM_RESET`.
///
/// While it waits for a command it also watches for the peer's STOP_SENDING:
/// the half is then over (the next write fails with the peer's code), so it
/// answers with RESET_STREAM carrying that code and exits, which gives back
/// the slot share the bridge holds without waiting for another write.
async fn run_write_bridge(
    mut send_stream: wtransport::SendStream,
    mut write_rx: mpsc::Receiver<StreamCmd>,
    state: WriteErrorSlot,
) {
    let stopped = send_stream.quic_stream().stopped();
    tokio::pin!(stopped);
    let mut watch_stop = true;
    let outcome: std::result::Result<(), u32> = async {
        loop {
            let idle = abortable(&state.abort, async {
                if !watch_stop {
                    return Idle::Command(write_rx.recv().await);
                }
                tokio::select! {
                    biased;
                    cmd = write_rx.recv() => Idle::Command(cmd),
                    stop = &mut stopped => Idle::Stopped(stop),
                }
            })
            .await?;
            let cmd = match idle {
                Idle::Command(Some(cmd)) => cmd,
                Idle::Command(None) => return Ok(()),
                Idle::Stopped(Ok(Some(raw))) => {
                    let code = crate::stream_fault::peer_app_code(raw.into_inner());
                    state.record_fault(StreamFault::PeerStopped(code));
                    return Err(code);
                }
                // Lost connection (or nothing to stop): only commands can end
                // the bridge now.
                Idle::Stopped(_) => {
                    watch_stop = false;
                    continue;
                }
            };
            match cmd {
                StreamCmd::Data(chunk) => {
                    // The chunk holds its byte reservation until it drops at the
                    // end of this arm, after the write completes, fails or aborts.
                    match abortable(&state.abort, send_stream.write_all(chunk.as_bytes())).await? {
                        Ok(()) => {}
                        Err(e) => {
                            state.record_fault(StreamFault::from_write(&e));
                            return Ok(());
                        }
                    }
                }
                StreamCmd::Finish => {
                    if let Err(fault) =
                        abortable(&state.abort, finish_send_stream(&mut send_stream)).await?
                    {
                        state.record_fault(fault);
                    }
                    return Ok(());
                }
                StreamCmd::FinishWithAck(done_tx) => {
                    let ret = abortable(&state.abort, finish_send_stream(&mut send_stream)).await?;
                    if let Err(fault) = ret {
                        state.record_fault(fault);
                    }
                    let _ = done_tx.send(ret);
                    return Ok(());
                }
            }
        }
    }
    .await;
    if let Err(code) = outcome {
        let _ = send_stream.reset(code);
    }
    write_rx.close();
    while write_rx.try_recv().is_ok() {}
}

fn spawn_bidi_write_bridge_on(
    rt: &tokio::runtime::Runtime,
    send_stream: wtransport::SendStream,
    slot: SendSlot,
    write_rx: mpsc::Receiver<StreamCmd>,
    state: WriteErrorSlot,
) {
    rt.spawn(async move {
        run_write_bridge(send_stream, write_rx, state).await;
        release_send_slot(&slot);
    });
}

fn spawn_recv_bridge_on_with_permit(
    rt: &tokio::runtime::Runtime,
    mut recv_stream: wtransport::RecvStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
    bridge_permit: Option<OwnedSemaphorePermit>,
) -> ReadBridgeParts {
    let (read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, stop_rx) = oneshot::channel::<u32>();
    let read_error_slot: ReadErrorSlot = Arc::new(Mutex::new(None));
    let read_budget = budget;
    let read_error_slot_clone = Arc::clone(&read_error_slot);
    rt.spawn(async move {
        let _bridge_permit = bridge_permit;
        let _guard = guard;
        let mut buf = vec![0u8; STREAM_READ_BUFFER_BYTES];
        let mut stop_rx = stop_rx;
        loop {
            let _probe_select = await_probe::enter(&await_probe::BRIDGE_SELECT);
            tokio::select! {
                res = recv_stream.read(&mut buf) => {
                    match res {
                        Ok(Some(n)) => {
                            let sz = n as u64;
                            if let Some(ref b) = read_budget {
                                if should_reset_on_oversized_chunk(sz, &read_budget) {
                                    recv_stream.stop(0);
                                    if let Ok(mut g) = read_error_slot_clone.lock() {
                                        if g.is_none() {
                                            *g = Some(StreamFault::Code("E_STREAM_RESET"));
                                        }
                                    }
                                    break;
                                }
                                // Bounded backpressure park (see reserve_for_recv):
                                // an abandoned reader must not pin this bridge, the
                                // pending read(), or the handle forever.
                                match reserve_for_recv(b, sz, &mut stop_rx).await {
                                    RecvReserveOutcome::Reserved => {}
                                    RecvReserveOutcome::TimedOut => {
                                        recv_stream.stop(0);
                                        if let Ok(mut g) = read_error_slot_clone.lock() {
                                            if g.is_none() {
                                                *g = Some(StreamFault::Code(
                                                    "E_BACKPRESSURE_TIMEOUT",
                                                ));
                                            }
                                        }
                                        break;
                                    }
                                    RecvReserveOutcome::Stopped(code) => {
                                        if let Some(c) = code {
                                            recv_stream.stop(c);
                                        }
                                        break;
                                    }
                                }
                            }
                            let chunk = StreamChunk::new(buf[..n].to_vec(), read_budget.clone(), sz);
                            // Bounded send: a full read channel with an abandoned
                            // reader must not park this bridge forever either. On
                            // the stop branch the chunk drops here, releasing its
                            // reservation via Drop.
                            let _probe_send = await_probe::enter(&await_probe::BRIDGE_SEND);
                            tokio::select! {
                                sent = read_tx.send(chunk) => {
                                    if sent.is_err() {
                                        break;
                                    }
                                }
                                code = &mut stop_rx => {
                                    if let Ok(c) = code {
                                        recv_stream.stop(c);
                                    }
                                    break;
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            if let Ok(mut guard) = read_error_slot_clone.lock() {
                                if guard.is_none() {
                                    *guard = Some(StreamFault::from_read(&e));
                                }
                            }
                            break;
                        }
                    }
                }
                code = &mut stop_rx => {
                    if let Ok(c) = code {
                        recv_stream.stop(c);
                    }
                    break;
                }
            }
        }
    });
    (read_rx, stop_tx, Some(read_error_slot))
}

/// Spawn bridge for an outgoing uni stream.
/// Returns (write_tx, write_error_slot) where write_error_slot is set on write failure.
pub fn spawn_uni_send_bridge(
    send_stream: wtransport::SendStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
) -> (mpsc::Sender<StreamCmd>, Option<WriteErrorSlot>) {
    spawn_uni_send_bridge_on(&RUNTIME, send_stream, guard, budget)
}

pub fn spawn_uni_send_bridge_on(
    rt: &tokio::runtime::Runtime,
    send_stream: wtransport::SendStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
) -> (mpsc::Sender<StreamCmd>, Option<WriteErrorSlot>) {
    let (write_tx, write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let state = WriteState::new();
    let bridge_state = Arc::clone(&state);
    rt.spawn(async move {
        let _guard = guard;
        // Each StreamCmd::Data carries its own reservation via StreamChunk.
        drop(budget);
        run_write_bridge(send_stream, write_rx, bridge_state).await;
    });

    (write_tx, Some(state))
}

fn spawn_uni_recv_bridge_on_with_permit(
    rt: &tokio::runtime::Runtime,
    mut recv_stream: wtransport::RecvStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
    bridge_permit: Option<OwnedSemaphorePermit>,
) -> (
    mpsc::Receiver<StreamChunk>,
    oneshot::Sender<u32>,
    Option<ReadErrorSlot>,
) {
    let (read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, stop_rx) = oneshot::channel::<u32>();
    let read_error_slot: ReadErrorSlot = Arc::new(Mutex::new(None));

    let read_error_slot_clone = Arc::clone(&read_error_slot);
    rt.spawn(async move {
        let _bridge_permit = bridge_permit;
        let _guard = guard;
        let mut buf = vec![0u8; STREAM_READ_BUFFER_BYTES];
        let mut stop_rx = stop_rx;
        loop {
            let _probe_select = await_probe::enter(&await_probe::BRIDGE_SELECT);
            tokio::select! {
                res = recv_stream.read(&mut buf) => {
                    match res {
                        Ok(Some(n)) => {
                            let sz = n as u64;
                            if let Some(ref b) = budget {
                                // A chunk larger than the per-stream budget can
                                // never be reserved: stop the stream instead of
                                // parking forever (see bidi recv bridge).
                                if should_reset_on_oversized_chunk(sz, &budget) {
                                    recv_stream.stop(0);
                                    if let Ok(mut g) = read_error_slot_clone.lock() {
                                        if g.is_none() {
                                            *g = Some(StreamFault::Code("E_STREAM_RESET"));
                                        }
                                    }
                                    break;
                                }
                                // Bounded backpressure park: if the byte budget is
                                // momentarily full (slow consumer), wait for a
                                // read() to release capacity — QUIC flow control
                                // pushes back on the sender meanwhile — but give up
                                // after backpressure_timeout_ms: an abandoned
                                // reader frees no capacity, and an unbounded park
                                // pinned the handle and this bridge forever.
                                // `stop_rx` still aborts promptly. On the Reserved
                                // arm the budget is reserved exactly once.
                                match reserve_for_recv(b, sz, &mut stop_rx).await {
                                    RecvReserveOutcome::Reserved => {}
                                    RecvReserveOutcome::TimedOut => {
                                        recv_stream.stop(0);
                                        if let Ok(mut g) = read_error_slot_clone.lock() {
                                            if g.is_none() {
                                                *g = Some(StreamFault::Code(
                                                    "E_BACKPRESSURE_TIMEOUT",
                                                ));
                                            }
                                        }
                                        break;
                                    }
                                    RecvReserveOutcome::Stopped(code) => {
                                        if let Some(c) = code {
                                            recv_stream.stop(c);
                                        }
                                        break;
                                    }
                                }
                            }
                            let chunk = StreamChunk::new(buf[..n].to_vec(), budget.clone(), sz);
                            // Bounded send (chunk drops on the stop branch or send
                            // failure, releasing its reservation via Drop — no
                            // manual release needed).
                            let _probe_send = await_probe::enter(&await_probe::BRIDGE_SEND);
                            tokio::select! {
                                sent = read_tx.send(chunk) => {
                                    if sent.is_err() {
                                        break;
                                    }
                                }
                                code = &mut stop_rx => {
                                    if let Ok(c) = code {
                                        recv_stream.stop(c);
                                    }
                                    break;
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            if let Ok(mut guard) = read_error_slot_clone.lock() {
                                if guard.is_none() {
                                    *guard = Some(StreamFault::from_read(&e));
                                }
                            }
                            break;
                        }
                    }
                }
                code = &mut stop_rx => {
                    if let Ok(c) = code {
                        recv_stream.stop(c);
                    }
                    break;
                }
            }
        }
    });

    (read_rx, stop_tx, Some(read_error_slot))
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_an_undelivered_untouched_send_half_is_aborted_on_drop() {
        use super::should_abort_undelivered_send as abort;
        assert!(abort(false, false, true));
        assert!(!abort(true, false, true), "delivered: keep quinn's FIN");
        assert!(!abort(false, true, true), "finished: nothing to abort");
        assert!(!abort(false, false, false), "send half already taken");
        assert!(!abort(true, true, false));
    }

    use super::*;

    fn budget(stream_queued: &Arc<AtomicU64>) -> StreamBudget {
        StreamBudget {
            server_metrics: Arc::new(crate::server_metrics::ServerMetrics::default()),
            session_metrics: Arc::new(crate::session_registry::SessionMetrics::default()),
            stream_queued: Arc::clone(stream_queued),
            max_global: 1 << 20,
            max_session: 1 << 18,
            max_stream: 1 << 16,
            capacity_notify: StreamBudget::new_notify(),
            direction: BudgetDirection::Receive,
            backpressure_timeout_ms: 1000,
            client_log: None,
        }
    }

    // A buffered inbound chunk dropped on stream/session teardown must release
    // its three-tier reservation — the stream half of the P0 leak.
    #[test]
    fn stream_chunk_drop_releases_all_tiers() {
        let stream_queued = Arc::new(AtomicU64::new(0));
        let b = budget(&stream_queued);
        assert!(b.try_reserve(400));
        assert_eq!(
            b.server_metrics.queued_bytes_global.load(Ordering::Relaxed),
            400
        );
        assert_eq!(b.session_metrics.queued_bytes.load(Ordering::Relaxed), 400);
        assert_eq!(stream_queued.load(Ordering::Relaxed), 400);

        let chunk = StreamChunk::new(vec![0u8; 400], Some(b.clone()), 400);
        drop(chunk);

        assert_eq!(
            b.server_metrics.queued_bytes_global.load(Ordering::Relaxed),
            0
        );
        assert_eq!(b.session_metrics.queued_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(stream_queued.load(Ordering::Relaxed), 0);
    }

    // take() (dequeue path) yields the payload and still releases exactly once.
    #[test]
    fn stream_chunk_take_then_drop_releases_once() {
        let stream_queued = Arc::new(AtomicU64::new(0));
        let b = budget(&stream_queued);
        assert!(b.try_reserve(400));
        let chunk = StreamChunk::new(vec![9u8; 400], Some(b.clone()), 400);
        let data = chunk.take();
        assert_eq!(data.len(), 400);
        assert_eq!(data[0], 9);
        assert_eq!(
            b.server_metrics.queued_bytes_global.load(Ordering::Relaxed),
            0
        );
        assert_eq!(stream_queued.load(Ordering::Relaxed), 0);
    }

    // No budget configured → no reservation, no release, no panic.
    #[test]
    fn stream_chunk_without_budget_is_noop() {
        let chunk = StreamChunk::new(vec![1u8; 10], None, 0);
        drop(chunk);
    }

    // The crossing budget is reconciled against the per-stream receive window:
    // a request above it can never be filled, and the floor stays at one byte
    // so a batch can never park on a budget that fits nothing.
    #[test]
    fn batch_budget_is_clamped_to_the_stream_window() {
        let stream_queued = Arc::new(AtomicU64::new(0));
        let b = budget(&stream_queued);
        assert_eq!(b.max_stream, 1 << 16);
        assert_eq!(resolve_batch_budget(1 << 20, Some(&b)), 1 << 16);
        assert_eq!(resolve_batch_budget(4096, Some(&b)), 4096);
        assert_eq!(resolve_batch_budget(0, Some(&b)), 1);
        // Without a budget the addon's own ceiling is the only bound.
        assert_eq!(resolve_batch_budget(u32::MAX, None), STREAM_BATCH_MAX_BYTES);
        assert_eq!(resolve_batch_budget(0, None), 1);
    }

    // The follow-up reads in a batch take only what is already there.
    #[test]
    fn poll_once_takes_a_ready_future_and_leaves_a_pending_one() {
        assert_eq!(poll_once(std::future::ready(7u32)), Some(7));
        assert_eq!(poll_once(std::future::pending::<u32>()), None);
    }

    // The batch loop originally matched only `Some(Ok(Some(chunk)))` and let
    // every other shape fall into one `break`, which silently discarded a
    // consumed `Err`. Each shape now has to say what it means on its own.
    #[test]
    fn a_batch_poll_that_consumed_an_error_reports_it_as_terminal() {
        use wtransport::quinn::ReadError;

        assert!(matches!(classify_batch_poll(None), BatchStep::Stop));
        assert!(matches!(
            classify_batch_poll(Some(Ok(None))),
            BatchStep::Stop
        ));

        // The defect: a reset polled to completion is consumed, and quinn will
        // never report it again, so dropping it here is the truncation.
        let reset = ReadError::Reset(wtransport::quinn::VarInt::from_u32(42));
        assert!(matches!(
            classify_batch_poll(Some(Err(reset))),
            BatchStep::Terminal(StreamFault::PeerReset(42))
        ));
        assert!(matches!(
            classify_batch_poll(Some(Err(ReadError::ClosedStream))),
            BatchStep::Terminal(StreamFault::Code("E_SESSION_CLOSED"))
        ));
    }

    // Sticky in the direction quinn is not: once a batch has consumed a
    // terminal event, every later read must report it rather than a clean EOF.
    #[test]
    fn the_terminal_latch_keeps_the_first_code_forever() {
        let latch = TerminalLatch::default();
        assert_eq!(latch.get(), None);
        latch.set(StreamFault::PeerReset(42));
        assert_eq!(latch.get(), Some(StreamFault::PeerReset(42)));
        // A later event cannot rewrite what the consumer is owed.
        latch.set(StreamFault::Code("E_SESSION_CLOSED"));
        assert_eq!(latch.get(), Some(StreamFault::PeerReset(42)));
        assert_eq!(latch.get(), Some(StreamFault::PeerReset(42)));
    }

    // Coalescing must not reorder, pad, or drop bytes, and every chunk's
    // reservation must survive until the payload has been materialized.
    #[test]
    fn coalesced_chunks_concatenate_in_order_and_hold_reservations() {
        let stream_queued = Arc::new(AtomicU64::new(0));
        let b = budget(&stream_queued);
        assert!(b.try_reserve(3));
        assert!(b.try_reserve(2));
        let batch = CoalescedChunks::new(vec![
            StreamChunk::new(vec![1, 2, 3], Some(b.clone()), 3),
            StreamChunk::new_shared(bytes::Bytes::from_static(&[4, 5]), Some(b.clone()), 2),
        ]);
        assert_eq!(batch.len, 5);
        assert_eq!(stream_queued.load(Ordering::Relaxed), 5);

        let mut dst = vec![0u8; batch.len];
        batch.copy_to(&mut dst);
        assert_eq!(dst, vec![1, 2, 3, 4, 5]);
        assert_eq!(batch.to_contiguous(), vec![1, 2, 3, 4, 5]);
        // Still reserved: the bytes have not reached JavaScript yet.
        assert_eq!(stream_queued.load(Ordering::Relaxed), 5);

        drop(batch);
        assert_eq!(stream_queued.load(Ordering::Relaxed), 0);
        assert_eq!(b.session_metrics.queued_bytes.load(Ordering::Relaxed), 0);
    }

    // Park for the first chunk, then take only what is queued — and never
    // consume the channel's terminal state while doing it.
    #[tokio::test(flavor = "current_thread")]
    async fn bridge_batch_coalesces_queued_chunks_and_leaves_eof_behind() {
        let (tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
        for chunk in [vec![1u8; 100], vec![2u8; 100], vec![3u8; 100]] {
            tx.send(StreamChunk::new(chunk, None, 0)).await.unwrap();
        }
        drop(tx);
        let handle = ClientUniRecvHandle::new(read_rx, oneshot::channel::<u32>().0);

        let first = handle
            .read_batch_inner(4096)
            .await
            .expect("batch read")
            .expect("data");
        assert_eq!(first.len, 300);

        // The closed channel was observed by try_recv but not consumed: EOF is
        // still there to be delivered as its own event.
        assert!(handle.read_batch_inner(4096).await.expect("eof").is_none());
    }

    // A budget smaller than what is queued splits the burst across crossings
    // instead of overshooting it.
    #[tokio::test(flavor = "current_thread")]
    async fn bridge_batch_stops_at_the_byte_budget() {
        let (tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
        for _ in 0..4 {
            tx.send(StreamChunk::new(vec![7u8; 100], None, 0))
                .await
                .unwrap();
        }
        let handle = ClientUniRecvHandle::new(read_rx, oneshot::channel::<u32>().0);

        let first = handle
            .read_batch_inner(150)
            .await
            .expect("batch read")
            .expect("data");
        assert_eq!(
            first.len, 200,
            "the chunk that crosses the budget completes"
        );
        let second = handle
            .read_batch_inner(150)
            .await
            .expect("batch read")
            .expect("data");
        assert_eq!(second.len, 200);
        drop(tx);
        assert!(handle.read_batch_inner(150).await.expect("eof").is_none());
    }

    fn deferred_config() -> DeferredStreamBudgetConfig {
        DeferredStreamBudgetConfig::new(
            Arc::new(crate::server_metrics::ServerMetrics::default()),
            Arc::new(crate::session_registry::SessionMetrics::default()),
            1 << 20,
            1 << 18,
            1 << 16,
            1000,
        )
    }

    #[test]
    fn write_pieces_splits_only_what_the_budget_cannot_reserve() {
        let budget = deferred_config().materialize();
        assert_eq!(budget.max_reservation(), 1 << 16);
        let pieces = write_pieces((0..200_000u32).map(|i| i as u8).collect(), Some(&budget));
        assert_eq!(
            pieces.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![65_536, 65_536, 65_536, 3_392]
        );
        assert_eq!(
            pieces.concat(),
            (0..200_000u32).map(|i| i as u8).collect::<Vec<_>>()
        );
        assert_eq!(write_pieces(vec![1; 65_536], Some(&budget)).len(), 1);
        assert_eq!(
            write_pieces(vec![1; 1 << 20], None).len(),
            1,
            "no budget, no split"
        );
    }

    /// A write larger than maxQueuedBytesPerStream used to park on a
    /// reservation that could never succeed until E_BACKPRESSURE_TIMEOUT.
    #[tokio::test(flavor = "current_thread")]
    async fn a_write_larger_than_the_stream_budget_is_queued_in_order() {
        let (write_tx, mut write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
        let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
        let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
        let handle = ClientBidiStreamHandle::new(read_rx, write_tx, stop_tx);
        *handle.deferred_budget.lock().unwrap() = Some(deferred_config());
        let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();

        let drain = tokio::spawn(async move {
            let mut got = Vec::new();
            while got.len() < 300_000 {
                match write_rx.recv().await {
                    Some(StreamCmd::Data(chunk)) => {
                        let bytes = chunk.take();
                        assert!(bytes.len() <= 1 << 16);
                        got.extend_from_slice(&bytes);
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            got
        });
        handle
            .write_bytes(payload.clone())
            .await
            .expect("an oversized write must be queued, not timed out");
        assert_eq!(drain.await.expect("drain"), payload);
    }

    /// An accepted stream that is only ever written to (push-style server) must
    /// still install its byte budget: the deferred config is otherwise dropped
    /// on the floor and the documented queue limits go unenforced.
    #[tokio::test(flavor = "current_thread")]
    async fn write_path_materializes_deferred_budget() {
        let (write_tx, _write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
        let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
        let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
        let handle = ClientBidiStreamHandle::new(read_rx, write_tx, stop_tx);
        *handle.deferred_budget.lock().unwrap() = Some(deferred_config());

        handle
            .write_bytes(vec![7u8; 128])
            .await
            .expect("write must succeed");

        let installed = handle.budget.lock().unwrap().clone();
        let installed = installed.expect("write path must materialize the deferred budget");
        assert!(
            handle.deferred_budget.lock().unwrap().is_none(),
            "deferred config must be consumed exactly once"
        );
        // Writes are accounted on the send side of the materialized budget;
        // the receive side stays empty for the peer's data.
        let send = handle
            .send_budget
            .lock()
            .unwrap()
            .clone()
            .expect("write path must derive the send budget");
        assert_eq!(send.direction, BudgetDirection::Send);
        assert_eq!(send.stream_queued.load(Ordering::Relaxed), 128);
        assert_eq!(
            send.server_metrics
                .queued_bytes_global_send
                .load(Ordering::Relaxed),
            128
        );
        assert_eq!(
            send.session_metrics
                .queued_bytes_send
                .load(Ordering::Relaxed),
            128
        );
        assert_eq!(installed.stream_queued.load(Ordering::Relaxed), 0);
        assert_eq!(
            installed
                .server_metrics
                .queued_bytes_global
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            installed
                .session_metrics
                .queued_bytes
                .load(Ordering::Relaxed),
            0
        );
    }

    /// Repeated writes must accumulate against the same materialized budget
    /// rather than minting a fresh (empty) one per call.
    #[tokio::test(flavor = "current_thread")]
    async fn repeated_writes_share_one_materialized_budget() {
        let (write_tx, _write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
        let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
        let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
        let handle = ClientBidiStreamHandle::new(read_rx, write_tx, stop_tx);
        *handle.deferred_budget.lock().unwrap() = Some(deferred_config());

        for _ in 0..3 {
            handle
                .write_bytes(vec![1u8; 64])
                .await
                .expect("write must succeed");
        }

        let send = handle.send_budget.lock().unwrap().clone().expect("budget");
        assert_eq!(send.stream_queued.load(Ordering::Relaxed), 192);
    }

    /// The bidi stall: with one shared budget, queued writes filled it and the
    /// receive side could no longer reserve. Each side must have its own room.
    #[test]
    fn a_full_receive_side_leaves_the_send_side_its_own_room() {
        let stream_queued = Arc::new(AtomicU64::new(0));
        let recv = budget(&stream_queued);
        let send = recv.for_send();
        let full = recv.max_reservation();
        assert!(recv.try_reserve(full), "receive side fills its share");
        assert!(!recv.try_reserve(1), "receive side is full");
        assert!(send.try_reserve(full), "send side still has its own share");
        assert!(!send.try_reserve(1), "send side is full");
        recv.release(full);
        assert!(
            recv.try_reserve(1),
            "a receive release frees only receive room"
        );
        assert!(!send.try_reserve(1));
        send.release(full);
        recv.release(1);
        assert_eq!(
            recv.server_metrics
                .queued_bytes_global
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            recv.server_metrics
                .queued_bytes_global_send
                .load(Ordering::Relaxed),
            0
        );
    }

    /// Each direction may use half of the session and global caps and the
    /// whole per-stream cap, so the total stays the configured cap.
    #[test]
    fn each_direction_gets_half_the_session_and_global_caps() {
        let stream_queued = Arc::new(AtomicU64::new(0));
        let mut b = budget(&stream_queued);
        b.max_stream = 1 << 30;
        assert_eq!(
            b.max_reservation(),
            (b.max_session / 2).min(b.max_global / 2)
        );
        b.max_session = 1 << 30;
        b.max_global = 1 << 30;
        b.max_stream = 1000;
        assert_eq!(
            b.max_reservation(),
            1000,
            "the per-stream cap is not halved"
        );
    }

    #[test]
    fn recv_bridge_oversized_chunk_guard_matches_budget_limit() {
        let stream_queued = Arc::new(AtomicU64::new(0));
        let b = budget(&stream_queued);
        assert!(
            should_reset_on_oversized_chunk(b.max_stream + 1, &Some(b.clone())),
            "chunks above max_stream must request stream reset"
        );
        assert!(
            !should_reset_on_oversized_chunk(b.max_stream, &Some(b.clone())),
            "chunks at max_stream must be buffered"
        );
        assert!(
            !should_reset_on_oversized_chunk(b.max_stream + 1, &None),
            "chunks without a budget must not trigger the oversized guard"
        );
    }

    // ----- write deadline and out-of-band reset -----------------------------

    fn send_budget(timeout_ms: u64, max_stream: u64) -> StreamBudget {
        StreamBudget {
            server_metrics: Arc::new(crate::server_metrics::ServerMetrics::default()),
            session_metrics: Arc::new(crate::session_registry::SessionMetrics::default()),
            stream_queued: Arc::new(AtomicU64::new(0)),
            max_global: 1 << 30,
            max_session: 1 << 30,
            max_stream,
            capacity_notify: StreamBudget::new_notify(),
            direction: BudgetDirection::Receive,
            backpressure_timeout_ms: timeout_ms,
            client_log: None,
        }
    }

    fn queued_send_bytes(b: &StreamBudget) -> (u64, u64) {
        (
            b.server_metrics
                .queued_bytes_global_send
                .load(Ordering::Relaxed),
            b.session_metrics.queued_bytes_send.load(Ordering::Relaxed),
        )
    }

    /// A command queue filled to capacity with nobody draining it: the test
    /// double for a write bridge parked on QUIC flow control.
    fn parked_bridge_queue() -> (mpsc::Sender<StreamCmd>, mpsc::Receiver<StreamCmd>) {
        let (tx, rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
        for _ in 0..STREAM_CHANNEL_CAPACITY {
            tx.try_send(StreamCmd::Data(StreamChunk::new(vec![0u8; 8], None, 0)))
                .map_err(|_| ())
                .expect("fill the queue");
        }
        (tx, rx)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_write_behind_a_full_command_queue_fails_at_the_deadline_and_releases_its_bytes() {
        let b = send_budget(200, 1 << 20);
        let (tx, _rx) = parked_bridge_queue();
        let handle = ClientUniSendHandle::new_with_budget(tx, Some(b.clone()));

        let started = tokio::time::Instant::now();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_millis(1500),
            handle.write_bytes(vec![1u8; 512]),
        )
        .await
        .expect("the write must fail at its deadline, not pend until the session ends");
        assert!(outcome
            .expect_err("queue is full")
            .reason
            .starts_with("E_BACKPRESSURE_TIMEOUT"),);
        assert!(started.elapsed() < std::time::Duration::from_millis(1000));
        assert_eq!(queued_send_bytes(&b), (0, 0), "the reservation is released");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_bidi_write_behind_a_full_command_queue_fails_at_the_deadline() {
        let (tx, _rx) = parked_bridge_queue();
        let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
        let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
        let handle = ClientBidiStreamHandle::new(read_rx, tx, stop_tx);
        *handle.deferred_budget.lock().unwrap() = Some(DeferredStreamBudgetConfig::new(
            Arc::new(crate::server_metrics::ServerMetrics::default()),
            Arc::new(crate::session_registry::SessionMetrics::default()),
            1 << 30,
            1 << 30,
            1 << 20,
            200,
        ));

        let outcome = tokio::time::timeout(
            std::time::Duration::from_millis(1500),
            handle.write_bytes(vec![1u8; 512]),
        )
        .await
        .expect("the write must fail at its deadline, not pend");
        assert!(outcome
            .expect_err("queue is full")
            .reason
            .starts_with("E_BACKPRESSURE_TIMEOUT"),);
        let send = handle.send_budget.lock().unwrap().clone().expect("budget");
        assert_eq!(queued_send_bytes(&send), (0, 0));
        assert_eq!(send.stream_queued.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn finish_wait_behind_a_full_command_queue_fails_at_the_deadline() {
        let b = send_budget(200, 1 << 20);
        let (tx, _rx) = parked_bridge_queue();
        let handle = ClientUniSendHandle::new_with_budget(tx, Some(b));

        let outcome = tokio::time::timeout(
            std::time::Duration::from_millis(1500),
            handle.finish_wait_inner(),
        )
        .await
        .expect("finishWait must be bounded");
        assert!(outcome
            .expect_err("queue is full")
            .reason
            .starts_with("E_BACKPRESSURE_TIMEOUT"),);
        // The stream stays resettable: reset is out of band and never queues.
        handle.reset(5).expect("reset after a timed-out finish");
    }

    struct Loopback {
        client: wtransport::Connection,
        server: wtransport::Connection,
        _client_endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>,
        _server_endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Server>,
    }

    async fn loopback_pair() -> Loopback {
        loopback_pair_with(None).await
    }

    /// A loopback pair whose server advertises `server_transport` (QUIC
    /// defaults when `None`).
    async fn loopback_pair_with(
        server_transport: Option<wtransport::config::QuicTransportConfig>,
    ) -> Loopback {
        use wtransport::{ClientConfig, Endpoint, Identity, ServerConfig};
        let identity = Identity::self_signed(["localhost", "127.0.0.1"]).expect("identity");
        let builder = ServerConfig::builder().with_bind_address(([127, 0, 0, 1], 0).into());
        let config = match server_transport {
            Some(transport) => builder.with_custom_transport(identity, transport).build(),
            None => builder.with_identity(identity).build(),
        };
        let server_endpoint = Endpoint::server(config).expect("server endpoint");
        let port = server_endpoint.local_addr().expect("addr").port();
        let accept = tokio::spawn(async move {
            let request = server_endpoint.accept().await.await.expect("incoming");
            let session = request.accept().await.expect("session");
            (server_endpoint, session)
        });
        let client_endpoint = Endpoint::client(
            ClientConfig::builder()
                .with_bind_default()
                .with_no_cert_validation()
                .build(),
        )
        .expect("client endpoint");
        let client = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            client_endpoint.connect(format!("https://127.0.0.1:{port}")),
        )
        .await
        .expect("connect in time")
        .expect("connect");
        let (server_endpoint, server) = accept.await.expect("accept task");
        Loopback {
            client,
            server,
            _client_endpoint: client_endpoint,
            _server_endpoint: server_endpoint,
        }
    }

    fn credit_limited_transport(bidi: u32, uni: u32) -> wtransport::config::QuicTransportConfig {
        let mut transport = wtransport::config::QuicTransportConfig::default();
        transport.max_concurrent_bidi_streams(bidi.into());
        transport.max_concurrent_uni_streams(uni.into());
        transport
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_open_without_peer_bidi_credit_is_refused_at_once_and_succeeds_once_credit_returns()
    {
        // The session's CONNECT request takes one of the two.
        let lb = loopback_pair_with(Some(credit_limited_transport(2, 8))).await;
        let opening = open_with_credit(lb.client.open_bi()).expect("first stream has credit");
        let (mut send, _recv) = opening.await.expect("bi");
        assert_eq!(
            open_with_credit(lb.client.open_bi()).err().as_deref(),
            Some("E_LIMIT_EXCEEDED: no stream credit from the peer"),
        );

        send.finish().await.expect("finish");
        let (mut peer_send, mut peer_recv) =
            tokio::time::timeout(std::time::Duration::from_secs(5), lb.server.accept_bi())
                .await
                .expect("accept in time")
                .expect("accept");
        let mut buf = [0u8; 16];
        while tokio::time::timeout(std::time::Duration::from_secs(5), peer_recv.read(&mut buf))
            .await
            .expect("read in time")
            .expect("read")
            .is_some()
        {}
        peer_send.finish().await.expect("peer finish");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match open_with_credit(lb.client.open_bi()) {
                Ok(_) => break,
                Err(message) => {
                    assert_eq!(message, "E_LIMIT_EXCEEDED: no stream credit from the peer");
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "credit never returned"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_open_without_peer_uni_credit_is_refused_at_once() {
        // HTTP/3 takes some of the peer's uni credit for its own streams.
        let lb = loopback_pair_with(Some(credit_limited_transport(8, 6))).await;
        let mut held = Vec::new();
        let refusal = loop {
            match open_with_credit(lb.client.open_uni()) {
                Ok(opening) => held.push(opening.await.expect("uni")),
                Err(message) => break message,
            }
            assert!(held.len() <= 6, "more uni streams than the peer's credit");
        };
        assert_eq!(refusal, "E_LIMIT_EXCEEDED: no stream credit from the peer");
        assert!(!held.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_open_on_a_closed_connection_reports_the_session_end() {
        let lb = loopback_pair().await;
        lb.client.close(0u32.into(), b"");
        let message = open_with_credit(lb.client.open_bi())
            .err()
            .expect("refused");
        assert!(message.starts_with("E_SESSION_CLOSED"), "{message}");
    }

    async fn open_uni_handle(lb: &Loopback, budget: &StreamBudget) -> Arc<ClientUniSendHandle> {
        let send = lb
            .client
            .open_uni()
            .await
            .expect("open")
            .await
            .expect("uni");
        let (tx, slot) = spawn_uni_send_bridge_on(&RUNTIME, send, None, Some(budget.clone()));
        Arc::new(ClientUniSendHandle::new_with_budget_and_slot(
            tx,
            Some(budget.clone()),
            slot,
        ))
    }

    /// Read until EOF or an error, within a bound.
    async fn read_peer_to_end(
        recv: &mut wtransport::RecvStream,
    ) -> (Vec<u8>, std::result::Result<(), StreamFault>) {
        let mut got = Vec::new();
        let mut buf = vec![0u8; 16 * 1024];
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match recv.read(&mut buf).await {
                    Ok(Some(n)) => got.extend_from_slice(&buf[..n]),
                    Ok(None) => return Ok(()),
                    Err(e) => return Err(StreamFault::from_read(&e)),
                }
            }
        })
        .await
        .expect("the peer must see EOF or a reset within 5s");
        (got, outcome)
    }

    async fn wait_until(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while !check() {
            assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    type ServerSlot = (
        Arc<crate::server_metrics::ServerMetrics>,
        Arc<crate::session_registry::SessionMetrics>,
    );

    fn server_slot(bidi: bool) -> (ServerSlot, StreamGuard) {
        let metrics = Arc::new(crate::server_metrics::ServerMetrics::default());
        let session = Arc::new(crate::session_registry::SessionMetrics::default());
        let counter = if bidi {
            &session.streams_bidi_active
        } else {
            &session.streams_uni_active
        };
        assert!(metrics.try_admit_stream_with_session(counter, 8, 8));
        let guard = StreamGuard::server(Arc::clone(&metrics), Arc::clone(&session), bidi, None);
        ((metrics, session), guard)
    }

    async fn deferred_server_bidi(lb: &Loopback) -> (ServerSlot, ClientBidiStreamHandle) {
        let (send, recv) = lb
            .server
            .open_bi()
            .await
            .expect("open")
            .await
            .expect("bidi");
        let (slot, guard) = server_slot(true);
        let handle = ClientBidiStreamHandle::new_deferred(recv, send, guard, None);
        (slot, handle)
    }

    fn abandoned(slot: &ServerSlot) -> u64 {
        slot.0.streams_abandoned.load(Ordering::Relaxed)
    }

    async fn slot_released(slot: &ServerSlot) {
        wait_until("the stream slot is released", || {
            slot.0.streams_active.load(Ordering::Relaxed) == 0
        })
        .await;
        assert_eq!(slot.1.streams_active(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_delivered_stream_dropped_untouched_is_counted_as_abandoned() {
        let lb = loopback_pair().await;
        let (slot, handle) = deferred_server_bidi(&lb).await;
        handle.mark_delivered();
        assert_eq!(slot.0.streams_active.load(Ordering::Relaxed), 1);
        drop(handle);
        slot_released(&slot).await;
        assert_eq!(abandoned(&slot), 1);
        assert_eq!(slot.1.streams_abandoned.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_client_slot_counts_an_abandoned_stream_on_its_session() {
        let metrics = Arc::new(crate::client::ClientMetrics::default());
        for (abandon, expected) in [(false, 0), (true, 1)] {
            assert!(metrics.try_admit_stream(true, 1));
            let mut guard = StreamGuard::client(Arc::clone(&metrics), true);
            if abandon {
                guard.mark_abandoned();
            }
            drop(guard);
            assert_eq!(metrics.streams_active.load(Ordering::Relaxed), 0);
            assert_eq!(metrics.streams_abandoned.load(Ordering::Relaxed), expected);
        }
    }

    #[test]
    fn a_client_session_warns_on_its_first_abandoned_stream_only() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let chan = crate::client_log::ClientLogChannel::for_tests(tx, false);
        let metrics = Arc::new(crate::client::ClientMetrics {
            log: Some(chan.for_session("client-1", "127.0.0.1", 4433)),
            ..Default::default()
        });
        for _ in 0..3 {
            assert!(metrics.try_admit_stream(false, 1));
            let mut guard = StreamGuard::client(Arc::clone(&metrics), false);
            guard.mark_abandoned();
            drop(guard);
        }
        assert_eq!(metrics.streams_abandoned.load(Ordering::Relaxed), 3);
        let event = rx.try_recv().expect("one warning");
        assert_eq!(
            (event.level.as_str(), event.msg.as_str()),
            ("warn", crate::server_metrics::ABANDONED_STREAM_WARNING)
        );
        assert!(rx.try_recv().is_err(), "warned once");
    }

    #[tokio::test]
    async fn a_client_stream_write_that_times_out_on_its_budget_is_logged_once() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let chan = crate::client_log::ClientLogChannel::for_tests(tx, false);
        let budget = StreamBudget {
            client_log: Some(chan.for_session("client-1", "127.0.0.1", 4433)),
            ..send_budget(1, 4)
        }
        .for_send();
        assert!(budget.try_reserve(4));
        for _ in 0..3 {
            assert!(!budget.reserve_or_wait(4).await);
        }
        let event = rx.try_recv().expect("one event");
        assert_eq!(
            event.msg,
            "backpressure timeout: stream write (E_BACKPRESSURE_TIMEOUT)"
        );
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn streams_the_application_dealt_with_are_not_counted_as_abandoned() {
        let lb = loopback_pair().await;

        // Never handed to JS: dropped from the accept queue, not by the app.
        let (slot, handle) = deferred_server_bidi(&lb).await;
        drop(handle);
        slot_released(&slot).await;
        assert_eq!(abandoned(&slot), 0, "undelivered");

        let (slot, handle) = deferred_server_bidi(&lb).await;
        handle.mark_delivered();
        handle.dispose().expect("dispose");
        slot_released(&slot).await;
        drop(handle);
        assert_eq!(abandoned(&slot), 0, "disposed");

        let (slot, handle) = deferred_server_bidi(&lb).await;
        handle.mark_delivered();
        handle.stop_sending(3).expect("stopSending");
        handle.reset(3).expect("reset");
        slot_released(&slot).await;
        drop(handle);
        assert_eq!(abandoned(&slot), 0, "stopped and reset");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_bidi_stream_with_one_half_open_holds_its_slot_and_counts_it_if_dropped() {
        let lb = loopback_pair().await;

        let (slot, handle) = deferred_server_bidi(&lb).await;
        handle.mark_delivered();
        handle.stop_sending(3).expect("stopSending");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            slot.0.streams_active.load(Ordering::Relaxed),
            1,
            "send open"
        );
        drop(handle);
        slot_released(&slot).await;
        assert_eq!(abandoned(&slot), 1, "writable never ended");

        let (slot, handle) = deferred_server_bidi(&lb).await;
        handle.mark_delivered();
        handle.reset(4).expect("reset");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            slot.0.streams_active.load(Ordering::Relaxed),
            1,
            "recv open"
        );
        drop(handle);
        slot_released(&slot).await;
        assert_eq!(abandoned(&slot), 1, "readable never ended");
    }

    /// A create call that loses its caller (the session closing under it)
    /// drops the handle before JS ever sees it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_created_stream_dropped_before_delivery_is_not_counted_as_abandoned() {
        let lb = loopback_pair().await;

        let (send, recv) = lb
            .server
            .open_bi()
            .await
            .expect("open")
            .await
            .expect("bidi");
        let (slot, guard) = server_slot(true);
        let handle = ClientBidiStreamHandle::new_deferred_with_budget(
            recv,
            send,
            guard,
            send_budget(10_000, 1 << 20),
            BridgeRuntime::Server,
        )
        .pending_delivery();
        drop(handle);
        slot_released(&slot).await;
        assert_eq!(abandoned(&slot), 0, "bidi");

        let b = send_budget(10_000, 1 << 20);
        let send = lb
            .server
            .open_uni()
            .await
            .expect("open")
            .await
            .expect("uni");
        let (slot, mut guard) = server_slot(false);
        let watch = guard.abandoned_watch();
        let (tx, error_slot) =
            spawn_uni_send_bridge_on(&RUNTIME, send, Some(guard), Some(b.clone()));
        let handle = ClientUniSendHandle::new_with_budget_and_slot(tx, Some(b), error_slot)
            .watching_slot(watch);
        drop(handle);
        slot_released(&slot).await;
        assert_eq!(abandoned(&slot), 0, "uni");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stream_dropped_while_its_read_bridge_runs_is_counted_as_abandoned() {
        let lb = loopback_pair().await;
        let (slot, handle) = deferred_server_bidi(&lb).await;
        handle.mark_delivered();
        handle.ensure_deferred_read_bridge().await.expect("bridge");
        // The peer never finishes, so only dropping the handle ends the bridge.
        assert_eq!(slot.0.streams_active.load(Ordering::Relaxed), 1);
        drop(handle);
        slot_released(&slot).await;
        assert_eq!(abandoned(&slot), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stream_whose_bridge_reached_the_end_is_not_counted_as_abandoned() {
        let lb = loopback_pair().await;
        let accept = {
            let client = lb.client.clone();
            tokio::spawn(async move { client.accept_bi().await.expect("accept") })
        };
        let (slot, handle) = deferred_server_bidi(&lb).await;
        handle.mark_delivered();
        // A bidi stream is announced to the peer by its first bytes.
        handle.write_bytes(vec![1u8]).await.expect("write");
        let (mut peer_send, _peer_recv) =
            tokio::time::timeout(std::time::Duration::from_secs(5), accept)
                .await
                .expect("the peer sees the stream")
                .expect("accept task");
        handle.ensure_deferred_read_bridge().await.expect("bridge");
        peer_send.finish().await.expect("peer finish");
        handle.finish_wait_inner().await.expect("finish");
        // The bridge reads the end and gives the slot back on its own.
        slot_released(&slot).await;
        drop(handle);
        assert_eq!(abandoned(&slot), 0);
    }

    /// A server bidi stream the client opened and announced with one byte,
    /// as a deferred handle holding a server slot, and the client's halves.
    async fn accepted_server_bidi(
        lb: &Loopback,
    ) -> (
        ServerSlot,
        ClientBidiStreamHandle,
        wtransport::SendStream,
        wtransport::RecvStream,
    ) {
        let (mut peer_send, peer_recv) = lb
            .client
            .open_bi()
            .await
            .expect("open")
            .await
            .expect("bidi");
        peer_send.write_all(&[1]).await.expect("announce");
        let (send, recv) =
            tokio::time::timeout(std::time::Duration::from_secs(5), lb.server.accept_bi())
                .await
                .expect("the server sees the stream")
                .expect("accept");
        let (slot, guard) = server_slot(true);
        let handle = ClientBidiStreamHandle::new_deferred(recv, send, guard, None);
        handle.mark_delivered();
        let first = handle
            .read_inner()
            .await
            .expect("first read")
            .expect("data");
        assert_eq!(first.as_ref(), &[1]);
        (slot, handle, peer_send, peer_recv)
    }

    fn active(slot: &ServerSlot) -> u64 {
        slot.0.streams_active.load(Ordering::Relaxed)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reset_ends_only_the_send_half_and_sends_no_stop_sending() {
        let lb = loopback_pair().await;
        let (slot, handle, mut peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
        handle.reset(5).expect("reset");
        let (_, peer_read) = read_peer_to_end(&mut peer_recv).await;
        assert_eq!(peer_read, Err(StreamFault::PeerReset(5)));
        // No STOP_SENDING reached the peer: its writes still go through.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), peer_send.stopped())
                .await
                .is_err(),
            "the peer was stopped"
        );
        peer_send.write_all(&[2]).await.expect("peer write");
        let next = handle.read_inner().await.expect("read").expect("data");
        assert_eq!(next.as_ref(), &[2]);
        assert_eq!(active(&slot), 1, "the receive half is still open");
        peer_send.finish().await.expect("peer finish");
        assert!(handle.read_inner().await.expect("eof").is_none());
        slot_released(&slot).await;
        drop(handle);
        assert_eq!(abandoned(&slot), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_peer_reset_leaves_the_send_half_open_and_the_slot_held() {
        let lb = loopback_pair().await;
        let (slot, handle, mut peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
        peer_send.reset(42).expect("peer reset");
        let err = handle
            .read_inner()
            .await
            .err()
            .expect("the read sees the reset");
        assert_eq!(err.reason, StreamFault::PeerReset(42).message());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(active(&slot), 1, "the send half is still open");
        handle
            .write_bytes(vec![7])
            .await
            .expect("write after the peer reset");
        handle.finish_wait_inner().await.expect("finish");
        let (got, peer_read) = read_peer_to_end(&mut peer_recv).await;
        assert_eq!((got, peer_read), (vec![7], Ok(())));
        slot_released(&slot).await;
        drop(handle);
        assert_eq!(abandoned(&slot), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_idle_send_half_ends_on_the_peers_stop_sending_once_its_receive_half_ended() {
        let lb = loopback_pair().await;
        let (slot, handle, mut peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
        // What a destroyed peer stream sends: STOP_SENDING and RESET_STREAM.
        peer_recv
            .quic_stream_mut()
            .stop(43u32.into())
            .expect("peer stop");
        peer_send.reset(42).expect("peer reset");
        handle
            .read_inner()
            .await
            .err()
            .expect("the read sees the reset");
        // No write ever touches the send half, yet the slot comes back.
        slot_released(&slot).await;
        let err = handle
            .write_bytes(vec![1])
            .await
            .expect_err("the half is over");
        assert_eq!(err.reason, StreamFault::PeerStopped(43).message());
        drop(handle);
        assert_eq!(abandoned(&slot), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_local_stop_lets_an_idle_send_half_end_on_the_peers_stop_sending() {
        let lb = loopback_pair().await;
        for peer_stops_first in [true, false] {
            let (slot, handle, _peer_send, peer_recv) = accepted_server_bidi(&lb).await;
            if peer_stops_first {
                peer_recv.stop(10);
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                assert_eq!(active(&slot), 1, "the receive half is still open");
                handle.stop_sending(8).expect("stop");
            } else {
                handle.stop_sending(8).expect("stop");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                assert_eq!(active(&slot), 1, "the send half is still open");
                peer_recv.stop(10);
            }
            slot_released(&slot).await;
            let err = handle
                .write_bytes(vec![1])
                .await
                .expect_err("the half is over");
            assert_eq!(
                err.reason,
                StreamFault::PeerStopped(10).message(),
                "peer_stops_first={peer_stops_first}"
            );
            drop(handle);
            assert_eq!(abandoned(&slot), 0);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_idle_send_watch_starts_once_and_ends_on_a_write_or_dispose() {
        let lb = loopback_pair().await;
        let watchers =
            |handle: &ClientBidiStreamHandle| Arc::strong_count(&handle.lazy_send_stream) - 1;

        let (_slot, handle, _peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
        assert_eq!(watchers(&handle), 0, "a lazy send half is not watched");
        handle.stop_sending(8).expect("stop");
        handle.watch_idle_send_half();
        assert_eq!(watchers(&handle), 1);
        handle.write_bytes(vec![3]).await.expect("write");
        wait_until("a write ends the watch", || watchers(&handle) == 0).await;
        handle.finish_wait_inner().await.expect("finish");
        let (got, outcome) = read_peer_to_end(&mut peer_recv).await;
        assert_eq!((got, outcome), (vec![3], Ok(())));

        let (slot, handle, _peer_send, _peer_recv) = accepted_server_bidi(&lb).await;
        handle.stop_sending(8).expect("stop");
        assert_eq!(watchers(&handle), 1);
        handle.dispose().expect("dispose");
        wait_until("dispose ends the watch", || watchers(&handle) == 0).await;
        slot_released(&slot).await;

        let (slot, handle, _peer_send, _peer_recv) = accepted_server_bidi(&lb).await;
        handle.stop_sending(8).expect("stop");
        handle.reset(4).expect("reset");
        wait_until("a reset ends the watch", || watchers(&handle) == 0).await;
        slot_released(&slot).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_that_finds_the_session_gone_starts_no_watch() {
        let lb = loopback_pair().await;
        let (_slot, handle, _peer_send, _peer_recv) = accepted_server_bidi(&lb).await;
        lb.server.close(0u32.into(), b"bye");
        let err = handle.read_inner().await.err().expect("session gone");
        assert!(err.reason.starts_with("E_SESSION_CLOSED"), "{}", err.reason);
        assert_eq!(Arc::strong_count(&handle.lazy_send_stream), 1);
    }

    #[test]
    fn only_a_read_that_ends_the_stream_itself_starts_a_watch() {
        let data: Result<Option<u8>> = Ok(Some(1));
        let eof: Result<Option<u8>> = Ok(None);
        let reset: Result<Option<u8>> = Err(StreamFault::PeerReset(3).into_napi());
        let gone: Result<Option<u8>> = Err(StreamFault::Code("E_SESSION_CLOSED").into_napi());
        assert!(!read_ended_receive_half(&data));
        assert!(read_ended_receive_half(&eof));
        assert!(read_ended_receive_half(&reset));
        assert!(!read_ended_receive_half(&gone));
    }

    /// What an idle send half costs while it waits for the peer, before (a
    /// write bridge with its 256-slot command queue) and after (the watcher).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_idle_send_watch_costs_less_than_a_write_bridge() {
        let lb = loopback_pair().await;
        let (send, _recv) = lb
            .client
            .open_bi()
            .await
            .expect("open")
            .await
            .expect("bidi");
        let (_tx, rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
        let bridge = run_write_bridge(send, rx, WriteState::new());
        // tokio allocates the first 32-slot block of a bounded channel up front.
        let queue_block = 32 * std::mem::size_of::<StreamCmd>();
        let before = std::mem::size_of_val(&bridge) + queue_block;
        drop(bridge);

        let (send, _recv) = lb
            .client
            .open_bi()
            .await
            .expect("open")
            .await
            .expect("bidi");
        let stopped = send.quic_stream().stopped();
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let watch = watch_lazy_send_stop(
            stopped,
            cancel_rx,
            Arc::new(Mutex::new(Some(send))),
            Arc::new(Mutex::new(None)),
            WriteState::new(),
        );
        let after = std::mem::size_of_val(&watch);
        eprintln!("idle send half: write bridge {before} bytes (future + queue block), watcher {after} bytes");
        assert!(after < before, "watcher {after} >= bridge {before}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unfinished_send_stream_dropped_is_counted_as_abandoned() {
        let lb = loopback_pair().await;
        let b = send_budget(10_000, 1 << 20);
        for (finish, expected) in [(false, 1), (true, 0)] {
            let send = lb
                .server
                .open_uni()
                .await
                .expect("open")
                .await
                .expect("uni");
            let (slot, mut guard) = server_slot(false);
            let watch = guard.abandoned_watch();
            let (tx, error_slot) =
                spawn_uni_send_bridge_on(&RUNTIME, send, Some(guard), Some(b.clone()));
            let handle =
                ClientUniSendHandle::new_with_budget_and_slot(tx, Some(b.clone()), error_slot)
                    .watching_slot(watch);
            handle.mark_delivered();
            if finish {
                handle.finish().expect("finish");
            }
            drop(handle);
            slot_released(&slot).await;
            assert_eq!(abandoned(&slot), expected, "finish={finish}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reset_aborts_a_write_stalled_on_flow_control_and_settles_pending_writers() {
        let lb = loopback_pair().await;
        let b = send_budget(10_000, 16 << 20);
        let handle = open_uni_handle(&lb, &b).await;

        // Far above any default stream window and never read by the peer, so the
        // bridge parks inside write_all.
        handle
            .write_bytes(vec![7u8; 12 << 20])
            .await
            .expect("first write is admitted");
        let writer = {
            let handle = Arc::clone(&handle);
            tokio::spawn(async move {
                // Small writes queue behind the stalled one; the 257th parks on
                // the full command channel.
                loop {
                    if let Err(e) = handle.write_bytes(vec![1u8; 512]).await {
                        return e.reason;
                    }
                }
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !writer.is_finished(),
            "the writer is parked behind the queue"
        );
        assert!(queued_send_bytes(&b).1 > 12 << 20, "bytes are still held");

        let mut peer = lb.server.accept_uni().await.expect("accept uni");
        handle.reset(7).expect("reset");

        let reason = tokio::time::timeout(std::time::Duration::from_secs(2), writer)
            .await
            .expect("a parked writer must settle after reset")
            .expect("join");
        assert!(reason.starts_with("E_STREAM_RESET"), "{reason}");
        wait_until("send reservations released", || {
            queued_send_bytes(&b) == (0, 0)
        })
        .await;
        let (_, outcome) = read_peer_to_end(&mut peer).await;
        assert_eq!(outcome, Err(StreamFault::PeerReset(7)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn writes_then_finish_deliver_in_order_then_fin() {
        let lb = loopback_pair().await;
        let b = send_budget(5000, 1 << 20);
        let handle = open_uni_handle(&lb, &b).await;
        for part in [
            b"alpha-".as_slice(),
            b"beta-".as_slice(),
            b"gamma".as_slice(),
        ] {
            handle.write_bytes(part.to_vec()).await.expect("write");
        }
        handle.finish_wait_inner().await.expect("finish");
        let mut peer = lb.server.accept_uni().await.expect("accept uni");
        let (got, outcome) = read_peer_to_end(&mut peer).await;
        assert_eq!(got, b"alpha-beta-gamma");
        assert_eq!(outcome, Ok(()));
        wait_until("reservations released", || queued_send_bytes(&b) == (0, 0)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reset_after_a_completed_finish_is_a_no_op() {
        let lb = loopback_pair().await;
        let b = send_budget(5000, 1 << 20);
        let handle = open_uni_handle(&lb, &b).await;
        handle.write_bytes(b"done".to_vec()).await.expect("write");
        handle.finish_wait_inner().await.expect("finish");
        handle.reset(9).expect("late reset");
        let mut peer = lb.server.accept_uni().await.expect("accept uni");
        let (got, outcome) = read_peer_to_end(&mut peer).await;
        assert_eq!(got, b"done");
        assert_eq!(
            outcome,
            Ok(()),
            "a reset after FIN must not turn into RESET"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_abort_keeps_the_first_code_and_wakes_a_parked_future() {
        let abort = SendAbort::new();
        assert_eq!(abort.code(), None);
        // Fired before anyone waits: the signal is not lost.
        abort.fire(3);
        abort.fire(4);
        assert_eq!(abort.code(), Some(3));
        assert_eq!(abort.fired().await, 3);

        let late = Arc::new(SendAbort::new());
        let firer = Arc::clone(&late);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            firer.fire(9);
        });
        let parked = abortable(&late, std::future::pending::<()>());
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), parked)
            .await
            .expect("a parked future must be aborted");
        assert_eq!(outcome, Err(9));
        assert_eq!(
            abortable(&late, async { 1 }).await,
            Err(9),
            "abort wins ties"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn enqueue_is_bounded_only_when_a_deadline_exists() {
        let (tx, mut rx) = mpsc::channel::<StreamCmd>(1);
        tx.try_send(StreamCmd::Finish).map_err(|_| ()).unwrap();
        let soon = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(50));
        let err = enqueue_before(&tx, StreamCmd::Finish, soon, None, None)
            .await
            .expect_err("full queue");
        assert!(err.reason.starts_with("E_BACKPRESSURE_TIMEOUT"));
        rx.recv().await;
        enqueue_before(&tx, StreamCmd::Finish, None, None, None)
            .await
            .expect("room again");
        drop(rx);
        let err = enqueue_before(&tx, StreamCmd::Finish, None, None, None)
            .await
            .expect_err("bridge gone");
        assert!(err.reason.starts_with("E_STREAM_RESET"));
    }

    /// A write that passed the fault check while the bridge was recording the
    /// peer's STOP_SENDING finds the queue closed: it must report that stop,
    /// with its code, not a codeless reset.
    #[tokio::test(flavor = "current_thread")]
    async fn a_closed_queue_reports_the_fault_that_ended_the_half() {
        let (tx, rx) = mpsc::channel::<StreamCmd>(1);
        drop(rx);
        let state = WriteState::new();
        state.record_fault(StreamFault::PeerStopped(41));
        let err = enqueue_before(&tx, StreamCmd::Finish, None, Some(&state), None)
            .await
            .expect_err("bridge gone");
        assert_eq!(
            err.reason,
            "E_STOP_SENDING: stream stopped by peer (code 41)"
        );
    }
}

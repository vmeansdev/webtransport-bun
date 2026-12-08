//! WebTransport client. Connects to a server and exposes session API.

use napi::bindgen_prelude::Uint8Array;
use napi::threadsafe_function::{ErrorStrategy, ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Env, JsFunction, JsObject, Result};
use napi_derive::napi;
use once_cell::sync::Lazy;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch, Mutex as TokioMutex, Notify};

/// Per-client-session atomic metrics.
#[derive(Default)]
pub struct ClientMetrics {
    pub datagrams_in: AtomicU64,
    pub datagrams_out: AtomicU64,
    pub streams_active: AtomicU64,
    /// Open bidi streams in either direction, checked against
    /// `limits.max_streams_per_session_bidi`.
    pub streams_bidi_active: AtomicU64,
    /// Open uni streams in either direction, checked against
    /// `limits.max_streams_per_session_uni`.
    pub streams_uni_active: AtomicU64,
    pub queued_bytes: AtomicU64,
    /// Streams whose slot came back only when the garbage collector finalised
    /// a stream the application never read to the end, stopped or destroyed.
    pub streams_abandoned: AtomicU64,
    /// Where this session's log events go; `None` without a log callback.
    pub(crate) log: Option<Arc<crate::client_log::ClientLog>>,
}

impl ClientMetrics {
    pub(crate) fn log(&self, event: crate::client_log::ClientLogEvent<'_>) {
        if let Some(log) = &self.log {
            log.emit(event);
        }
    }

    /// Count a stream slot released by garbage collection, and warn on the
    /// first one of the session, as the server does for its own.
    pub(crate) fn record_stream_abandoned(&self) {
        if self.streams_abandoned.fetch_add(1, Ordering::Relaxed) == 0 {
            self.log(crate::client_log::ClientLogEvent::StreamAbandoned);
        }
    }

    /// Counts a new stream against the session caps, or refuses it. Opens and
    /// accepts run on separate tasks, so the check and the increment are one
    /// compare-and-swap: two racing streams can never both take the last slot.
    pub(crate) fn try_admit_stream(&self, bidi: bool, cap: u64) -> bool {
        let counter = if bidi {
            &self.streams_bidi_active
        } else {
            &self.streams_uni_active
        };
        let admitted = counter
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < cap).then_some(n + 1)
            })
            .is_ok();
        if admitted {
            self.streams_active.fetch_add(1, Ordering::Relaxed);
        }
        admitted
    }
}

use crate::client_pool::{self, PoolKey, PoolReleaseGuard};
use crate::client_stream::{
    spawn_uni_send_bridge_on, ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle,
    StreamBudget,
};
use crate::error::{
    connection_error_message, from_upstream_error as wt_from_upstream_error,
    is_session_end_message, stream_opening_error_message, WtResult,
};
use crate::server_metrics::ServerMetrics;
use crate::session_registry::SessionMetrics;
use crate::CLIENT_RUNTIME;

static CLIENT_SESSION_ID_COUNTER: AtomicU64 = AtomicU64::new(0);
static CLIENT_SESSION_ID_SEED: Lazy<u64> = Lazy::new(|| {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .hash(&mut h);
    std::process::id().hash(&mut h);
    // Mix in a client-specific discriminator so client and server seeds differ
    "client".hash(&mut h);
    h.finish()
});
static CLIENT_HANDLE_REGISTRY: Lazy<Mutex<HashMap<String, ClientSessionHandle>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static CLIENT_POOL: Lazy<std::sync::Arc<client_pool::ClientPoolManager>> =
    Lazy::new(|| std::sync::Arc::new(client_pool::ClientPoolManager::new()));

struct RegistryMutation<T> {
    value: T,
    poison_recovered: bool,
}

fn remove_registry_entry(
    registry: &Mutex<HashMap<String, ClientSessionHandle>>,
    handle_id: &str,
) -> RegistryMutation<Option<ClientSessionHandle>> {
    match registry.lock() {
        Ok(mut guard) => RegistryMutation {
            value: guard.remove(handle_id),
            poison_recovered: false,
        },
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            RegistryMutation {
                value: guard.remove(handle_id),
                poison_recovered: true,
            }
        }
    }
}

fn insert_registry_entry(
    registry: &Mutex<HashMap<String, ClientSessionHandle>>,
    handle: ClientSessionHandle,
) -> RegistryMutation<()> {
    match registry.lock() {
        Ok(mut guard) => {
            guard.insert(handle.id.clone(), handle);
            RegistryMutation {
                value: (),
                poison_recovered: false,
            }
        }
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            guard.insert(handle.id.clone(), handle);
            RegistryMutation {
                value: (),
                poison_recovered: true,
            }
        }
    }
}

fn report_client_registry_recovery(context: &str, handle_id: &str) {
    eprintln!(
        "webtransport-native: {} client handle registry mutex was poisoned; recovered entry mutation for {}",
        context, handle_id
    );
}

fn remove_client_registry_entry(handle_id: &str) -> RegistryMutation<Option<ClientSessionHandle>> {
    remove_registry_entry(&CLIENT_HANDLE_REGISTRY, handle_id)
}

fn finalize_client_terminal_state(
    handle_id: &str,
    closed_flag: &AtomicBool,
    lifecycle_notify: &Notify,
    close_code: Option<u32>,
    close_reason: Option<String>,
    on_closed: Option<&ThreadsafeFunction<ClientSessionClosed, ErrorStrategy::Fatal>>,
) {
    mark_client_closed_and_notify(closed_flag, lifecycle_notify);
    let removal = remove_client_registry_entry(handle_id);
    if removal.poison_recovered {
        report_client_registry_recovery("finalize", handle_id);
    }
    if let Some(tsfn) = on_closed {
        let status = tsfn.call(
            ClientSessionClosed {
                id: handle_id.to_string(),
                code: close_code,
                reason: close_reason,
            },
            ThreadsafeFunctionCallMode::NonBlocking,
        );
        crate::report_tsfn_status("on_closed", status);
    }
}

fn handle_connect_callback_status(success_id: Option<&str>, status: napi::Status) {
    crate::report_tsfn_status("connect", status);
    if status == napi::Status::Ok {
        return;
    }
    if let Some(handle_id) = success_id {
        let removal = remove_client_registry_entry(handle_id);
        if removal.poison_recovered {
            report_client_registry_recovery("connect callback cleanup", handle_id);
        }
        if let Some(handle) = removal.value {
            handle.initiate_close(
                0,
                format!("E_INTERNAL: connect callback delivery failed: {:?}", status),
            );
        }
    }
}

/// Turn a failed WebTransport connect into an error whose message carries the
/// stable code. Shared by the dedicated and the pooled connect paths.
pub(crate) fn map_connecting_error(
    err: wtransport::error::ConnectingError,
) -> Box<dyn std::error::Error + Send + Sync> {
    match err {
        // Certificate verification failed on either side (unknown issuer,
        // name mismatch, a server with no certificate for the requested SNI):
        // the handshake ended with a QUIC CRYPTO_ERROR.
        wtransport::error::ConnectingError::ConnectionError(conn_err)
            if conn_err.is_tls_handshake_failure() =>
        {
            std::io::Error::other(format!("E_TLS: TLS handshake failed: {conn_err}")).into()
        }
        wtransport::error::ConnectingError::SessionRejected => {
            std::io::Error::other("E_RATE_LIMITED: server rejected WebTransport session request")
                .into()
        }
        // A server at maxHandshakesInFlight answers CONNECTION_REFUSED. It is
        // the same transient admission signal as a maxSessions close, so it
        // gets the same code, which callers already retry with backoff.
        wtransport::error::ConnectingError::ConnectionError(
            wtransport::error::ConnectionError::ConnectionClosed(close),
        ) if close.is_connection_refused() => std::io::Error::other(
            "E_LIMIT_EXCEEDED: server refused the connection (admission limit; retry with backoff)",
        )
        .into(),
        other => other.into(),
    }
}

/// Result for connect callback to avoid napi::Result type confusion.
#[derive(Clone)]
enum ConnectResult {
    Ok(String),
    Err(String),
}

/// Client session closed event for JS callback.
#[derive(Clone, Debug)]
pub struct ClientSessionClosed {
    pub id: String,
    pub code: Option<u32>,
    pub reason: Option<String>,
}

/// Request to open a bidi stream. Response sent via oneshot.
type OpenBiReq = oneshot::Sender<std::result::Result<ClientBidiStreamHandle, String>>;
type OpenUniReq = oneshot::Sender<std::result::Result<ClientUniSendHandle, String>>;
type AcceptBiReq = oneshot::Sender<std::result::Result<ClientBidiStreamHandle, String>>;
type AcceptUniReq = oneshot::Sender<std::result::Result<ClientUniRecvHandle, String>>;

fn try_reserve_client_queued_bytes(metrics: &ClientMetrics, budget_bytes: u64, n: u64) -> bool {
    metrics
        .queued_bytes
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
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

use crate::datagram_batch::DATAGRAM_BATCH_MAX;

/// Queued-slot depth at or above which the forwarder copies instead of
/// retaining the transport buffer. Retention pins the datagram's GRO parent
/// (one recvmsg allocation shared by up to 64 segments), so a deep, slowly
/// drained queue could hold many parents alive; a shallow one cannot.
/// The guard BOUNDS that exposure, it does not close the payload-vs-backing
/// accounting gap (charging happens before send, so depth is an estimate).
const CLIENT_DATAGRAM_RETAIN_MAX_DEPTH: usize = 64;

/// `WEBTRANSPORT_CLIENT_DATAGRAM_RETAIN=0` restores copy-always delivery.
fn client_datagram_retain_enabled() -> bool {
    static RETAIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *RETAIN
        .get_or_init(|| std::env::var("WEBTRANSPORT_CLIENT_DATAGRAM_RETAIN").as_deref() != Ok("0"))
}

/// The server's transport-retention policy, applied at the client forwarder:
/// small payloads are copied out so a tiny datagram cannot pin an MTU/GRO
/// backing in the queue; large ones keep the refcounted transport buffer and
/// pay their one copy at the napi arraybuffer instead.
fn client_recv_payload(dgram: wtransport::datagram::Datagram, queue_depth: usize) -> bytes::Bytes {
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
/// before running its final drain anyway. With the forwarder's interruptible
/// enqueue, a live forwarder always exits well inside this; expiry therefore
/// means the task panicked or was killed by panic containment, and a dead
/// forwarder cannot charge. This is panic insurance, not the mechanism.
const FORWARDER_EXIT_WAIT: tokio::time::Duration = tokio::time::Duration::from_secs(1);

/// The client half of the datagram send path, detached from the handle so a
/// spawned future can own it. Resolved once per N-API call; a batch shares it
/// across its elements, and `closed` stays live because it is the handle's own
/// flag rather than a copy of it.
struct ClientDatagramSendState {
    tx: mpsc::Sender<Vec<u8>>,
    closed: Arc<AtomicBool>,
    client_metrics: Arc<ClientMetrics>,
    datagram_budget_bytes: u64,
    backpressure_timeout_ms: u64,
    max_datagram_size: usize,
}

impl ClientDatagramSendState {
    /// One datagram against an already-resolved state and deadline.
    ///
    /// The client fails fast on budget rather than parking on a governor — that
    /// asymmetry with the server is pre-existing and deliberate, and the batch
    /// path inherits each handle's per-datagram semantics element by element
    /// rather than inventing a third behavior.
    async fn send_one(&self, bytes: Vec<u8>, deadline: tokio::time::Instant) -> Result<()> {
        if self.closed.load(Ordering::Relaxed) {
            return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
        }
        if bytes.len() > self.max_datagram_size {
            return Err(napi::Error::from_reason("E_QUEUE_FULL"));
        }
        let sz = bytes.len() as u64;
        if !try_reserve_client_queued_bytes(&self.client_metrics, self.datagram_budget_bytes, sz) {
            return Err(napi::Error::from_reason("E_QUEUE_FULL"));
        }
        match tokio::time::timeout_at(deadline, self.tx.send(bytes)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_send_err)) => {
                self.client_metrics
                    .queued_bytes
                    .fetch_sub(sz, Ordering::Relaxed);
                crate::report_channel_failure("client datagram enqueue");
                Err(napi::Error::from_reason("E_SESSION_CLOSED"))
            }
            Err(_elapsed) => {
                self.client_metrics
                    .queued_bytes
                    .fetch_sub(sz, Ordering::Relaxed);
                self.client_metrics
                    .log(crate::client_log::ClientLogEvent::BackpressureTimeout(
                        crate::client_log::BackpressureOp::DatagramSend,
                    ));
                Err(napi::Error::from_reason("E_BACKPRESSURE_TIMEOUT"))
            }
        }
    }

    /// The non-parking twin of [`send_one`](Self::send_one).
    ///
    /// `None` means queued. A full channel is the one condition the parking
    /// path would have waited out, so it — and only it — reports
    /// `E_WOULD_BLOCK` for the caller to retry on the promise path.
    fn try_send_one(&self, bytes: &[u8]) -> Option<&'static str> {
        if self.closed.load(Ordering::Relaxed) {
            return Some("E_SESSION_CLOSED");
        }
        if bytes.len() > self.max_datagram_size {
            return Some("E_QUEUE_FULL");
        }
        let sz = bytes.len() as u64;
        if !try_reserve_client_queued_bytes(&self.client_metrics, self.datagram_budget_bytes, sz) {
            return Some("E_QUEUE_FULL");
        }
        match self.tx.try_send(bytes.to_vec()) {
            Ok(()) => None,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.client_metrics
                    .queued_bytes
                    .fetch_sub(sz, Ordering::Relaxed);
                Some(crate::session::WOULD_BLOCK)
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.client_metrics
                    .queued_bytes
                    .fetch_sub(sz, Ordering::Relaxed);
                crate::report_channel_failure("client datagram enqueue");
                Some("E_SESSION_CLOSED")
            }
        }
    }
}

/// Clamp a caller-supplied batch size into range. Out-of-range values are
/// corrected silently: a rejected async N-API call leaks its self-reference
/// under Bun, so user input must never become an `Err`.
fn clamp_client_batch_max(max: u32) -> usize {
    max.clamp(1, DATAGRAM_BATCH_MAX) as usize
}

/// Store the sticky close flag and wake every parked datagram reader and the
/// receive forwarder. The `Release` store is paired with the `Acquire` loads
/// in the read routine and the forwarder, so a waker that observes the flag
/// also observes everything that led to the close.
fn mark_client_closed_and_notify(closed: &AtomicBool, lifecycle_notify: &Notify) {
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
fn drain_and_refund_queued_datagrams(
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

async fn lock_drain_and_refund(
    rx: &TokioMutex<mpsc::Receiver<bytes::Bytes>>,
    metrics: &ClientMetrics,
) -> usize {
    let mut guard = rx.lock().await;
    drain_and_refund_queued_datagrams(&mut guard, metrics)
}

/// Outcome of waiting for the first datagram of a batch.
enum FirstDatagram {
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
async fn recv_first_datagram(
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
    rx: Arc<TokioMutex<mpsc::Receiver<bytes::Bytes>>>,
    metrics: Arc<ClientMetrics>,
    closed: Arc<AtomicBool>,
    lifecycle_notify: Arc<Notify>,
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

/// Client sessions this process closed, kept until their close has reached
/// the wire. The close goes out on the client runtime's thread, so a process
/// that exits straight after `close()` would kill it with the close still
/// queued and leave the session open on the server until its idle timeout.
/// [`flush_client_closes`] lets the JavaScript layer wait for it. Entries are
/// recorded synchronously inside `close()`, so a flush that runs right after it
/// always sees them; each one is retired by its own watcher, so the list never
/// keeps a connection (and its UDP socket) past [`CLOSE_IN_FLIGHT_LIMIT`].
static CLOSING_CONNECTIONS: Lazy<Mutex<Vec<ClosingConnection>>> =
    Lazy::new(|| Mutex::new(Vec::new()));

/// How long a closing connection is waited for at most. A pooled session's
/// close leaves its shared connection open, so its entry simply ages out.
const CLOSE_IN_FLIGHT_LIMIT: Duration = Duration::from_millis(3_500);

pub(crate) type ClientEndpoint = wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>;

/// What tells a closing session's close has been sent.
enum CloseWitness {
    /// The connect's own endpoint. It counts a connection until the
    /// connection has sent CONNECTION_CLOSE and drained (quinn's documented
    /// signal for "peers were told"), so none open means the close is out.
    Endpoint(Arc<ClientEndpoint>),
    /// A pooled connection other sessions share. Closing one session leaves
    /// it open, so only its end for another reason settles the entry early.
    Shared(wtransport::Connection),
}

struct ClosingConnection {
    since: std::time::Instant,
    witness: CloseWitness,
}

impl ClosingConnection {
    fn close_sent(&self) -> bool {
        match &self.witness {
            CloseWitness::Endpoint(endpoint) => endpoint.open_connections() == 0,
            CloseWitness::Shared(conn) => matches!(
                conn.quic_connection().close_reason(),
                Some(reason) if !matches!(reason, wtransport::quinn::ConnectionError::LocallyClosed)
            ),
        }
    }
}

fn pending_closes(entries: &mut Vec<ClosingConnection>) -> usize {
    entries.retain(|entry| entry.since.elapsed() < CLOSE_IN_FLIGHT_LIMIT && !entry.close_sent());
    entries.len()
}

fn prune_closing_connections() -> usize {
    let mut entries = CLOSING_CONNECTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    pending_closes(&mut entries)
}

/// Records a closing session and starts the watcher that retires it once the
/// close is out or [`CLOSE_IN_FLIGHT_LIMIT`] passes, whichever is first.
fn note_closing_connection(conn: &wtransport::Connection, endpoint: Option<&Arc<ClientEndpoint>>) {
    let since = std::time::Instant::now();
    let witness = match endpoint {
        Some(endpoint) => CloseWitness::Endpoint(Arc::clone(endpoint)),
        None => CloseWitness::Shared(conn.clone()),
    };
    let idle = match &witness {
        CloseWitness::Endpoint(endpoint) => Some(Arc::clone(endpoint)),
        CloseWitness::Shared(_) => None,
    };
    CLOSING_CONNECTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(ClosingConnection { since, witness });
    let deadline = tokio::time::Instant::from_std(since + CLOSE_IN_FLIGHT_LIMIT);
    CLIENT_RUNTIME.spawn(async move {
        match idle {
            Some(endpoint) => {
                let _ = tokio::time::timeout_at(deadline, endpoint.wait_idle()).await;
            }
            None => tokio::time::sleep_until(deadline).await,
        }
        prune_closing_connections();
    });
}

/// Polls `pending` until it reports zero or `timeout` passes; returns the
/// last count.
fn wait_until_drained(pending: impl Fn() -> usize, timeout: Duration) -> usize {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let n = pending();
        if n == 0 || std::time::Instant::now() >= deadline {
            return n;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Blocks the calling thread until every client session this process closed
/// has sent its CONNECTION_CLOSE, or `timeout_ms` passes. Returns how many had
/// not. Called from a process `exit` handler, where nothing can await.
#[napi]
pub fn flush_client_closes(timeout_ms: u32) -> u32 {
    let left = wait_until_drained(
        prune_closing_connections,
        Duration::from_millis(u64::from(timeout_ms)),
    );
    u32::try_from(left).unwrap_or(u32::MAX)
}

/// Signals that the receive forwarder's body has finished.
///
/// `spawn_quic_task_scoped` consumes the `JoinHandle` inside its watchdog, so
/// there is no handle to await and swapping in a bare `tokio::spawn` would
/// lose `PanicScope::Conn` containment. A guard held for the whole body fires
/// on normal exit *and* on panic unwind, which is what makes the terminal
/// task's wait panic-safe.
struct ForwarderDoneGuard(Option<oneshot::Sender<()>>);

impl ForwarderDoneGuard {
    fn new() -> (Self, oneshot::Receiver<()>) {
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
/// `next_datagram` yields wire payloads until the connection ends. Two
/// properties make close teardown bounded:
///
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
async fn run_client_datagram_forwarder<S, F>(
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
        let Some(bytes) = next_datagram().await else {
            break;
        };
        if closed.load(Ordering::Acquire) {
            break;
        }
        let sz = bytes.len() as u64;
        if !try_reserve_client_queued_bytes(&metrics, budget_bytes, sz) {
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
async fn settle_client_receive_accounting_after_close(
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

fn parse_client_limits(opts_json: &str) -> std::result::Result<crate::limits::Limits, String> {
    let parsed: serde_json::Value = serde_json::from_str(opts_json)
        .map_err(|e| format!("E_INTERNAL: invalid client options JSON: {}", e))?;
    if let Some(limits) = parsed.get("limits") {
        let s = serde_json::to_string(limits)
            .map_err(|e| format!("E_INTERNAL: invalid limits payload: {}", e))?;
        crate::limits::Limits::from_json(&s)
    } else {
        Ok(crate::limits::Limits::default())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CongestionControlMode {
    Default,
    Throughput,
    LowLatency,
}

pub(crate) fn parse_congestion_control(
    opts: &serde_json::Value,
) -> std::result::Result<CongestionControlMode, String> {
    match opts
        .get("congestionControl")
        .and_then(|v| v.as_str())
        .unwrap_or("default")
    {
        "default" => Ok(CongestionControlMode::Default),
        "throughput" => Ok(CongestionControlMode::Throughput),
        "low-latency" => Ok(CongestionControlMode::LowLatency),
        other => Err(format!(
            "E_INTERNAL: congestionControl must be \"default\", \"throughput\", or \"low-latency\", got \"{}\"",
            other
        )),
    }
}

/// Hard cap on the advertised QPACK dynamic-table capacity, mirroring the
/// fork's `MAX_QPACK_TABLE_CAPACITY` (64 KiB). We clamp here too so a bogus
/// option never reaches the builder.
pub(crate) const MAX_QPACK_TABLE_CAPACITY: u64 = 65_536;

/// Capacity the `enableDynamicQpack` boolean preset expands to. Deliberately
/// diverges from the wasm backend's blocked-streams default: native never
/// advertises blocked_streams > 0 (the fork hardcodes it to 0), so the preset
/// is capacity-only.
pub(crate) const QPACK_DYNAMIC_PRESET_CAPACITY: u64 = 4096;

/// Resolve the QPACK dynamic-table capacity to advertise from server/client
/// options. `qpackMaxTableCapacity` (a number) wins when present — including an
/// explicit `0` to force static-only — otherwise the `enableDynamicQpack`
/// boolean expands to the preset. Absent both, the result is `0` (static-only,
/// unchanged wire behavior). The value is clamped to
/// [`MAX_QPACK_TABLE_CAPACITY`]. `qpackBlockedStreams` is intentionally not a
/// settable option: the fork always advertises zero.
///
/// A `qpackMaxTableCapacity` that is present but not a non-negative integer is
/// an error rather than an absent value. The facade already rejects one, so
/// reaching here means an internal caller bypassed it, and falling through to
/// the preset would answer a malformed request with a dynamic table nobody
/// asked for.
pub(crate) fn parse_qpack_max_table_capacity(
    opts: &serde_json::Value,
) -> std::result::Result<u64, String> {
    match opts.get("qpackMaxTableCapacity") {
        Some(serde_json::Value::Null) | None => {}
        Some(value) => {
            let n = value.as_u64().ok_or_else(|| {
                "E_INVALID_ARGUMENT: qpackMaxTableCapacity must be a non-negative integer"
                    .to_string()
            })?;
            return Ok(n.min(MAX_QPACK_TABLE_CAPACITY));
        }
    }

    if opts
        .get("enableDynamicQpack")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return Ok(QPACK_DYNAMIC_PRESET_CAPACITY);
    }

    Ok(0)
}

/// Default client idle timeout. quinn's default is `None` (never), which leaves
/// a client on a dead path (NAT rebind, network drop, server power loss) hung
/// forever with `closed` never resolving. A bounded default guarantees liveness.
pub const DEFAULT_CLIENT_IDLE_TIMEOUT_MS: u64 = 30_000;

pub(crate) fn apply_congestion_controller(
    config: &mut wtransport::config::QuicTransportConfig,
    mode: CongestionControlMode,
) {
    let factory: Arc<dyn wtransport::quinn::congestion::ControllerFactory + Send + Sync + 'static> =
        match mode {
            CongestionControlMode::Default => {
                Arc::new(wtransport::quinn::congestion::CubicConfig::default())
            }
            CongestionControlMode::Throughput => {
                Arc::new(wtransport::quinn::congestion::BbrConfig::default())
            }
            CongestionControlMode::LowLatency => {
                Arc::new(wtransport::quinn::congestion::NewRenoConfig::default())
            }
        };
    config.congestion_controller_factory(factory);
}

/// Keep-alive interval that actually reaches quinn: clamped to idle/2, and 0
/// when there is no idle timeout (keep-alive is only configured under one).
pub(crate) fn effective_keep_alive_ms(idle_timeout_ms: u64, keep_alive_interval_ms: u64) -> u64 {
    if idle_timeout_ms == 0 {
        0
    } else {
        keep_alive_interval_ms.min(idle_timeout_ms / 2)
    }
}

fn build_quic_transport_config(
    mode: CongestionControlMode,
    idle_timeout_ms: u64,
    keep_alive_interval_ms: u64,
    limits: &crate::limits::Limits,
) -> wtransport::config::QuicTransportConfig {
    let mut config = wtransport::config::QuicTransportConfig::default();
    let memory_policy = crate::transport_memory::TransportMemoryPolicy::from_limits(limits)
        .with_h1b_datagram_buffers(limits);
    // Same alignment as the server: the peer may open at most the configured
    // caps, plus 16 streams of headroom for H3 control/QPACK streams.
    let clamp_varint = |n: u64| {
        wtransport::quinn::VarInt::from_u64(n.min(wtransport::quinn::VarInt::MAX.into_inner()))
            .unwrap_or(wtransport::quinn::VarInt::MAX)
    };
    config.max_concurrent_bidi_streams(clamp_varint(crate::limits::quinn_stream_cap(
        limits.max_streams_per_session_bidi,
    )));
    config.max_concurrent_uni_streams(clamp_varint(crate::limits::quinn_stream_cap(
        limits.max_streams_per_session_uni,
    )));
    memory_policy.apply_flow_control(&mut config);
    memory_policy.apply_datagram_buffers(&mut config);
    apply_congestion_controller(&mut config, mode);

    // Liveness: bound how long a silent (possibly dead) connection lingers, and
    // send keep-alive pings so a live-but-quiet connection is not idle-killed.
    // `idle_timeout_ms == 0` opts out (unbounded), matching quinn's raw default.
    if idle_timeout_ms > 0 {
        match wtransport::quinn::IdleTimeout::try_from(std::time::Duration::from_millis(
            idle_timeout_ms,
        )) {
            Ok(timeout) => {
                config.max_idle_timeout(Some(timeout));
            }
            // Out of range: fall back to no idle timeout rather than panicking.
            Err(_) => {
                config.max_idle_timeout(None);
            }
        }
        // Keep-alive must stay strictly below the idle timeout, or a quiet but
        // live connection gets idle-killed before a ping can refresh it. Clamp
        // to at most idle/2 (tolerates one lost ping) regardless of the caller's
        // value; 0 (after clamping) disables keep-alive, still bounded by idle.
        let keep_alive_ms = effective_keep_alive_ms(idle_timeout_ms, keep_alive_interval_ms);
        if keep_alive_ms > 0 {
            config.keep_alive_interval(Some(std::time::Duration::from_millis(keep_alive_ms)));
        }
    }
    config
}

#[cfg(test)]
pub(crate) fn congestion_controller_label(mode: CongestionControlMode) -> &'static str {
    match mode {
        CongestionControlMode::Default => "cubic",
        CongestionControlMode::Throughput => "bbr",
        CongestionControlMode::LowLatency => "new_reno",
    }
}

/// Build a fresh rustls client TLS config from trust inputs. For 0-RTT
/// connects, do NOT call this per connect — resumption requires one shared
/// config per identity (see `zero_rtt::shared_tls_for_identity`).
pub(crate) fn build_client_tls_parts(
    insecure_skip_verify: bool,
    ca_pem: Option<&str>,
    pinned_hashes: &[[u8; 32]],
) -> std::result::Result<rustls::ClientConfig, String> {
    if insecure_skip_verify {
        build_client_tls_config(Arc::new(rustls::RootCertStore::empty()), true, &[])
    } else if ca_pem.is_some() || !pinned_hashes.is_empty() {
        let root_store = build_root_cert_store(ca_pem)?;
        build_client_tls_config(root_store, false, pinned_hashes)
    } else {
        let root_store = build_root_cert_store(None)?;
        build_client_tls_config(root_store, false, &[])
    }
}

#[allow(clippy::too_many_arguments)]
fn build_wtransport_client_config(
    insecure_skip_verify: bool,
    ca_pem: Option<&str>,
    pinned_hashes: &[[u8; 32]],
    congestion_control: CongestionControlMode,
    idle_timeout_ms: u64,
    keep_alive_interval_ms: u64,
    qpack_max_table_capacity: u64,
    limits: &crate::limits::Limits,
    destination: Option<std::net::IpAddr>,
) -> std::result::Result<wtransport::ClientConfig, Box<dyn std::error::Error + Send + Sync>> {
    let transport_config = build_quic_transport_config(
        congestion_control,
        idle_timeout_ms,
        keep_alive_interval_ms,
        limits,
    );

    let tls_config = build_client_tls_parts(insecure_skip_verify, ca_pem, pinned_hashes)
        .map_err(std::io::Error::other)?;
    Ok(wtransport::ClientConfig::builder()
        .with_bind_config(client_bind_config(destination))
        .with_custom_tls_and_transport(tls_config, transport_config)
        .qpack_max_table_capacity(qpack_max_table_capacity)
        .build())
}

/// Insecure client config for Rust loopback coverage tests only.
#[cfg(test)]
pub(crate) fn insecure_loopback_client_config(
) -> std::result::Result<wtransport::ClientConfig, Box<dyn std::error::Error + Send + Sync>> {
    build_wtransport_client_config(
        true,
        None,
        &[],
        CongestionControlMode::Default,
        60_000,
        10_000,
        0,
        &crate::limits::Limits::default(),
        Some("127.0.0.1".parse().expect("loopback")),
    )
}

/// `min(configured, path)`; the configured cap alone while the path maximum is
/// unknown (or datagrams are unsupported by the peer).
fn effective_max_datagram_size(configured: usize, path: Option<usize>) -> u32 {
    let effective = path.map_or(configured, |p| p.min(configured));
    u32::try_from(effective).unwrap_or(u32::MAX)
}

/// A session's connection and the endpoint it was dialled from (none for a
/// pooled connection). Released when the session ends rather than when
/// JavaScript drops the handle, so a closed session hands its UDP socket back
/// without waiting for a garbage collection.
#[derive(Default)]
struct SessionTransport(
    std::sync::Mutex<Option<(wtransport::Connection, Option<Arc<ClientEndpoint>>)>>,
);

impl SessionTransport {
    fn new(conn: wtransport::Connection, endpoint: Option<Arc<ClientEndpoint>>) -> Self {
        Self(std::sync::Mutex::new(Some((conn, endpoint))))
    }

    fn get(&self) -> Option<(wtransport::Connection, Option<Arc<ClientEndpoint>>)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn conn(&self) -> Option<wtransport::Connection> {
        self.get().map(|(conn, _)| conn)
    }

    fn release(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

/// `next`, or `None` once `ended` turns true (or its sender is gone).
async fn until_ended<T>(
    ended: &mut watch::Receiver<bool>,
    next: impl std::future::Future<Output = Option<T>>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = ended.wait_for(|ended| *ended) => None,
        item = next => item,
    }
}

#[napi]
#[derive(Clone)]
pub struct ClientSessionHandle {
    id: String,
    peer_ip: String,
    peer_port: u32,
    dgram_send_tx: Option<mpsc::Sender<Vec<u8>>>,
    dgram_recv_rx: Arc<TokioMutex<mpsc::Receiver<bytes::Bytes>>>,
    datagram_budget_bytes: u64,
    backpressure_timeout_ms: u64,
    max_datagram_size: usize,
    stream_open_bi_tx: Option<mpsc::Sender<OpenBiReq>>,
    stream_open_uni_tx: Option<mpsc::Sender<OpenUniReq>>,
    stream_accept_bi_tx: Option<mpsc::Sender<AcceptBiReq>>,
    stream_accept_uni_tx: Option<mpsc::Sender<AcceptUniReq>>,
    close_tx: Option<Arc<watch::Sender<(u32, String)>>>,
    client_metrics: Arc<ClientMetrics>,
    closed: Arc<AtomicBool>,
    /// Fired once, on either close origin, right after the sticky `closed`
    /// store. Dedicated to datagram lifecycle: a shared capacity notify would
    /// wake parked readers proportionally to send rate on the exact hot path
    /// batching exists to relieve.
    datagram_lifecycle_notify: Arc<Notify>,
    /// The connection, for wire-level stats, drain and close; empty for
    /// detached/test handles and once the session has ended.
    transport: Arc<SessionTransport>,
    /// 0-RTT status for this connect (None when enable0Rtt was off).
    zero_rtt: Option<crate::zero_rtt::ZeroRttHandleState>,
}

#[napi]
impl ClientSessionHandle {
    #[napi(getter)]
    pub fn id(&self) -> String {
        self.id.clone()
    }

    #[napi(getter)]
    pub fn peer_ip(&self) -> String {
        self.peer_ip.clone()
    }

    #[napi(getter)]
    pub fn peer_port(&self) -> u32 {
        self.peer_port
    }

    /// Whether this connect offered early data (a 0-RTT-capable resumption
    /// ticket was consumed for it). False when enable0Rtt was off or there
    /// was nothing to resume.
    #[napi(getter, js_name = "has0Rtt")]
    pub fn has_0rtt(&self) -> bool {
        self.zero_rtt.as_ref().is_some_and(|z| z.has_0rtt)
    }

    /// Whether the server accepted this connect's early data. False until the
    /// handshake completes; stays false when early data was refused (the
    /// session then completed over a normal 1-RTT recovery).
    #[napi(getter, js_name = "accepted0Rtt")]
    pub fn accepted_0rtt(&self) -> bool {
        self.zero_rtt
            .as_ref()
            .is_some_and(|z| z.has_0rtt && z.accepted.get().copied() == Some(true))
    }

    /// Whether the TLS handshake has completed. Always true for non-0-RTT
    /// connects (connect resolves post-handshake); for 0-RTT connects this
    /// flips once full cryptographic guarantees are in place.
    #[napi(getter, js_name = "handshakeConfirmed")]
    pub fn handshake_confirmed(&self) -> bool {
        match self.zero_rtt.as_ref() {
            Some(z) => z.accepted.get().is_some(),
            None => true,
        }
    }

    /// Real QUIC transport stats (rtt, wire bytes, packet counts).
    #[napi]
    pub fn connection_stats(&self) -> WtResult<Option<crate::metrics::QuicConnectionStats>> {
        if self.closed.load(Ordering::Relaxed) {
            return Ok(None);
        }
        Ok(self
            .transport
            .conn()
            .as_ref()
            .map(crate::metrics::quic_stats_from_conn))
    }

    /// The largest datagram payload this session will send: the configured
    /// `limits.maxDatagramSize`, lowered to the path's current maximum once
    /// QUIC knows it. What the W3C facade reports as `maxDatagramSize`.
    #[napi]
    pub fn max_datagram_size(&self) -> u32 {
        let path = self.transport.conn().and_then(|c| c.max_datagram_size());
        effective_max_datagram_size(self.max_datagram_size, path)
    }

    /// Current max datagram payload size for the path (MTU-derived), if known.
    #[napi]
    pub fn path_max_datagram_size(&self) -> WtResult<Option<u32>> {
        Ok(self
            .transport
            .conn()
            .and_then(|c| c.max_datagram_size())
            .map(|n| n as u32))
    }

    /// Never rejects: rejected async napi calls leak a strong self-ref on
    /// this SESSION handle under Bun, so errors resolve as their code
    /// string (null on success) and the TS layer throws.
    #[napi]
    pub async fn send_datagram(&self, data: napi::bindgen_prelude::Buffer) -> Option<String> {
        match self.send_datagram_inner(data).await {
            Ok(()) => None,
            Err(error) => Some(error.reason.clone()),
        }
    }

    /// Send one datagram without creating an N-API promise.
    ///
    /// The client twin of `SessionHandle::trySendDatagram`, and for the same
    /// reason: every async N-API method is backed by a ThreadsafeFunction, and
    /// a live TSFN is a reference on the *host* event loop, released outside
    /// anything this addon can observe. A send that does not have to wait needs
    /// no promise at all.
    ///
    /// Returns `null` when the datagram was queued, `"E_WOULD_BLOCK"` when the
    /// caller must retry on {@link ClientSessionHandle::send_datagram} — the
    /// only path allowed to wait — or an error code. Never throws.
    ///
    /// This is `send_datagram_inner` with the one await removed. The single
    /// place that path can block is handing the payload to the send channel, so
    /// that becomes `try_send` and a full channel is the whole of
    /// `E_WOULD_BLOCK`; every other outcome keeps the parking path's code,
    /// including the client's deliberate fail-fast on byte budget.
    #[napi(js_name = "trySendDatagram")]
    pub fn try_send_datagram(&self, data: napi::bindgen_prelude::Buffer) -> Option<String> {
        let Some(state) = self.datagram_send_state() else {
            return Some("E_SESSION_CLOSED".to_string());
        };
        state.try_send_one(data.as_ref()).map(str::to_string)
    }

    async fn send_datagram_inner(&self, data: napi::bindgen_prelude::Buffer) -> Result<()> {
        let Some(state) = self.datagram_send_state() else {
            return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
        };
        let deadline = tokio::time::Instant::now()
            + tokio::time::Duration::from_millis(state.backpressure_timeout_ms);
        state.send_one(data.to_vec(), deadline).await
    }

    /// Send up to 256 datagrams across one N-API crossing.
    ///
    /// Resolves `{sent, code?}` and never rejects: `sent = k` means elements
    /// `0..k` went out in order, `code` is why element `k` failed, and elements
    /// after `k` were not attempted. More than 256 elements resolves
    /// `{sent: <=256, code: "E_BATCH_TOO_LARGE"}` rather than silently dropping
    /// the tail.
    ///
    /// Unlike `send_datagram` this is a synchronous function returning a
    /// promise, not an `async fn`: every payload must be copied out of the
    /// caller's arrays *before* the future is spawned, so a caller may reuse
    /// them the moment the call returns. The backpressure deadline is computed
    /// once here and shared by all elements — one call, one call's worth of
    /// patience — while the byte reservation stays strictly per element.
    ///
    /// `elapsedMs` carries that guarantee across the crossing cap: an array
    /// longer than 256 becomes several of these calls, and the deadline is what
    /// remains of the budget rather than a fresh one per crossing.
    #[napi(ts_return_type = "Promise<DatagramBatchResult>")]
    pub fn send_datagram_batch(
        &self,
        env: Env,
        data: Vec<Uint8Array>,
        elapsed_ms: Option<u32>,
    ) -> Result<JsObject> {
        let prepared = crate::datagram_batch::prepare_batch(&data);
        let state = self.datagram_send_state();
        let elapsed = u64::from(elapsed_ms.unwrap_or(0));
        env.spawn_future(async move {
            let Some(state) = state else {
                return Ok(crate::datagram_batch::DatagramBatchResult::new(
                    0,
                    Some("E_SESSION_CLOSED".to_string()),
                ));
            };
            let deadline = tokio::time::Instant::now()
                + tokio::time::Duration::from_millis(
                    state.backpressure_timeout_ms.saturating_sub(elapsed),
                );
            Ok(crate::datagram_batch::send_prepared(prepared, |bytes| {
                let state = &state;
                async move {
                    state
                        .send_one(bytes, deadline)
                        .await
                        .map_err(|err| err.reason.clone())
                }
            })
            .await)
        })
    }

    /// Everything one datagram send needs from the handle, owned so a spawned
    /// future can hold it. `None` once the session is closed or detached.
    fn datagram_send_state(&self) -> Option<ClientDatagramSendState> {
        if self.closed.load(Ordering::Relaxed) {
            return None;
        }
        Some(ClientDatagramSendState {
            tx: self.dgram_send_tx.clone()?,
            closed: Arc::clone(&self.closed),
            client_metrics: Arc::clone(&self.client_metrics),
            datagram_budget_bytes: self.datagram_budget_bytes,
            backpressure_timeout_ms: self.backpressure_timeout_ms,
            max_datagram_size: self.max_datagram_size,
        })
    }

    /// Read one datagram, or `null` on EOF or close.
    ///
    /// Spawned rather than written as `async fn(&self)` for two reasons: a
    /// parked read must not hold an exclusive napi borrow of the handle (Bun
    /// rejects concurrent `async fn &self` calls, so a concurrent `close()`
    /// could not reach the direct wake path), and a rejected async napi method
    /// leaks its self-reference under Bun, so no data, EOF, or closure may
    /// become an `Err`.
    #[napi(ts_return_type = "Promise<Uint8Array | null>")]
    pub fn read_datagram(&self, env: Env) -> Result<JsObject> {
        let state = self.datagram_read_state();
        env.spawn_future(async move {
            CLIENT_RUNTIME
                .spawn(async move {
                    Ok(state
                        .read_one()
                        .await
                        .map(crate::payload_buffer::PayloadBuffer::from))
                })
                .await
                .map_err(wt_from_upstream_error)?
        })
    }

    /// Read up to `max` datagrams with a single delivery call.
    ///
    /// Blocks for the first datagram, then takes whatever else is already
    /// queued, which amortizes the N-API round trip across the batch. `max` is
    /// clamped into 1..=256 silently, and a closed session or a closed queue
    /// resolves `null` — never a rejection and never an empty array.
    #[napi(ts_return_type = "Promise<Uint8Array[] | null>")]
    pub fn read_datagram_batch(&self, env: Env, max: u32) -> Result<JsObject> {
        let state = self.datagram_read_state();
        env.spawn_future(async move {
            CLIENT_RUNTIME
                .spawn(async move {
                    Ok(state.read_batch(max).await.map(|batch| {
                        batch
                            .into_iter()
                            .map(crate::payload_buffer::PayloadBuffer::from)
                            .collect::<Vec<_>>()
                    }))
                })
                .await
                .map_err(wt_from_upstream_error)?
        })
    }

    #[napi]
    pub fn close(&self, code: Option<u32>, reason: Option<String>) -> WtResult<()> {
        self.initiate_close(code.unwrap_or(0), reason.unwrap_or_default());
        Ok(())
    }

    /// Tell the peer this session is going away soon, without ending it.
    ///
    /// Sends a `WT_DRAIN_SESSION` capsule; the session stays fully usable.
    #[napi]
    pub fn drain(&self) -> WtResult<()> {
        if let Some(conn) = self.transport.conn() {
            conn.drain_session();
        }
        Ok(())
    }

    /// Resolves once the peer says this session is going away.
    ///
    /// Settles on a received `WT_DRAIN_SESSION` or `GOAWAY`, and immediately if
    /// one already arrived. The session stays usable: this is a warning, not an
    /// ending. Spawned rather than written as `async fn(&self)` so a wait that
    /// may never settle does not hold an exclusive napi borrow of the handle and
    /// block every other call on it.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn wait_draining(&self, env: Env) -> Result<JsObject> {
        let conn = self.transport.conn();
        env.spawn_future(async move {
            let Some(conn) = conn else { return Ok(()) };
            CLIENT_RUNTIME
                .spawn(async move { conn.draining().await })
                .await
                .map_err(wt_from_upstream_error)?;
            Ok(())
        })
    }

    #[napi]
    pub fn metrics_snapshot(&self) -> WtResult<crate::metrics::SessionMetricsSnapshot> {
        Ok(crate::metrics::SessionMetricsSnapshot {
            datagrams_in: self.client_metrics.datagrams_in.load(Ordering::Relaxed) as f64,
            datagrams_out: self.client_metrics.datagrams_out.load(Ordering::Relaxed) as f64,
            streams_active: self.client_metrics.streams_active.load(Ordering::Relaxed) as u32,
            queued_bytes: self.client_metrics.queued_bytes.load(Ordering::Relaxed) as f64,
            streams_abandoned: Some(
                self.client_metrics
                    .streams_abandoned
                    .load(Ordering::Relaxed) as f64,
            ),
        })
    }

    /// Never rejects (see send_datagram): resolves the handle, or the error
    /// code string.
    #[napi]
    pub async fn create_bidi_stream(
        &self,
    ) -> napi::bindgen_prelude::Either<ClientBidiStreamHandle, String> {
        use napi::bindgen_prelude::Either;
        match self.create_bidi_stream_inner().await {
            Ok(handle) => Either::A(handle),
            Err(error) => Either::B(error.reason.clone()),
        }
    }

    async fn create_bidi_stream_inner(&self) -> Result<ClientBidiStreamHandle> {
        let Some(ref tx) = self.stream_open_bi_tx else {
            return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
        };
        let (resp_tx, resp_rx) = oneshot::channel();
        tx.send(resp_tx)
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?;
        let handle = resp_rx
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?
            .map_err(wt_from_upstream_error)?;
        handle.mark_delivered();
        Ok(handle)
    }

    /// Never rejects (see send_datagram): resolves the handle, or the error
    /// code string.
    #[napi]
    pub async fn create_uni_stream(
        &self,
    ) -> napi::bindgen_prelude::Either<ClientUniSendHandle, String> {
        use napi::bindgen_prelude::Either;
        match self.create_uni_stream_inner().await {
            Ok(handle) => Either::A(handle),
            Err(error) => Either::B(error.reason.clone()),
        }
    }

    async fn create_uni_stream_inner(&self) -> Result<ClientUniSendHandle> {
        let Some(ref tx) = self.stream_open_uni_tx else {
            return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
        };
        let (resp_tx, resp_rx) = oneshot::channel();
        tx.send(resp_tx)
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?;
        let handle = resp_rx
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?
            .map_err(wt_from_upstream_error)?;
        handle.mark_delivered();
        Ok(handle)
    }

    #[napi]
    pub async fn accept_bidi_stream(&self) -> Result<Option<ClientBidiStreamHandle>> {
        let Some(ref tx) = self.stream_accept_bi_tx else {
            return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
        };
        let (resp_tx, resp_rx) = oneshot::channel();
        tx.send(resp_tx)
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?;
        match resp_rx
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?
        {
            Ok(h) => {
                h.mark_delivered();
                Ok(Some(h))
            }
            // A session end is not a failure of the accept: resolving with
            // null ends the iterator, and a rejected async call leaks its
            // self-reference under Bun.
            Err(e) if is_session_end_message(&e) => Ok(None),
            Err(e) => Err(wt_from_upstream_error(e)),
        }
    }

    #[napi]
    pub async fn accept_uni_stream(&self) -> Result<Option<ClientUniRecvHandle>> {
        let Some(ref tx) = self.stream_accept_uni_tx else {
            return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
        };
        let (resp_tx, resp_rx) = oneshot::channel();
        tx.send(resp_tx)
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?;
        match resp_rx
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?
        {
            Ok(h) => {
                h.mark_delivered();
                Ok(Some(h))
            }
            // A session end is not a failure of the accept: resolving with
            // null ends the iterator, and a rejected async call leaks its
            // self-reference under Bun.
            Err(e) if is_session_end_message(&e) => Ok(None),
            Err(e) => Err(wt_from_upstream_error(e)),
        }
    }
}

impl ClientSessionHandle {
    /// Clone everything a read needs out of the handle, so the wait itself
    /// borrows nothing from it.
    pub(crate) fn datagram_read_state(&self) -> ClientDatagramReadState {
        ClientDatagramReadState {
            rx: Arc::clone(&self.dgram_recv_rx),
            metrics: Arc::clone(&self.client_metrics),
            closed: Arc::clone(&self.closed),
            lifecycle_notify: Arc::clone(&self.datagram_lifecycle_notify),
        }
    }

    /// Synchronous by necessity — it is called from napi entrypoints and from
    /// callback-failure cleanup, neither of which can await. It therefore only
    /// stores the flag and wakes; the byte drain belongs to the reader and to
    /// the terminal task, which can.
    fn initiate_close(&self, code: u32, reason: String) {
        mark_client_closed_and_notify(&self.closed, &self.datagram_lifecycle_notify);
        if let Some(ref tx) = self.close_tx {
            if tx.send((code, reason.clone())).is_err() {
                crate::report_channel_closed("client close signal");
            }
        }
        if let Some((conn, endpoint)) = self.transport.get() {
            note_closing_connection(&conn, endpoint.as_ref());
            conn.close_session(code, &reason);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_session_task(
        id: String,
        peer_ip: String,
        peer_port: u32,
        conn: wtransport::Connection,
        endpoint: Option<Arc<ClientEndpoint>>,
        _release_guard: Option<PoolReleaseGuard>,
        on_closed: Option<ThreadsafeFunction<ClientSessionClosed, ErrorStrategy::Fatal>>,
        backpressure_timeout_ms: u64,
        limits: crate::limits::Limits,
        zero_rtt: Option<crate::zero_rtt::ZeroRttHandleState>,
        log_channel: Option<crate::client_log::ClientLogChannel>,
    ) -> Self {
        let (dgram_send_tx, mut dgram_send_rx) = mpsc::channel::<Vec<u8>>(256);
        let (dgram_recv_tx, dgram_recv_rx) =
            mpsc::channel::<bytes::Bytes>(CLIENT_DATAGRAM_RECV_CAPACITY);
        let dgram_recv_rx = Arc::new(TokioMutex::new(dgram_recv_rx));
        let (open_bi_tx, mut open_bi_rx) = mpsc::channel::<OpenBiReq>(8);
        let (open_uni_tx, mut open_uni_rx) = mpsc::channel::<OpenUniReq>(8);
        let (accept_bi_tx, accept_bi_rx) = mpsc::channel::<AcceptBiReq>(8);
        let (accept_uni_tx, accept_uni_rx) = mpsc::channel::<AcceptUniReq>(8);
        let (close_tx, mut close_rx) = watch::channel((0u32, String::new()));
        let log = log_channel
            .as_ref()
            .map(|chan| chan.for_session(&id, &peer_ip, peer_port));
        let cm = Arc::new(ClientMetrics {
            log: log.clone(),
            ..ClientMetrics::default()
        });
        let closed_flag = Arc::new(AtomicBool::new(false));
        let lifecycle_notify = Arc::new(Notify::new());

        let budget_metrics = Arc::new(ServerMetrics::default());
        let session_metrics = Arc::new(SessionMetrics::default());
        let max_global = limits.max_queued_bytes_global;
        let max_session = limits.max_queued_bytes_per_session;
        let max_stream = limits.max_queued_bytes_per_stream;
        let max_streams_bidi = limits.max_streams_per_session_bidi;
        let max_streams_uni = limits.max_streams_per_session_uni;
        let datagram_budget_bytes = std::cmp::min(max_global, max_session);
        let transport = Arc::new(SessionTransport::new(conn.clone(), endpoint));
        // Ends the request loops below with the session. They otherwise wait
        // on senders the JavaScript handle owns, keeping their connection
        // clones (and so the UDP socket) until it is garbage collected.
        let (ended_tx, ended_rx) = watch::channel(false);

        let handle = Self {
            id: id.clone(),
            peer_ip: peer_ip.clone(),
            peer_port,
            dgram_send_tx: Some(dgram_send_tx.clone()),
            dgram_recv_rx: Arc::clone(&dgram_recv_rx),
            datagram_budget_bytes,
            backpressure_timeout_ms,
            max_datagram_size: limits.max_datagram_size,
            stream_open_bi_tx: Some(open_bi_tx),
            stream_open_uni_tx: Some(open_uni_tx),
            stream_accept_bi_tx: Some(accept_bi_tx),
            stream_accept_uni_tx: Some(accept_uni_tx),
            close_tx: Some(Arc::new(close_tx)),
            client_metrics: Arc::clone(&cm),
            closed: Arc::clone(&closed_flag),
            datagram_lifecycle_notify: Arc::clone(&lifecycle_notify),
            transport: Arc::clone(&transport),
            zero_rtt,
        };

        let conn_bi = conn.clone();
        let conn_uni = conn.clone();
        let conn_accept_bi = conn.clone();
        let conn_accept_uni = conn.clone();
        let make_budget = {
            let bm = Arc::clone(&budget_metrics);
            let sm = Arc::clone(&session_metrics);
            move || StreamBudget {
                server_metrics: Arc::clone(&bm),
                session_metrics: Arc::clone(&sm),
                stream_queued: Arc::new(AtomicU64::new(0)),
                max_global,
                max_session,
                max_stream,
                capacity_notify: StreamBudget::new_notify(),
                direction: crate::client_stream::BudgetDirection::Receive,
                backpressure_timeout_ms,
                client_log: log.clone(),
            }
        };

        CLIENT_RUNTIME.spawn(async move {
            let _guard = _release_guard;
            // The only strong sender left once connect has returned: it goes
            // when this task ends, and with it the batcher and the JS callback.
            let _log_channel = log_channel;
            let conn_dgram_send = conn.clone();
            let conn_dgram_recv = conn.clone();
            let conn_closed = conn.clone();

            let cm_send = Arc::clone(&cm);
            let mut ended = ended_rx.clone();
            crate::panic_guard::spawn_quic_task_scoped(
                crate::panic_guard::PanicScope::Conn(conn.clone()),
                async move {
                    while let Some(bytes) = until_ended(&mut ended, dgram_send_rx.recv()).await {
                        let sz = bytes.len() as u64;
                        cm_send.queued_bytes.fetch_sub(sz, Ordering::Relaxed);
                        match conn_dgram_send.send_datagram(bytes.as_slice()) {
                            Ok(_) => {
                                cm_send.datagrams_out.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(wtransport::error::SendDatagramError::NotConnected) => break,
                            Err(wtransport::error::SendDatagramError::UnsupportedByPeer) => break,
                            Err(wtransport::error::SendDatagramError::TooLarge) => break,
                        }
                    }
                    // The loop can break with datagrams still buffered; release
                    // their reserved bytes so the reservation is not stranded in
                    // `queued_bytes` until the handle is dropped.
                    while let Ok(bytes) = dgram_send_rx.try_recv() {
                        cm_send
                            .queued_bytes
                            .fetch_sub(bytes.len() as u64, Ordering::Relaxed);
                    }
                },
            );

            let cm_recv = Arc::clone(&cm);
            let recv_budget_bytes = datagram_budget_bytes;
            let recv_rx = Arc::clone(&dgram_recv_rx);
            let recv_closed = Arc::clone(&closed_flag);
            let recv_notify = Arc::clone(&lifecycle_notify);
            let (forwarder_done, forwarder_exited) = ForwarderDoneGuard::new();
            crate::panic_guard::spawn_quic_task_scoped(
                crate::panic_guard::PanicScope::Conn(conn.clone()),
                async move {
                    let _done = forwarder_done;
                    let source = &conn_dgram_recv;
                    let depth_probe = dgram_recv_tx.clone();
                    let depth_probe = &depth_probe;
                    run_client_datagram_forwarder(
                        move || async move {
                            source.receive_datagram().await.ok().map(|dgram| {
                                let depth = CLIENT_DATAGRAM_RECV_CAPACITY
                                    .saturating_sub(depth_probe.capacity());
                                client_recv_payload(dgram, depth)
                            })
                        },
                        dgram_recv_tx,
                        recv_rx,
                        cm_recv,
                        recv_budget_bytes,
                        recv_closed,
                        recv_notify,
                    )
                    .await;
                },
            );

            let cm_bi = Arc::clone(&cm);
            let make_budget_bi = make_budget.clone();
            let mut ended_bi = ended_rx.clone();
            crate::panic_guard::spawn_quic_task_scoped(
                crate::panic_guard::PanicScope::Conn(conn.clone()),
                async move {
                    while let Some(resp_tx) = until_ended(&mut ended_bi, open_bi_rx.recv()).await {
                        if !cm_bi.try_admit_stream(true, max_streams_bidi) {
                            cm_bi
                                .log(crate::client_log::ClientLogEvent::StreamLimit { bidi: true });
                            if resp_tx.send(Err("E_LIMIT_EXCEEDED".to_string())).is_err() {
                                crate::report_channel_failure("client open_bidi response");
                            }
                            continue;
                        }
                        // The slot is held from here; a failed open gives it back.
                        let slot =
                            crate::client_stream::StreamGuard::client(Arc::clone(&cm_bi), true);
                        let r = match crate::client_stream::open_with_credit(conn_bi.open_bi()) {
                            Ok(opening) => match opening.await {
                                Ok((send, recv)) => {
                                    let guard = slot;
                                    let budget = make_budget_bi();
                                    // Deferred like accepted server streams: no bridge
                                    // task, channel, or scratch buffer until JS first
                                    // reads or writes this stream.
                                    Ok(ClientBidiStreamHandle::new_deferred_with_budget(
                                        recv,
                                        send,
                                        guard,
                                        budget,
                                        crate::client_stream::BridgeRuntime::Client,
                                    )
                                    .pending_delivery())
                                }
                                Err(e) => Err(stream_opening_error_message(&e)),
                            },
                            Err(message) => Err(message),
                        };
                        if resp_tx.send(r).is_err() {
                            crate::report_channel_failure("client open_bidi response");
                        }
                    }
                },
            );

            let cm_uni = Arc::clone(&cm);
            let make_budget_uni = make_budget.clone();
            let mut ended_uni = ended_rx.clone();
            crate::panic_guard::spawn_quic_task_scoped(
                crate::panic_guard::PanicScope::Conn(conn.clone()),
                async move {
                    while let Some(resp_tx) = until_ended(&mut ended_uni, open_uni_rx.recv()).await
                    {
                        if !cm_uni.try_admit_stream(false, max_streams_uni) {
                            cm_uni.log(crate::client_log::ClientLogEvent::StreamLimit {
                                bidi: false,
                            });
                            if resp_tx.send(Err("E_LIMIT_EXCEEDED".to_string())).is_err() {
                                crate::report_channel_failure("client open_uni response");
                            }
                            continue;
                        }
                        // The slot is held from here; a failed open gives it back.
                        let slot =
                            crate::client_stream::StreamGuard::client(Arc::clone(&cm_uni), false);
                        let r = match crate::client_stream::open_with_credit(conn_uni.open_uni()) {
                            Ok(opening) => match opening.await {
                                Ok(send) => {
                                    let mut guard = slot;
                                    let slot_watch = guard.abandoned_watch();
                                    let budget = make_budget_uni();
                                    let (write_tx, write_err_slot) = spawn_uni_send_bridge_on(
                                        &CLIENT_RUNTIME,
                                        send,
                                        Some(guard),
                                        Some(budget.clone()),
                                    );
                                    Ok(ClientUniSendHandle::new_with_budget_and_slot(
                                        write_tx,
                                        Some(budget),
                                        write_err_slot,
                                    )
                                    .watching_slot(slot_watch))
                                }
                                Err(e) => Err(stream_opening_error_message(&e)),
                            },
                            Err(message) => Err(message),
                        };
                        if resp_tx.send(r).is_err() {
                            crate::report_channel_failure("client open_uni response");
                        }
                    }
                },
            );

            let mut accept_bi_rx = accept_bi_rx;
            let cm_accept_bi = Arc::clone(&cm);
            let make_budget_accept_bi = make_budget.clone();
            let mut ended_accept_bi = ended_rx.clone();
            crate::panic_guard::spawn_quic_task_scoped(
                crate::panic_guard::PanicScope::Conn(conn.clone()),
                async move {
                    while let Some(resp_tx) =
                        until_ended(&mut ended_accept_bi, accept_bi_rx.recv()).await
                    {
                        let r = match accept_admitted(
                            || conn_accept_bi.accept_bi(),
                            crate::client_stream::refuse_peer_bidi,
                            &cm_accept_bi,
                            true,
                            max_streams_bidi,
                        )
                        .await
                        {
                            Ok(((send, recv), guard)) => {
                                let budget = make_budget_accept_bi();
                                // Deferred: see the open_bi arm above.
                                Ok(ClientBidiStreamHandle::new_deferred_with_budget(
                                    recv,
                                    send,
                                    guard,
                                    budget,
                                    crate::client_stream::BridgeRuntime::Client,
                                )
                                .pending_delivery())
                            }
                            Err(e) => Err(connection_error_message(&e)),
                        };
                        if resp_tx.send(r).is_err() {
                            crate::report_channel_failure("client accept_bidi response");
                        }
                    }
                },
            );

            let mut accept_uni_rx_local = accept_uni_rx;
            let cm_accept_uni = Arc::clone(&cm);
            let make_budget_accept_uni = make_budget.clone();
            let mut ended_accept_uni = ended_rx.clone();
            crate::panic_guard::spawn_quic_task_scoped(
                crate::panic_guard::PanicScope::Conn(conn.clone()),
                async move {
                    while let Some(resp_tx) =
                        until_ended(&mut ended_accept_uni, accept_uni_rx_local.recv()).await
                    {
                        let r = match accept_admitted(
                            || conn_accept_uni.accept_uni(),
                            |recv: wtransport::RecvStream| recv.stop(0),
                            &cm_accept_uni,
                            false,
                            max_streams_uni,
                        )
                        .await
                        {
                            Ok((recv, guard)) => {
                                let budget = make_budget_accept_uni();
                                // Deferred: see the open_bi arm above.
                                Ok(ClientUniRecvHandle::new_deferred_with_budget(
                                    recv,
                                    guard,
                                    budget,
                                    crate::client_stream::BridgeRuntime::Client,
                                )
                                .pending_delivery())
                            }
                            Err(e) => Err(connection_error_message(&e)),
                        };
                        if resp_tx.send(r).is_err() {
                            crate::report_channel_failure("client accept_uni response");
                        }
                    }
                },
            );

            let (close_code, close_reason) = tokio::select! {
                close_err = conn_closed.closed() => {
                    let info = crate::resolve_close_info(&conn_closed, &close_err).await;
                    cm.log(crate::client_log::ClientLogEvent::SessionEnded {
                        reason: info.1.as_deref(),
                    });
                    info
                }
                _ = close_rx.changed() => {
                    let (code, reason) = close_rx.borrow().clone();
                    conn_closed.close_session(code, &reason);
                    (Some(code), Some(reason))
                }
            };
            settle_client_receive_accounting_after_close(
                &dgram_recv_rx,
                &cm,
                &closed_flag,
                &lifecycle_notify,
                forwarder_exited,
                || {
                    finalize_client_terminal_state(
                        &id,
                        &closed_flag,
                        &lifecycle_notify,
                        close_code,
                        close_reason,
                        on_closed.as_ref(),
                    );
                },
            )
            .await;
            ended_tx.send_replace(true);
            transport.release();
        });

        handle
    }
}

/// Connect to a WebTransport server. Calls callback(err, handleId) when done.
/// On success, use takeClientSession(handleId) to get the handle.
///
/// `log`, when given, receives this connect's log events in batches; it is
/// released once the connect fails or its session ends.
#[napi]
pub fn connect(
    url: String,
    opts_json: String,
    on_closed: JsFunction,
    callback: JsFunction,
    log: Option<JsFunction>,
) -> Result<()> {
    crate::panic_guard::catch_panic(|| connect_inner(url, opts_json, on_closed, callback, log))
}

fn connect_inner(
    url: String,
    opts_json: String,
    on_closed: JsFunction,
    callback: JsFunction,
    log: Option<JsFunction>,
) -> Result<()> {
    let on_closed_tsfn: ThreadsafeFunction<ClientSessionClosed, ErrorStrategy::Fatal> = on_closed
        .create_threadsafe_function(
            0,
            |ctx: napi::threadsafe_function::ThreadSafeCallContext<ClientSessionClosed>| {
                let v = &ctx.value;
                let mut evt = ctx.env.create_object()?;
                evt.set("name", "session_closed")?;
                evt.set("id", v.id.as_str())?;
                if let Some(c) = v.code {
                    evt.set("code", c)?;
                }
                if let Some(r) = &v.reason {
                    evt.set("reason", r.as_str())?;
                }
                let mut arr = ctx.env.create_array_with_length(1)?;
                arr.set_element(0, evt)?;
                Ok(vec![arr])
            },
        )
        .map_err(|e| {
            napi::Error::from_reason(format!(
                "E_INTERNAL: failed to create client onClosed callback bridge: {}",
                e
            ))
        })?;

    let callback_tsfn: ThreadsafeFunction<ConnectResult, ErrorStrategy::Fatal> = callback
        .create_threadsafe_function(
            0,
            |ctx: napi::threadsafe_function::ThreadSafeCallContext<ConnectResult>| match &ctx.value
            {
                ConnectResult::Ok(handle_id) => {
                    let null = ctx.env.get_null()?.into_unknown();
                    let id_val = ctx.env.create_string(handle_id)?.into_unknown();
                    Ok(vec![null, id_val])
                }
                ConnectResult::Err(msg) => {
                    let err_str = ctx.env.create_string(msg)?.into_unknown();
                    let undef = ctx.env.get_undefined()?.into_unknown();
                    Ok(vec![err_str, undef])
                }
            },
        )?;

    let client_limits = parse_client_limits(&opts_json).map_err(napi::Error::from_reason)?;
    let bp_timeout_ms = client_limits.backpressure_timeout_ms;
    let log_channel = match log {
        Some(log_fn) => crate::client_log::open_client_log_channel(
            CLIENT_RUNTIME.handle(),
            Some(crate::deliver_to_tsfn(crate::log_callback_bridge(&log_fn)?)),
            parse_log_debug(&opts_json),
        ),
        None => None,
    };

    CLIENT_RUNTIME.spawn(async move {
        let result = match run_connect(&url, opts_json)
            .await
            .map_err(|e| {
                let error = wt_from_upstream_error(e.to_string());
                if let Some(chan) = &log_channel {
                    chan.for_connect(&crate::client_log::connect_target(&url))
                        .emit(crate::client_log::ClientLogEvent::ConnectFailed {
                            message: &error.reason,
                        });
                }
                error
            })
            .map(
                |(id, peer_ip, peer_port, conn, endpoint, release_guard, zero_rtt)| {
                    let handle = ClientSessionHandle::spawn_session_task(
                        id.clone(),
                        peer_ip,
                        peer_port,
                        conn,
                        endpoint,
                        release_guard,
                        Some(on_closed_tsfn),
                        bp_timeout_ms,
                        client_limits,
                        zero_rtt,
                        log_channel,
                    );
                    let insertion = insert_registry_entry(&CLIENT_HANDLE_REGISTRY, handle);
                    if insertion.poison_recovered {
                        report_client_registry_recovery("connect registry insert", &id);
                    }
                    id
                },
            ) {
            std::result::Result::Ok(id) => ConnectResult::Ok(id),
            std::result::Result::Err(msg) => ConnectResult::Err(msg.to_string()),
        };
        let success_id = match &result {
            ConnectResult::Ok(id) => Some(id.clone()),
            ConnectResult::Err(_) => None,
        };
        let status = callback_tsfn.call(result, ThreadsafeFunctionCallMode::NonBlocking);
        handle_connect_callback_status(success_id.as_deref(), status);
    });

    Ok(())
}

/// `debug` in the connect options: log events keep their detail.
fn parse_log_debug(opts_json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(opts_json)
        .ok()
        .and_then(|opts| opts.get("debug")?.as_bool())
        .unwrap_or(false)
}

/// Take the client session handle from the registry. Call after connect callback succeeds.
#[napi]
pub fn take_client_session(handle_id: String) -> Result<Option<ClientSessionHandle>> {
    crate::panic_guard::catch_panic(|| take_client_session_inner(handle_id))
}

fn take_client_session_inner(handle_id: String) -> Result<Option<ClientSessionHandle>> {
    let mut reg = CLIENT_HANDLE_REGISTRY
        .lock()
        .map_err(|_| napi::Error::from_reason("registry lock poisoned"))?;
    Ok(reg.remove(&handle_id))
}

const DEFAULT_HANDSHAKE_TIMEOUT_MS: u64 = 10_000;

/// Accepts the next peer stream that fits under the session cap, handing the
/// ones over it to `refuse`, the way the server's accept loop does. Returns
/// the stream with the guard that releases its slot.
async fn accept_admitted<T, E, F, Fut>(
    mut accept: F,
    refuse: impl Fn(T),
    metrics: &Arc<ClientMetrics>,
    bidi: bool,
    cap: u64,
) -> std::result::Result<(T, crate::client_stream::StreamGuard), E>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, E>>,
{
    loop {
        let stream = accept().await?;
        if metrics.try_admit_stream(bidi, cap) {
            let guard = crate::client_stream::StreamGuard::client(Arc::clone(metrics), bidi);
            return Ok((stream, guard));
        }
        refuse(stream);
    }
}

/// Resolver used when `serverName` overrides the URL host: the connect URL then
/// carries the SNI name, and this resolver keeps the dial aimed at the URL's own
/// host. Without it wtransport would resolve the SNI name, which usually does not
/// exist in DNS (`serverName: "wt.test"` against `https://localhost:4433`).
#[derive(Clone, Debug)]
enum StaticSocketResolver {
    /// The URL host was an IP literal.
    Fixed(std::net::SocketAddr),
    /// The URL host was a name, resolved like wtransport's default resolver
    /// would (first address from the OS).
    Host(String),
}

impl StaticSocketResolver {
    fn fixed_ip(&self) -> Option<std::net::IpAddr> {
        match self {
            Self::Fixed(addr) => Some(addr.ip()),
            Self::Host(_) => None,
        }
    }
}

impl wtransport::config::DnsResolver for StaticSocketResolver {
    fn resolve(&self, _host: &str) -> std::pin::Pin<Box<dyn wtransport::config::DnsLookupFuture>> {
        let this = self.clone();
        Box::pin(async move {
            match this {
                Self::Fixed(addr) => Ok(Some(addr)),
                Self::Host(host_port) => Ok(tokio::net::lookup_host(host_port).await?.next()),
            }
        })
    }
}

/// The URL host as an IP, brackets already stripped by the parser (`host_str()`
/// keeps them for IPv6, so parsing it as an `IpAddr` fails on `[::1]`).
fn url_host_ip(url: &url::Url) -> Option<std::net::IpAddr> {
    match url.host()? {
        url::Host::Ipv4(ip) => Some(ip.into()),
        url::Host::Ipv6(ip) => Some(ip.into()),
        url::Host::Domain(_) => None,
    }
}

/// Build (connect_url, optional custom resolver). When serverName is provided, the
/// connect URL carries it for TLS SNI and the resolver keeps the dial on the
/// original URL host (an IP, or a name resolved by the OS).
fn connect_url_and_resolver(
    url: &str,
    server_name: Option<&str>,
) -> std::result::Result<(String, Option<StaticSocketResolver>), String> {
    let parsed =
        url::Url::parse(url).map_err(|e| format!("E_INVALID_ARGUMENT: invalid URL: {}", e))?;
    let port = parsed.port().unwrap_or(443);

    let (connect_url, resolver) = match (parsed.host_str(), server_name) {
        (Some(host), Some(sni)) if !sni.is_empty() => {
            let resolver = match url_host_ip(&parsed) {
                Some(ip) => StaticSocketResolver::Fixed(SocketAddr::new(ip, port)),
                None => StaticSocketResolver::Host(format!("{host}:{port}")),
            };
            let mut p = parsed.clone();
            p.set_host(Some(sni))
                .map_err(|_| format!("E_INVALID_ARGUMENT: invalid serverName for SNI: {}", sni))?;
            (p.to_string(), Some(resolver))
        }
        _ => (url.to_string(), None),
    };

    Ok((connect_url, resolver))
}

/// The address family a client endpoint binds in.
///
/// `with_bind_default()` is `IpBindConfig::InAddrAnyDual` -- `bind("::", 0)` with
/// `IPV6_V6ONLY` cleared. On macOS the ephemeral-port allocator for that bind consults
/// only the IPv6 PCB table, so it will hand back a port an IPv4 socket already owns
/// (measured 2026-09-06 on this host: 1 collision in 40,000 dual-stack draws against a
/// held `127.0.0.1:P`; 0 in 40,000 `0.0.0.0:0` draws and 0 in 40,000 `127.0.0.1:0`
/// draws). Every datagram the peer then addresses to `127.0.0.1:<that port>` is
/// delivered to the more specific socket, so the client's Initial reaches the server,
/// the server answers, the answer is swallowed, and the connect can only end at
/// `handshakeTimeoutMs`. Binding in the destination's family puts the draw in the same
/// table as the socket it must not collide with. A destination we cannot name here (a
/// hostname wtransport resolves itself) keeps the dual-stack bind.
fn client_bind_config(destination: Option<std::net::IpAddr>) -> wtransport::config::IpBindConfig {
    match destination {
        Some(std::net::IpAddr::V4(_)) => wtransport::config::IpBindConfig::InAddrAnyV4,
        _ => wtransport::config::IpBindConfig::InAddrAnyDual,
    }
}

/// The destination IP a connect will actually send to, when this addon can name it.
///
/// `Some` exactly when the caller gave an IP host (the `StaticSocketResolver` branch of
/// `connect_url_and_resolver`, or a URL whose host parses as an IP); `None` when the host
/// is a name wtransport resolves itself.
fn connect_destination_ip(
    connect_url: &str,
    custom_resolver: Option<&StaticSocketResolver>,
) -> Option<std::net::IpAddr> {
    match custom_resolver {
        Some(resolver) => resolver.fixed_ip(),
        None => url::Url::parse(connect_url)
            .ok()
            .as_ref()
            .and_then(url_host_ip),
    }
}

/// The platform trust store, read once per process.
///
/// `rustls_native_certs::load_native_certs` walks the macOS Keychain through
/// securityd on every call, and `build_root_cert_store` ran it once per
/// `connect`. Timed on this host (2026-09-05, 167 certificates, machine
/// otherwise idle): 1.97 s on the first call and 163-170 ms on every call
/// after it, against 417 ns once the result is kept. A cohort ramp is one
/// connect per session -- 1,010 for chat 1k, across eighteen role children
/// contending for the same securityd -- so the walk, not the handshake, set
/// the ramp's pace and could hold a single connect past the 10 s
/// `handshake_timeout_ms`. The store does not change while this addon is
/// loaded, so it is read once and every client config is built from the same
/// certificates.
fn platform_root_certs() -> &'static [rustls::pki_types::CertificateDer<'static>] {
    static PLATFORM_ROOTS: std::sync::OnceLock<Vec<rustls::pki_types::CertificateDer<'static>>> =
        std::sync::OnceLock::new();
    PLATFORM_ROOTS.get_or_init(|| rustls_native_certs::load_native_certs().certs)
}

/// Build a RootCertStore from native certs plus optional caPem.
fn build_root_cert_store(
    ca_pem: Option<&str>,
) -> std::result::Result<std::sync::Arc<rustls::RootCertStore>, String> {
    use rustls::pki_types::pem::PemObject;

    let mut root_store = rustls::RootCertStore::empty();

    // Add platform native certs (best-effort)
    for cert in platform_root_certs() {
        let _ = root_store.add(cert.clone());
    }

    // Add custom CA(s) from caPem
    if let Some(pem) = ca_pem {
        let mut parsed = 0u32;
        let mut added = 0u32;
        for item in rustls::pki_types::CertificateDer::pem_slice_iter(pem.as_bytes()) {
            match item {
                Ok(der) => {
                    parsed += 1;
                    if root_store.add(der).is_ok() {
                        added += 1;
                    }
                }
                Err(e) => return Err(format!("E_TLS: invalid CA PEM: {}", e)),
            }
        }
        if added == 0 {
            if parsed == 0 {
                return Err("E_TLS: no valid CA certificate found in caPem".to_string());
            }
            return Err("E_TLS: CA PEM parsed but no certificates were accepted".to_string());
        }
    }

    Ok(std::sync::Arc::new(root_store))
}

/// Build a rustls ClientConfig for WebTransport with the given root store.
fn build_client_tls_config(
    root_store: std::sync::Arc<rustls::RootCertStore>,
    insecure_skip_verify: bool,
    pinned_hashes: &[[u8; 32]],
) -> std::result::Result<rustls::ClientConfig, String> {
    use std::sync::Arc;

    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let mut config = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("E_TLS: failed to configure TLS versions: {}", e))?
        .with_root_certificates(Arc::clone(&root_store))
        .with_no_client_auth();

    if insecure_skip_verify {
        config
            .dangerous()
            .set_certificate_verifier(Arc::new(InsecureVerifier));
    } else if !pinned_hashes.is_empty() {
        config
            .dangerous()
            .set_certificate_verifier(Arc::new(PinnedCertVerifier {
                pins: pinned_hashes.to_vec(),
                provider,
            }));
    }

    config.alpn_protocols = vec![wtransport::proto::WEBTRANSPORT_ALPN.to_vec()];
    Ok(config)
}

/// Insecure verifier for dev-only insecureSkipVerify.
#[derive(Debug)]
struct InsecureVerifier;

impl rustls::client::danger::ServerCertVerifier for InsecureVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// W3C serverCertificateHashes semantics: the pin REPLACES chain/hostname
/// verification (its purpose is accepting self-signed certs). Guardrails kept
/// from the spec's custom-verification rules: the cert must be currently valid
/// and its total validity window must not exceed 14 days.
#[derive(Debug)]
struct PinnedCertVerifier {
    pins: Vec<[u8; 32]>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

const MAX_PINNED_CERT_VALIDITY_SECS: i64 = 14 * 24 * 60 * 60;

impl rustls::client::danger::ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let mut hasher = Sha256::new();
        hasher.update(end_entity.as_ref());
        let actual: [u8; 32] = hasher.finalize().into();
        if !self.pins.iter().any(|p| p == &actual) {
            return Err(rustls::Error::General(
                "E_TLS: server certificate hash mismatch".to_string(),
            ));
        }
        // W3C custom-verification guardrails: currently valid, validity <= 14 days.
        let (_, cert) = x509_parser::parse_x509_certificate(end_entity.as_ref())
            .map_err(|_| rustls::Error::General("E_TLS: pinned certificate unparsable".into()))?;
        let now_secs = now.as_secs() as i64;
        let not_before = cert.validity().not_before.timestamp();
        let not_after = cert.validity().not_after.timestamp();
        if now_secs < not_before || now_secs > not_after {
            return Err(rustls::Error::General(
                "E_TLS: pinned certificate expired or not yet valid".to_string(),
            ));
        }
        if not_after - not_before > MAX_PINNED_CERT_VALIDITY_SECS {
            return Err(rustls::Error::General(
                "E_TLS: pinned certificate validity exceeds 14 days (W3C limit)".to_string(),
            ));
        }
        // W3C serverCertificateHashes requires the certificate use ECDSA over
        // NIST P-256. Enforce id-ecPublicKey (1.2.840.10045.2.1) with the
        // secp256r1/prime256v1 curve (1.2.840.10045.3.1.7); otherwise a
        // Chromium client would reject a cert our pin path would accept.
        let spki = &cert.public_key().algorithm;
        let is_ec = spki.algorithm.to_id_string() == "1.2.840.10045.2.1";
        let is_p256 = spki
            .parameters
            .as_ref()
            .and_then(|p| p.as_oid().ok())
            .map(|oid| oid.to_id_string() == "1.2.840.10045.3.1.7")
            .unwrap_or(false);
        if !is_ec || !is_p256 {
            return Err(rustls::Error::General(
                "E_TLS: pinned certificate must use ECDSA P-256 (W3C serverCertificateHashes)"
                    .to_string(),
            ));
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub(crate) fn parse_server_certificate_hashes(
    opts: &serde_json::Value,
) -> std::result::Result<Vec<[u8; 32]>, String> {
    let mut out = Vec::new();
    let Some(arr) = opts
        .get("serverCertificateHashes")
        .and_then(|v| v.as_array())
    else {
        return Ok(out);
    };
    for entry in arr {
        let algorithm = entry
            .get("algorithm")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if algorithm != "sha-256" {
            return Err(format!(
                "E_INTERNAL: serverCertificateHashes only supports algorithm \"sha-256\", got \"{}\"",
                algorithm
            ));
        }
        let value = entry
            .get("value")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                "E_INTERNAL: serverCertificateHashes entry value must be a byte-array".to_string()
            })?;
        if value.len() != 32 {
            return Err(
                "E_INTERNAL: serverCertificateHashes value must be 32-byte SHA-256".to_string(),
            );
        }
        let mut pin = [0u8; 32];
        for (i, entry) in value.iter().enumerate() {
            let byte = entry
                .as_u64()
                .and_then(|v| u8::try_from(v).ok())
                .ok_or_else(|| {
                    "E_INTERNAL: serverCertificateHashes entry value must be a byte-array"
                        .to_string()
                })?;
            pin[i] = byte;
        }
        out.push(pin);
    }
    Ok(out)
}

/// Result of run_connect: session id, peer info, connection, optional pool
/// release guard, and 0-RTT status (None when enable0Rtt was off).
pub type RunConnectResult = (
    String,
    String,
    u32,
    wtransport::Connection,
    Option<Arc<ClientEndpoint>>,
    Option<PoolReleaseGuard>,
    Option<crate::zero_rtt::ZeroRttHandleState>,
);

/// Option combinations pooling cannot honor. The TypeScript layer refuses
/// them first with the same codes; this keeps the addon from accepting them
/// when called directly.
fn check_pooling_compatibility(
    allow_pooling: bool,
    has_pinned_hashes: bool,
    enable_0rtt: bool,
) -> std::result::Result<(), &'static str> {
    if !allow_pooling {
        return Ok(());
    }
    if has_pinned_hashes {
        return Err(
            "E_UNSUPPORTED_ARGUMENT: serverCertificateHashes cannot be used with allowPooling=true",
        );
    }
    // Pooling reuses live connections; 0-RTT is about new-connection latency
    // and its has0Rtt/accepted0Rtt reporting is per-handshake. Combining the
    // two would silently report nothing, so reject loudly instead.
    if enable_0rtt {
        return Err("E_UNSUPPORTED_ARGUMENT: enable0Rtt cannot be used with allowPooling=true");
    }
    Ok(())
}

async fn run_connect(
    url: &str,
    opts_json: String,
) -> std::result::Result<RunConnectResult, Box<dyn std::error::Error + Send + Sync>> {
    let opts = serde_json::from_str::<serde_json::Value>(&opts_json).unwrap_or_default();
    let client_limits = parse_client_limits(&opts_json).map_err(std::io::Error::other)?;

    let tls_opts = opts.get("tls");
    let insecure_skip_verify = tls_opts
        .and_then(|t| t.get("insecureSkipVerify")?.as_bool())
        .unwrap_or(false);

    let ca_pem = tls_opts
        .and_then(|t| t.get("caPem")?.as_str())
        .filter(|s| !s.is_empty());

    let server_name = tls_opts
        .and_then(|t| t.get("serverName")?.as_str())
        .filter(|s| !s.is_empty());
    let pinned_hashes = parse_server_certificate_hashes(&opts).map_err(std::io::Error::other)?;

    let allow_pooling = opts
        .get("allowPooling")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let require_unreliable = opts
        .get("requireUnreliable")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let enable_0rtt = opts
        .get("enable0Rtt")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    check_pooling_compatibility(allow_pooling, !pinned_hashes.is_empty(), enable_0rtt)
        .map_err(std::io::Error::other)?;

    // QPACK dynamic-table capacity to advertise (0 = static-only, the default).
    let qpack_max_table_capacity =
        parse_qpack_max_table_capacity(&opts).map_err(napi::Error::from_reason)?;

    let handshake_timeout_ms = opts
        .get("limits")
        .and_then(|l| l.get("handshakeTimeoutMs")?.as_u64())
        .unwrap_or(DEFAULT_HANDSHAKE_TIMEOUT_MS);
    let idle_timeout_ms = opts
        .get("limits")
        .and_then(|l| l.get("idleTimeoutMs")?.as_u64())
        .unwrap_or(DEFAULT_CLIENT_IDLE_TIMEOUT_MS);
    // Keep-alive interval defaults to idle/3 so a live-but-quiet connection
    // survives (up to two lost pings) while a dead path still times out.
    let keep_alive_interval_ms = opts
        .get("limits")
        .and_then(|l| l.get("keepAliveIntervalMs")?.as_u64())
        .unwrap_or(idle_timeout_ms / 3);
    let congestion_control = parse_congestion_control(&opts).map_err(std::io::Error::other)?;

    let (connect_url, custom_resolver) =
        connect_url_and_resolver(url, server_name).map_err(std::io::Error::other)?;
    let destination_ip = connect_destination_ip(&connect_url, custom_resolver.as_ref());

    let id = format!(
        "client-{:016x}",
        CLIENT_SESSION_ID_COUNTER.fetch_add(1, Ordering::Relaxed) ^ *CLIENT_SESSION_ID_SEED
    );

    if allow_pooling {
        let parsed =
            url::Url::parse(url).map_err(|e| format!("E_INVALID_ARGUMENT: invalid URL: {}", e))?;
        let pool_key = PoolKey {
            scheme: parsed.scheme().to_string(),
            host: parsed.host_str().unwrap_or("").to_string(),
            port: parsed.port().unwrap_or(443),
            sni: server_name.map(String::from),
            insecure_skip_verify,
            has_pinned_hashes: !pinned_hashes.is_empty(),
            ca_pem_fingerprint: client_pool::ca_pem_fingerprint(ca_pem),
            require_unreliable,
            congestion: opts
                .get("congestionControl")
                .and_then(|v| v.as_str())
                .unwrap_or("default")
                .to_string(),
            shape: client_pool::EndpointShape::new(
                idle_timeout_ms,
                keep_alive_interval_ms,
                qpack_max_table_capacity,
                &client_limits,
            ),
        };
        let ca_pem_owned = ca_pem.map(String::from);
        let pinned_hashes_clone = pinned_hashes.clone();
        let client_limits_for_endpoint = client_limits.clone();
        let create_endpoint = move || {
            let mut config = build_wtransport_client_config(
                insecure_skip_verify,
                ca_pem_owned.as_deref(),
                pinned_hashes_clone.as_slice(),
                congestion_control,
                idle_timeout_ms,
                keep_alive_interval_ms,
                qpack_max_table_capacity,
                &client_limits_for_endpoint,
                destination_ip,
            )?;
            if let Some(resolver) = custom_resolver {
                config.set_dns_resolver(resolver);
            }
            wtransport::Endpoint::client(config).map_err(|e| e.into())
        };

        let (conn, release_guard, _was_hit) = CLIENT_POOL
            .acquire_connect(
                pool_key,
                &connect_url,
                handshake_timeout_ms,
                create_endpoint,
            )
            .await?;

        let addr = conn.remote_address();
        let peer_ip = addr.ip().to_string();
        let peer_port = addr.port() as u32;
        return Ok((
            id,
            peer_ip,
            peer_port,
            conn,
            None,
            Some(release_guard),
            None,
        ));
    }

    if enable_0rtt {
        return run_connect_0rtt(
            id,
            &connect_url,
            custom_resolver,
            insecure_skip_verify,
            ca_pem,
            pinned_hashes.as_slice(),
            server_name,
            congestion_control,
            idle_timeout_ms,
            keep_alive_interval_ms,
            handshake_timeout_ms,
            qpack_max_table_capacity,
            &client_limits,
        )
        .await;
    }

    let mut config = build_wtransport_client_config(
        insecure_skip_verify,
        ca_pem,
        pinned_hashes.as_slice(),
        congestion_control,
        idle_timeout_ms,
        keep_alive_interval_ms,
        qpack_max_table_capacity,
        &client_limits,
        destination_ip,
    )?;

    if let Some(resolver) = custom_resolver {
        config.set_dns_resolver(resolver);
    }

    let endpoint = wtransport::Endpoint::client(config)?;
    let conn = tokio::time::timeout(
        tokio::time::Duration::from_millis(handshake_timeout_ms),
        endpoint.connect(&connect_url),
    )
    .await
    .map_err(|_| "E_HANDSHAKE_TIMEOUT")?
    .map_err(map_connecting_error)?;

    let addr = conn.remote_address();
    let peer_ip = addr.ip().to_string();
    let peer_port = addr.port() as u32;

    Ok((
        id,
        peer_ip,
        peer_port,
        conn,
        Some(Arc::new(endpoint)),
        None,
        None,
    ))
}

/// 0-RTT connect path. Differs from the plain path in exactly two ways bound
/// by the fork's contract: the TLS config comes from the per-identity shared
/// cache (rustls resumes only under the SAME verifier Arc — a fresh config
/// per connect would silently never resume), and `connect_0rtt` is used so a
/// resumed session request rides in the first flight.
///
/// Timeout audit (0-RTT changes what "connected" means): `handshakeTimeoutMs`
/// still bounds `connect_0rtt`, which resolves when the session request is
/// answered — possibly BEFORE the TLS handshake completes. The remaining
/// confirmation is tracked by a watcher task whose future resolves at
/// handshake completion or connection loss, both bounded by the idle timeout,
/// so no timer waits on a weaker event than it did before.
#[allow(clippy::too_many_arguments)]
async fn run_connect_0rtt(
    id: String,
    connect_url: &str,
    custom_resolver: Option<StaticSocketResolver>,
    insecure_skip_verify: bool,
    ca_pem: Option<&str>,
    pinned_hashes: &[[u8; 32]],
    server_name: Option<&str>,
    congestion_control: CongestionControlMode,
    idle_timeout_ms: u64,
    keep_alive_interval_ms: u64,
    handshake_timeout_ms: u64,
    qpack_max_table_capacity: u64,
    limits: &crate::limits::Limits,
) -> std::result::Result<RunConnectResult, Box<dyn std::error::Error + Send + Sync>> {
    let key = crate::zero_rtt::TlsIdentityKey::new(insecure_skip_verify, ca_pem, pinned_hashes);
    let (tls_config, store) = crate::zero_rtt::shared_tls_for_identity(&key, ca_pem, pinned_hashes)
        .map_err(std::io::Error::other)?;

    let transport_config = build_quic_transport_config(
        congestion_control,
        idle_timeout_ms,
        keep_alive_interval_ms,
        limits,
    );
    let destination_ip = connect_destination_ip(connect_url, custom_resolver.as_ref());
    let mut config = wtransport::ClientConfig::builder()
        .with_bind_config(client_bind_config(destination_ip))
        .with_custom_tls_and_transport(tls_config, transport_config)
        .enable_0rtt(true)
        .qpack_max_table_capacity(qpack_max_table_capacity)
        .build();
    if let Some(resolver) = custom_resolver {
        config.set_dns_resolver(resolver);
    }

    // The name rustls sees is the SNI host: an explicit serverName override,
    // else the URL host of the (possibly rewritten) connect URL.
    let sni_host = match server_name {
        Some(sni) if !sni.is_empty() => sni.to_string(),
        _ => url::Url::parse(connect_url)
            .ok()
            .and_then(|u| u.host_str().map(String::from))
            .unwrap_or_default(),
    };
    let sni_name = rustls::pki_types::ServerName::try_from(sni_host.clone()).ok();

    let endpoint = wtransport::Endpoint::client(config)?;
    let early_takes_before = sni_name
        .as_ref()
        .map(|n| store.early_take_count(n))
        .unwrap_or(0);
    let conn = tokio::time::timeout(
        tokio::time::Duration::from_millis(handshake_timeout_ms),
        endpoint.connect_0rtt(connect_url),
    )
    .await
    .map_err(|_| "E_HANDSHAKE_TIMEOUT")?
    .map_err(map_connecting_error)?;
    let has_0rtt = sni_name
        .as_ref()
        .map(|n| store.early_take_count(n) > early_takes_before)
        .unwrap_or(false);

    let accepted: Arc<std::sync::OnceLock<bool>> = Arc::new(std::sync::OnceLock::new());
    // A connection that sent no early data (no ticket, or 0-RTT refused
    // locally) is already confirmed: `handshake_confirmed()` is ready on its
    // first poll. Record that before connect resolves so `handshakeConfirmed`
    // is true the moment the session reaches JS, instead of racing the
    // watcher task below onto the runtime.
    let ready = {
        let confirmed = conn.handshake_confirmed();
        let mut confirmed = std::pin::pin!(confirmed);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match std::future::Future::poll(confirmed.as_mut(), &mut cx) {
            std::task::Poll::Ready(result) => Some(result),
            std::task::Poll::Pending => None,
        }
    };
    if let Some(result) = ready {
        let _ = accepted.set(result);
    } else {
        let accepted_writer = Arc::clone(&accepted);
        let conn_watch = conn.clone();
        CLIENT_RUNTIME.spawn(async move {
            let result = conn_watch.handshake_confirmed().await;
            let _ = accepted_writer.set(result);
        });
    }

    let addr = conn.remote_address();
    let peer_ip = addr.ip().to_string();
    let peer_port = addr.port() as u32;

    Ok((
        id,
        peer_ip,
        peer_port,
        conn,
        Some(Arc::new(endpoint)),
        None,
        Some(crate::zero_rtt::ZeroRttHandleState { has_0rtt, accepted }),
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        build_client_tls_config, build_quic_transport_config, build_root_cert_store,
        build_wtransport_client_config, clamp_client_batch_max, client_bind_config,
        congestion_controller_label, connect_destination_ip, handle_connect_callback_status,
        insert_registry_entry, mark_client_closed_and_notify, parse_client_limits,
        parse_congestion_control, parse_qpack_max_table_capacity, platform_root_certs,
        remove_registry_entry, run_client_datagram_forwarder,
        settle_client_receive_accounting_after_close, try_reserve_client_queued_bytes,
        ClientDatagramReadState, ClientMetrics, ClientSessionHandle, CongestionControlMode,
        ForwarderDoneGuard, CLIENT_DATAGRAM_RECV_CAPACITY, CLIENT_HANDLE_REGISTRY,
        DATAGRAM_BATCH_MAX, MAX_QPACK_TABLE_CAPACITY, QPACK_DYNAMIC_PRESET_CAPACITY,
    };
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn connecting_error_message(err: wtransport::error::ConnectingError) -> String {
        super::map_connecting_error(err).to_string()
    }

    fn transport_failure(
        code: quinn_proto::TransportErrorCode,
        reason: &str,
    ) -> wtransport::error::ConnectingError {
        wtransport::error::ConnectingError::ConnectionError(
            wtransport::quinn::ConnectionError::TransportError(quinn_proto::TransportError {
                code,
                frame: None,
                reason: reason.to_string(),
            })
            .into(),
        )
    }

    fn peer_close(code: quinn_proto::TransportErrorCode) -> wtransport::error::ConnectingError {
        wtransport::error::ConnectingError::ConnectionError(
            wtransport::quinn::ConnectionError::ConnectionClosed(quinn_proto::ConnectionClose {
                error_code: code,
                frame_type: None,
                reason: bytes::Bytes::new(),
            })
            .into(),
        )
    }

    #[test]
    fn effective_max_datagram_size_is_the_smaller_of_config_and_path() {
        use super::effective_max_datagram_size;
        assert_eq!(effective_max_datagram_size(1200, None), 1200);
        assert_eq!(effective_max_datagram_size(1200, Some(1413)), 1200);
        assert_eq!(effective_max_datagram_size(1200, Some(900)), 900);
        assert_eq!(effective_max_datagram_size(usize::MAX, None), u32::MAX);
    }

    #[test]
    fn pooling_refuses_pinning_and_0rtt_as_unsupported() {
        use super::check_pooling_compatibility;
        assert_eq!(check_pooling_compatibility(false, true, true), Ok(()));
        assert_eq!(check_pooling_compatibility(true, false, false), Ok(()));
        let pinned = check_pooling_compatibility(true, true, false).unwrap_err();
        assert!(pinned.starts_with("E_UNSUPPORTED_ARGUMENT: serverCertificateHashes"));
        let early = check_pooling_compatibility(true, false, true).unwrap_err();
        assert!(early.starts_with("E_UNSUPPORTED_ARGUMENT: enable0Rtt"));
    }

    #[test]
    fn certificate_failures_map_to_e_tls() {
        // Local verification failure: rustls rejects the peer certificate and
        // quinn closes with CRYPTO_ERROR(bad_certificate / unknown_ca).
        for alert in [42u8, 48] {
            let msg = connecting_error_message(transport_failure(
                quinn_proto::TransportErrorCode::crypto(alert),
                "invalid peer certificate: UnknownIssuer",
            ));
            assert!(msg.starts_with("E_TLS: "), "{msg}");
            assert!(msg.contains("UnknownIssuer"), "{msg}");
        }
        // A TLS alert from the server (no certificate for the requested SNI).
        let msg = connecting_error_message(peer_close(quinn_proto::TransportErrorCode::crypto(40)));
        assert!(msg.starts_with("E_TLS: "), "{msg}");
    }

    #[test]
    fn non_tls_connect_failures_keep_their_codes() {
        let refused = connecting_error_message(peer_close(
            quinn_proto::TransportErrorCode::CONNECTION_REFUSED,
        ));
        assert!(refused.starts_with("E_LIMIT_EXCEEDED: "), "{refused}");
        let rejected =
            connecting_error_message(wtransport::error::ConnectingError::SessionRejected);
        assert!(rejected.starts_with("E_RATE_LIMITED: "), "{rejected}");
        // A protocol violation is not a TLS failure and stays codeless (the
        // TypeScript layer reports codeless errors as E_INTERNAL).
        let proto = connecting_error_message(transport_failure(
            quinn_proto::TransportErrorCode::PROTOCOL_VIOLATION,
            "bad frame",
        ));
        assert!(!proto.starts_with("E_"), "{proto}");
    }

    #[test]
    fn wait_until_drained_returns_as_soon_as_nothing_is_pending() {
        use std::sync::atomic::AtomicUsize;
        let pending = Arc::new(AtomicUsize::new(2));
        let drainer = Arc::clone(&pending);
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            drainer.store(0, Ordering::Release);
        });
        let started = std::time::Instant::now();
        let left = super::wait_until_drained(
            || pending.load(Ordering::Acquire),
            std::time::Duration::from_secs(5),
        );
        assert_eq!(left, 0);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        t.join().unwrap();
    }

    #[test]
    fn wait_until_drained_gives_up_at_the_timeout_and_reports_what_is_left() {
        let started = std::time::Instant::now();
        let left = super::wait_until_drained(|| 3, std::time::Duration::from_millis(30));
        assert_eq!(left, 3);
        assert!(started.elapsed() >= std::time::Duration::from_millis(30));
    }
    use std::sync::{Arc, Mutex};
    use tokio::sync::{mpsc, watch, Mutex as TokioMutex, Notify};
    use tokio::time::{timeout, Duration};

    /// Every wait in these tests is bounded; a hang is a failure, not a stall.
    const BOUND: Duration = Duration::from_secs(1);
    /// Comfortably past the terminal task's own 1s forwarder wait, so a test
    /// that exercises the full teardown sequence still fails rather than hangs.
    const TEARDOWN_BOUND: Duration = Duration::from_secs(5);
    const PAYLOAD: usize = 8;

    /// A detached handle plus the plumbing a datagram test needs. Handles built
    /// here have no transport, so `initiate_close` exercises exactly the local
    /// close origin: sticky flag, lifecycle notify, close watch.
    struct DatagramTestHarness {
        handle: ClientSessionHandle,
        /// `Option` so a test can drop every sender and turn the empty queue
        /// into a genuine EOF.
        dgram_recv_tx: Option<mpsc::Sender<bytes::Bytes>>,
        rx: Arc<TokioMutex<mpsc::Receiver<bytes::Bytes>>>,
        metrics: Arc<ClientMetrics>,
        closed: Arc<AtomicBool>,
        lifecycle_notify: Arc<Notify>,
        budget_bytes: u64,
        _close_rx: watch::Receiver<(u32, String)>,
    }

    impl DatagramTestHarness {
        fn new(id: &str, recv_capacity: usize, budget_bytes: u64) -> Self {
            let (dgram_send_tx, _dgram_send_rx) = mpsc::channel::<Vec<u8>>(recv_capacity);
            let (dgram_recv_tx, dgram_recv_rx) = mpsc::channel::<bytes::Bytes>(recv_capacity);
            let (open_bi_tx, _open_bi_rx) = mpsc::channel(1);
            let (open_uni_tx, _open_uni_rx) = mpsc::channel(1);
            let (accept_bi_tx, _accept_bi_rx) = mpsc::channel(1);
            let (accept_uni_tx, _accept_uni_rx) = mpsc::channel(1);
            let (close_tx, close_rx) = watch::channel((0u32, String::new()));
            let rx = Arc::new(TokioMutex::new(dgram_recv_rx));
            let metrics = Arc::new(ClientMetrics::default());
            let closed = Arc::new(AtomicBool::new(false));
            let lifecycle_notify = Arc::new(Notify::new());
            let handle = ClientSessionHandle {
                id: id.to_string(),
                peer_ip: "127.0.0.1".to_string(),
                peer_port: 4433,
                dgram_send_tx: Some(dgram_send_tx),
                dgram_recv_rx: Arc::clone(&rx),
                datagram_budget_bytes: budget_bytes,
                backpressure_timeout_ms: 50,
                max_datagram_size: 1200,
                stream_open_bi_tx: Some(open_bi_tx),
                stream_open_uni_tx: Some(open_uni_tx),
                stream_accept_bi_tx: Some(accept_bi_tx),
                stream_accept_uni_tx: Some(accept_uni_tx),
                close_tx: Some(Arc::new(close_tx)),
                client_metrics: Arc::clone(&metrics),
                closed: Arc::clone(&closed),
                datagram_lifecycle_notify: Arc::clone(&lifecycle_notify),
                transport: Arc::default(),
                zero_rtt: None,
            };
            Self {
                handle,
                dgram_recv_tx: Some(dgram_recv_tx),
                rx,
                metrics,
                closed,
                lifecycle_notify,
                budget_bytes,
                _close_rx: close_rx,
            }
        }

        fn read_state(&self) -> ClientDatagramReadState {
            self.handle.datagram_read_state()
        }

        fn sender(&self) -> &mpsc::Sender<bytes::Bytes> {
            self.dgram_recv_tx.as_ref().expect("sender still held")
        }

        /// Drop every sender, which is what makes an empty queue report EOF.
        fn close_senders(&mut self) {
            self.dgram_recv_tx = None;
        }

        fn queued_bytes(&self) -> u64 {
            self.metrics.queued_bytes.load(Ordering::Relaxed)
        }

        /// Enqueue exactly as the forwarder does: charge, then hand over.
        fn charge_and_enqueue(&self, bytes: bytes::Bytes) {
            assert!(
                try_reserve_client_queued_bytes(
                    &self.metrics,
                    self.budget_bytes,
                    bytes.len() as u64
                ),
                "test budget too small to charge {} bytes",
                bytes.len()
            );
            self.sender()
                .try_send(bytes)
                .expect("test receive channel had a free slot");
        }

        /// `queued_bytes` is one counter shared with the send direction, so
        /// settle assertions poll within a bound rather than reading once.
        async fn assert_queued_bytes_settles_to(&self, expected: u64) {
            let deadline = tokio::time::Instant::now() + BOUND;
            loop {
                let observed = self.queued_bytes();
                if observed == expected {
                    return;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "queued_bytes settled at {observed}, expected {expected}"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    fn payload(tag: u8) -> bytes::Bytes {
        bytes::Bytes::from(vec![tag; PAYLOAD])
    }

    // serverCertificateHashes replaces PKI chain validation, so its verifier
    // must build even when the platform root store is empty. Handshake
    // signatures are still verified directly by the explicit ring provider.
    #[test]
    fn pinned_hash_tls_config_builds_without_default_provider() {
        let root_store = std::sync::Arc::new(rustls::RootCertStore::empty());
        let cfg = build_client_tls_config(root_store, false, &[[0u8; 32]])
            .expect("pinned-hash TLS config must build without a provider panic");
        assert!(!cfg.alpn_protocols.is_empty());
    }

    // Liveness config must be panic-safe across the full input range, including
    // the out-of-range fallback (an idle timeout larger than the varint bound).
    #[test]
    fn build_quic_transport_config_is_panic_safe() {
        let limits = crate::limits::Limits::default();
        // Normal: 30s idle, 10s keep-alive.
        let _ =
            build_quic_transport_config(CongestionControlMode::Default, 30_000, 10_000, &limits);
        // Opt-out: unbounded idle, no keep-alive.
        let _ = build_quic_transport_config(CongestionControlMode::Throughput, 0, 0, &limits);
        // Out-of-range idle must fall back to no timeout, not panic.
        let _ = build_quic_transport_config(
            CongestionControlMode::LowLatency,
            u64::MAX,
            u64::MAX,
            &limits,
        );
        // Keep-alive with no idle bound is ignored (guarded).
        let _ = build_quic_transport_config(CongestionControlMode::Default, 0, 5_000, &limits);
    }

    #[tokio::test]
    async fn a_client_endpoint_for_an_ipv4_destination_binds_an_ipv4_socket() {
        // The dual-stack ephemeral draw can be handed a port an IPv4 socket already
        // owns, and a client on such a port never receives the server's answer.
        // Binding in the destination's family is what makes that draw impossible.
        let config = build_wtransport_client_config(
            true,
            None,
            &[],
            CongestionControlMode::Default,
            60_000,
            10_000,
            0,
            &crate::limits::Limits::default(),
            Some("127.0.0.1".parse().expect("v4")),
        )
        .expect("client config");
        let endpoint = wtransport::Endpoint::client(config).expect("endpoint");
        assert!(endpoint.local_addr().expect("local addr").is_ipv4());
    }

    #[tokio::test]
    async fn a_client_endpoint_for_an_unnamed_destination_keeps_the_dual_stack_bind() {
        let config = build_wtransport_client_config(
            true,
            None,
            &[],
            CongestionControlMode::Default,
            60_000,
            10_000,
            0,
            &crate::limits::Limits::default(),
            None,
        )
        .expect("client config");
        let endpoint = wtransport::Endpoint::client(config).expect("endpoint");
        assert!(endpoint.local_addr().expect("local addr").is_ipv6());
    }

    #[test]
    fn a_client_endpoint_for_an_ipv6_destination_keeps_the_dual_stack_bind() {
        assert!(matches!(
            client_bind_config(Some("::1".parse().expect("v6"))),
            wtransport::config::IpBindConfig::InAddrAnyDual
        ));
    }

    #[test]
    fn an_unparsable_connect_url_is_a_malformed_request_not_a_tls_failure() {
        for bad in ["not a url", "", "https://", "https://[::1"] {
            let err = super::connect_url_and_resolver(bad, None).unwrap_err();
            assert!(
                err.starts_with("E_INVALID_ARGUMENT: invalid URL:"),
                "{bad:?} gave {err}"
            );
        }
    }

    #[test]
    fn the_connect_destination_is_named_from_the_resolver_or_an_ip_host_and_not_from_a_name() {
        // The SNI-override shape every cohort connect takes: an IP host plus a
        // serverName, which becomes a StaticSocketResolver aimed at that IP while the
        // connect URL carries the name. The destination must come from the resolver.
        let (connect_url, resolver) =
            super::connect_url_and_resolver("https://127.0.0.1:4433/", Some("wt-compare.local"))
                .expect("resolver form");
        assert_eq!(connect_url, "https://wt-compare.local:4433/");
        assert_eq!(
            connect_destination_ip(&connect_url, resolver.as_ref()),
            Some("127.0.0.1".parse::<std::net::IpAddr>().expect("v4"))
        );
        // A bare IP host with no override is still nameable.
        let (plain_url, no_resolver) =
            super::connect_url_and_resolver("https://127.0.0.1:4433/", None).expect("plain form");
        assert_eq!(
            connect_destination_ip(&plain_url, no_resolver.as_ref()),
            Some("127.0.0.1".parse::<std::net::IpAddr>().expect("v4"))
        );
        // A hostname wtransport resolves itself is not nameable here, and keeps the
        // dual-stack bind rather than guessing a family.
        let (named_url, named_resolver) =
            super::connect_url_and_resolver("https://example.invalid:4433/", None)
                .expect("named form");
        assert_eq!(
            connect_destination_ip(&named_url, named_resolver.as_ref()),
            None
        );
    }

    #[test]
    fn stream_caps_admit_up_to_the_cap_per_direction_and_release_on_drop() {
        let m = Arc::new(super::ClientMetrics::default());
        assert!(m.try_admit_stream(true, 2));
        let held = crate::client_stream::StreamGuard::client(Arc::clone(&m), true);
        assert!(m.try_admit_stream(true, 2));
        let _second = crate::client_stream::StreamGuard::client(Arc::clone(&m), true);
        assert!(!m.try_admit_stream(true, 2), "third bidi must be refused");
        assert!(m.try_admit_stream(false, 1), "uni has its own cap");
        let _uni = crate::client_stream::StreamGuard::client(Arc::clone(&m), false);
        assert!(!m.try_admit_stream(false, 1));
        assert_eq!(m.streams_active.load(Ordering::Relaxed), 3);
        drop(held);
        assert_eq!(m.streams_bidi_active.load(Ordering::Relaxed), 1);
        assert!(m.try_admit_stream(true, 2), "a released slot is reusable");
        assert!(!m.try_admit_stream(true, 0), "a zero cap admits nothing");
    }

    #[test]
    fn concurrent_admissions_never_exceed_the_cap() {
        let m = Arc::new(super::ClientMetrics::default());
        let admitted: usize = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|_| {
                    let m = Arc::clone(&m);
                    scope.spawn(move || (0..100).filter(|_| m.try_admit_stream(true, 50)).count())
                })
                .collect();
            handles.into_iter().map(|h| h.join().expect("thread")).sum()
        });
        assert_eq!(admitted, 50);
        assert_eq!(m.streams_bidi_active.load(Ordering::Relaxed), 50);
    }

    #[tokio::test]
    async fn accept_admitted_refuses_streams_over_the_cap_and_keeps_accepting() {
        let m = Arc::new(super::ClientMetrics::default());
        assert!(m.try_admit_stream(false, 1));
        // The one slot is taken; it frees after the third refusal, as a
        // finishing stream would.
        let held = std::sync::Mutex::new(Some(crate::client_stream::StreamGuard::client(
            Arc::clone(&m),
            false,
        )));
        let next = std::sync::atomic::AtomicU32::new(0);
        let refused = std::sync::Mutex::new(Vec::new());
        let (stream, _guard) = super::accept_admitted(
            || {
                let n = next.fetch_add(1, Ordering::Relaxed);
                async move { Ok::<u32, ()>(n) }
            },
            |n: u32| {
                let mut refused = refused.lock().unwrap();
                refused.push(n);
                if refused.len() == 3 {
                    held.lock().unwrap().take();
                }
            },
            &m,
            false,
            1,
        )
        .await
        .expect("admitted once the slot frees");
        assert_eq!(*refused.lock().unwrap(), vec![0, 1, 2]);
        assert_eq!(stream, 3);
        assert_eq!(m.streams_uni_active.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn client_quic_concurrency_follows_the_stream_caps() {
        // Smoke: building the transport config with tiny and huge caps must not
        // panic (the VarInt clamp), matching the server's alignment.
        let limits = crate::limits::Limits {
            max_streams_per_session_bidi: 1,
            max_streams_per_session_uni: u64::MAX,
            ..Default::default()
        };
        let _ =
            super::build_quic_transport_config(CongestionControlMode::Default, 60_000, 0, &limits);
    }

    #[test]
    fn a_server_name_override_keeps_dialing_the_url_host() {
        // Bracketed IPv6: `host_str()` is "[::1]", which is not an IpAddr.
        let (url, resolver) =
            super::connect_url_and_resolver("https://[::1]:4433/wt?x=1", Some("wt.test"))
                .expect("v6 form");
        assert_eq!(url, "https://wt.test:4433/wt?x=1");
        assert_eq!(
            connect_destination_ip(&url, resolver.as_ref()),
            Some("::1".parse::<std::net::IpAddr>().expect("v6"))
        );
        // A hostname: dial the URL host, never the SNI name.
        let (url, resolver) =
            super::connect_url_and_resolver("https://localhost:4433/", Some("wt.test"))
                .expect("named form");
        assert_eq!(url, "https://wt.test:4433/");
        assert!(matches!(
            resolver,
            Some(super::StaticSocketResolver::Host(ref h)) if h == "localhost:4433"
        ));
        assert_eq!(connect_destination_ip(&url, resolver.as_ref()), None);
    }

    #[test]
    fn an_unusable_server_name_override_is_an_invalid_argument() {
        let err = super::connect_url_and_resolver("https://localhost:4433/", Some("bad name"))
            .expect_err("a space is not a host");
        assert!(
            err.starts_with("E_INVALID_ARGUMENT: invalid serverName"),
            "{err}"
        );
    }

    #[test]
    fn a_bracketed_ipv6_url_host_is_nameable_without_an_override() {
        let (url, resolver) =
            super::connect_url_and_resolver("https://[::1]:4433/", None).expect("v6 form");
        assert_eq!(
            connect_destination_ip(&url, resolver.as_ref()),
            Some("::1".parse::<std::net::IpAddr>().expect("v6"))
        );
    }

    #[tokio::test]
    async fn the_host_resolver_resolves_the_url_host_not_the_name_it_is_asked_for() {
        use wtransport::config::DnsResolver;
        let resolver = super::StaticSocketResolver::Host("localhost:4433".to_string());
        let addr = resolver
            .resolve("wt.invalid:4433")
            .await
            .expect("lookup")
            .expect("an address");
        assert!(addr.ip().is_loopback(), "{addr}");
        assert_eq!(addr.port(), 4433);
    }

    #[test]
    fn platform_root_certs_are_read_once_per_process_and_kept_beside_a_custom_ca() {
        // One Keychain walk per process: both reads hand back the same slice.
        let first = platform_root_certs();
        let second = platform_root_certs();
        assert!(std::ptr::eq(first.as_ptr(), second.as_ptr()));
        assert_eq!(
            build_root_cert_store(None).expect("platform store").len(),
            first.len()
        );
        // A custom CA is added beside the platform roots, not instead of them.
        let identity = wtransport::Identity::self_signed(["localhost"]).expect("identity");
        let ca_pem = identity
            .certificate_chain()
            .as_slice()
            .iter()
            .map(wtransport::tls::Certificate::to_pem)
            .collect::<Vec<_>>()
            .join("");
        let with_ca = build_root_cert_store(Some(&ca_pem)).expect("store with a custom CA");
        assert_eq!(with_ca.len(), first.len() + 1);
    }

    #[test]
    fn build_root_cert_store_rejects_parseable_but_unaccepted_cert() {
        let pem =
            "-----BEGIN CERTIFICATE-----\nAQIDBAUGBwgJCgsMDQ4PEA==\n-----END CERTIFICATE-----";
        let err = build_root_cert_store(Some(pem))
            .expect_err("expected parseable but unaccepted cert to fail");
        assert!(err.contains("E_TLS: CA PEM parsed but no certificates were accepted"));
    }

    #[test]
    fn build_root_cert_store_rejects_no_valid_cert_entries() {
        let pem = "-----BEGIN NOT-A-CERT-----\nAQIDBAUGBwgJCgsMDQ4PEA==\n-----END NOT-A-CERT-----";
        let err = build_root_cert_store(Some(pem)).expect_err("expected no valid cert entries");
        assert!(err.contains("E_TLS: no valid CA certificate found in caPem"));
    }

    #[test]
    fn build_root_cert_store_rejects_malformed_cert_pem() {
        let pem = "-----BEGIN CERTIFICATE-----\n!!not-base64!!\n-----END CERTIFICATE-----";
        let err = build_root_cert_store(Some(pem)).expect_err("expected malformed PEM failure");
        assert!(err.contains("E_TLS: invalid CA PEM"));
    }

    #[test]
    fn parse_client_limits_rejects_invalid_json() {
        let err = parse_client_limits("{").expect_err("expected invalid JSON");
        assert!(err.contains("E_INTERNAL: invalid client options JSON"));
    }

    #[test]
    fn parse_congestion_control_maps_supported_values() {
        let throughput = parse_congestion_control(&json!({ "congestionControl": "throughput" }))
            .expect("throughput should parse");
        assert_eq!(throughput, CongestionControlMode::Throughput);
        assert_eq!(congestion_controller_label(throughput), "bbr");

        let low_latency = parse_congestion_control(&json!({ "congestionControl": "low-latency" }))
            .expect("low-latency should parse");
        assert_eq!(low_latency, CongestionControlMode::LowLatency);
        assert_eq!(congestion_controller_label(low_latency), "new_reno");

        let default_mode = parse_congestion_control(&json!({})).expect("default should parse");
        assert_eq!(default_mode, CongestionControlMode::Default);
        assert_eq!(congestion_controller_label(default_mode), "cubic");
    }

    fn qpack_capacity(opts: serde_json::Value) -> u64 {
        parse_qpack_max_table_capacity(&opts).expect("options should be accepted")
    }

    #[test]
    fn parse_qpack_capacity_defaults_to_static_only() {
        assert_eq!(qpack_capacity(json!({})), 0);
        assert_eq!(qpack_capacity(json!({ "enableDynamicQpack": false })), 0);
    }

    #[test]
    fn parse_qpack_capacity_preset_expands_to_4096() {
        assert_eq!(
            qpack_capacity(json!({ "enableDynamicQpack": true })),
            QPACK_DYNAMIC_PRESET_CAPACITY
        );
    }

    #[test]
    fn parse_qpack_capacity_explicit_wins_over_preset() {
        // Explicit capacity beats the boolean preset in both directions.
        assert_eq!(
            qpack_capacity(json!({ "qpackMaxTableCapacity": 1024, "enableDynamicQpack": true })),
            1024
        );
        assert_eq!(
            qpack_capacity(json!({ "qpackMaxTableCapacity": 0, "enableDynamicQpack": true })),
            0
        );
    }

    #[test]
    fn parse_qpack_capacity_clamps_to_max() {
        assert_eq!(
            qpack_capacity(json!({ "qpackMaxTableCapacity": 1_000_000 })),
            MAX_QPACK_TABLE_CAPACITY
        );
    }

    /// A capacity that is present but unusable is rejected, rather than falling
    /// through to a preset the caller never asked for.
    #[test]
    fn parse_qpack_capacity_rejects_a_value_that_is_not_a_count() {
        for value in [json!(-1), json!(1.5), json!("4096"), json!(true), json!([])] {
            let error = parse_qpack_max_table_capacity(
                &json!({ "qpackMaxTableCapacity": value, "enableDynamicQpack": true }),
            )
            .expect_err("a non-integer capacity should be rejected");

            assert!(
                error.starts_with("E_INVALID_ARGUMENT: qpackMaxTableCapacity"),
                "unexpected error: {error}"
            );
        }

        // An explicit null is absence, not a malformed value.
        assert_eq!(
            qpack_capacity(json!({ "qpackMaxTableCapacity": null, "enableDynamicQpack": true })),
            QPACK_DYNAMIC_PRESET_CAPACITY
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn delivery_failure_removes_registry_entry_and_signals_close() {
        let handle_id = "delivery-failure-client".to_string();
        let (dgram_send_tx, _dgram_send_rx) = mpsc::channel::<Vec<u8>>(1);
        let (_dgram_recv_tx, dgram_recv_rx) = mpsc::channel::<bytes::Bytes>(1);
        let (open_bi_tx, _open_bi_rx) = mpsc::channel(1);
        let (open_uni_tx, _open_uni_rx) = mpsc::channel(1);
        let (accept_bi_tx, _accept_bi_rx) = mpsc::channel(1);
        let (accept_uni_tx, _accept_uni_rx) = mpsc::channel(1);
        let (close_tx, mut close_rx) = watch::channel((0u32, String::new()));
        let closed_flag = Arc::new(AtomicBool::new(false));
        let handle = ClientSessionHandle {
            id: handle_id.clone(),
            peer_ip: "127.0.0.1".to_string(),
            peer_port: 4433,
            dgram_send_tx: Some(dgram_send_tx),
            dgram_recv_rx: Arc::new(TokioMutex::new(dgram_recv_rx)),
            datagram_budget_bytes: 1024,
            backpressure_timeout_ms: 50,
            max_datagram_size: 1200,
            stream_open_bi_tx: Some(open_bi_tx),
            stream_open_uni_tx: Some(open_uni_tx),
            stream_accept_bi_tx: Some(accept_bi_tx),
            stream_accept_uni_tx: Some(accept_uni_tx),
            close_tx: Some(Arc::new(close_tx)),
            client_metrics: Arc::new(ClientMetrics::default()),
            closed: Arc::clone(&closed_flag),
            datagram_lifecycle_notify: Arc::new(Notify::new()),
            transport: Arc::default(),
            zero_rtt: None,
        };
        let insertion = insert_registry_entry(&CLIENT_HANDLE_REGISTRY, handle);
        assert!(!insertion.poison_recovered);

        handle_connect_callback_status(Some(&handle_id), napi::Status::Closing);

        assert!(closed_flag.load(Ordering::Relaxed));
        assert!(CLIENT_HANDLE_REGISTRY
            .lock()
            .expect("registry lock")
            .get(&handle_id)
            .is_none());
        close_rx.changed().await.expect("close signal");
        let (code, reason) = close_rx.borrow().clone();
        assert_eq!(code, 0);
        assert!(reason.contains("E_INTERNAL: connect callback delivery failed"));
        assert!(reason.contains("Closing"));
    }

    #[test]
    fn remove_registry_entry_recovers_poison_and_removes_entry() {
        let local_registry = Mutex::new(HashMap::<String, ClientSessionHandle>::new());
        let handle_id = "poisoned-entry".to_string();
        let (dgram_send_tx, _dgram_send_rx) = mpsc::channel::<Vec<u8>>(1);
        let (_dgram_recv_tx, dgram_recv_rx) = mpsc::channel::<bytes::Bytes>(1);
        let (open_bi_tx, _open_bi_rx) = mpsc::channel(1);
        let (open_uni_tx, _open_uni_rx) = mpsc::channel(1);
        let (accept_bi_tx, _accept_bi_rx) = mpsc::channel(1);
        let (accept_uni_tx, _accept_uni_rx) = mpsc::channel(1);
        let (close_tx, _close_rx) = watch::channel((0u32, String::new()));
        local_registry.lock().expect("seed local registry").insert(
            handle_id.clone(),
            ClientSessionHandle {
                id: handle_id.clone(),
                peer_ip: "127.0.0.1".to_string(),
                peer_port: 4433,
                dgram_send_tx: Some(dgram_send_tx),
                dgram_recv_rx: Arc::new(TokioMutex::new(dgram_recv_rx)),
                datagram_budget_bytes: 1024,
                backpressure_timeout_ms: 50,
                max_datagram_size: 1200,
                stream_open_bi_tx: Some(open_bi_tx),
                stream_open_uni_tx: Some(open_uni_tx),
                stream_accept_bi_tx: Some(accept_bi_tx),
                stream_accept_uni_tx: Some(accept_uni_tx),
                close_tx: Some(Arc::new(close_tx)),
                client_metrics: Arc::new(ClientMetrics::default()),
                closed: Arc::new(AtomicBool::new(false)),
                datagram_lifecycle_notify: Arc::new(Notify::new()),
                transport: Arc::default(),
                zero_rtt: None,
            },
        );
        let _ = std::panic::catch_unwind(|| {
            let _guard = local_registry.lock().expect("lock local registry");
            panic!("poison local registry");
        });

        let removal = remove_registry_entry(&local_registry, &handle_id);
        assert!(removal.poison_recovered);
        assert!(removal.value.is_some());
        let remaining = local_registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(remaining.get(&handle_id).is_none());
    }

    // --- batch datagram read -------------------------------------------

    #[test]
    fn batch_max_is_clamped_into_range_silently() {
        assert_eq!(clamp_client_batch_max(0), 1);
        assert_eq!(clamp_client_batch_max(1), 1);
        assert_eq!(clamp_client_batch_max(64), 64);
        assert_eq!(clamp_client_batch_max(DATAGRAM_BATCH_MAX), 256);
        assert_eq!(clamp_client_batch_max(DATAGRAM_BATCH_MAX + 1), 256);
        assert_eq!(clamp_client_batch_max(u32::MAX), 256);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_batch_drains_in_order_up_to_its_cap_and_leaves_the_rest_queued() {
        let h = DatagramTestHarness::new("batch-order", 16, 1 << 20);
        for tag in 0..6u8 {
            h.charge_and_enqueue(payload(tag));
        }

        let batch = timeout(BOUND, h.read_state().read_batch(4))
            .await
            .expect("batch read is bounded")
            .expect("a queued batch");
        assert_eq!(batch.len(), 4, "the cap is exact");
        for (index, item) in batch.iter().enumerate() {
            assert_eq!(item, &payload(index as u8), "batches keep queue order");
        }
        // Exactly the drained items were refunded, and only those.
        assert_eq!(h.queued_bytes(), 2 * PAYLOAD as u64);

        let rest = timeout(BOUND, h.read_state().read_batch(32))
            .await
            .expect("bounded")
            .expect("the remainder");
        assert_eq!(rest, vec![payload(4), payload(5)]);
        assert_eq!(h.queued_bytes(), 0);
    }

    /// A batch never resolves empty: with nothing queued it parks for the first
    /// item and returns it alone.
    #[tokio::test(flavor = "current_thread")]
    async fn a_batch_parks_for_its_first_item_and_never_resolves_empty() {
        let h = DatagramTestHarness::new("batch-first-item", 8, 1 << 20);
        let state = h.read_state();
        let parked = tokio::spawn(async move { state.read_batch(16).await });

        tokio::task::yield_now().await;
        assert!(
            !parked.is_finished(),
            "an empty queue must park, not return"
        );

        h.charge_and_enqueue(payload(7));
        let batch = timeout(BOUND, parked)
            .await
            .expect("bounded")
            .expect("join")
            .expect("one item");
        assert_eq!(batch, vec![payload(7)]);
        assert_eq!(h.queued_bytes(), 0);
    }

    /// Partial-then-EOF: the queued remainder is delivered as a short batch,
    /// and only the next call reports EOF.
    #[tokio::test(flavor = "current_thread")]
    async fn a_partial_batch_precedes_eof_when_every_sender_is_gone() {
        let mut h = DatagramTestHarness::new("batch-partial-eof", 8, 1 << 20);
        h.charge_and_enqueue(payload(1));
        h.charge_and_enqueue(payload(2));
        h.close_senders();

        let batch = timeout(BOUND, h.read_state().read_batch(64))
            .await
            .expect("bounded")
            .expect("the queued remainder arrives before EOF");
        assert_eq!(batch, vec![payload(1), payload(2)]);
        assert_eq!(h.queued_bytes(), 0);

        // Only the next call reports EOF.
        assert!(timeout(BOUND, h.read_state().read_batch(64))
            .await
            .expect("bounded")
            .is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn eof_with_no_items_resolves_null_on_both_lanes() {
        for lane in ["batch", "single"] {
            let mut h = DatagramTestHarness::new("batch-eof", 8, 1 << 20);
            h.close_senders();
            let empty = match lane {
                "batch" => timeout(BOUND, h.read_state().read_batch(8))
                    .await
                    .expect("bounded")
                    .is_none(),
                _ => timeout(BOUND, h.read_state().read_one())
                    .await
                    .expect("bounded")
                    .is_none(),
            };
            assert!(empty, "{lane}: EOF with nothing queued resolves null");
        }
    }

    /// One decrement per drained item, never per call and never per byte twice.
    #[tokio::test(flavor = "current_thread")]
    async fn each_drained_item_decrements_queued_bytes_exactly_once() {
        let h = DatagramTestHarness::new("batch-accounting", 64, 1 << 20);
        for tag in 0..10u8 {
            h.charge_and_enqueue(payload(tag));
        }
        assert_eq!(h.queued_bytes(), 10 * PAYLOAD as u64);

        let batch = timeout(BOUND, h.read_state().read_batch(10))
            .await
            .expect("bounded")
            .expect("ten items");
        assert_eq!(batch.len(), 10);
        assert_eq!(h.queued_bytes(), 0);

        // A second read on an empty-but-open queue parks; it must not refund.
        let state = h.read_state();
        let parked = tokio::spawn(async move { state.read_batch(4).await });
        tokio::task::yield_now().await;
        assert_eq!(h.queued_bytes(), 0);
        mark_client_closed_and_notify(&h.closed, &h.lifecycle_notify);
        assert!(timeout(BOUND, parked)
            .await
            .expect("bounded")
            .expect("join")
            .is_none());
        assert_eq!(h.queued_bytes(), 0);
    }

    /// Capacity conservation at the real channel size: a held batch releases
    /// exactly its own slots back, and byte accounting covers only what is
    /// actually queued natively.
    #[tokio::test(flavor = "current_thread")]
    async fn a_held_batch_releases_exactly_its_own_slots() {
        let budget = (CLIENT_DATAGRAM_RECV_CAPACITY as u64 + 512) * PAYLOAD as u64;
        let h = DatagramTestHarness::new("batch-capacity", CLIENT_DATAGRAM_RECV_CAPACITY, budget);
        for _ in 0..CLIENT_DATAGRAM_RECV_CAPACITY {
            h.charge_and_enqueue(payload(1));
        }
        assert!(
            h.sender().try_send(payload(2)).is_err(),
            "the channel is full at its named capacity"
        );

        let batch_len = 64usize;
        let held = timeout(BOUND, h.read_state().read_batch(batch_len as u32))
            .await
            .expect("bounded")
            .expect("a full batch");
        assert_eq!(held.len(), batch_len);

        for _ in 0..batch_len {
            h.charge_and_enqueue(payload(3));
        }
        assert!(
            h.sender().try_send(payload(4)).is_err(),
            "a held batch releases its own slots and not one more"
        );

        let native_queued = CLIENT_DATAGRAM_RECV_CAPACITY;
        assert_eq!(
            native_queued + held.len(),
            CLIENT_DATAGRAM_RECV_CAPACITY + batch_len,
            "native-plus-held items"
        );
        assert_eq!(
            h.queued_bytes(),
            (native_queued * PAYLOAD) as u64,
            "reservation covers the refilled native queue only, not the held batch"
        );
    }

    // --- close semantics: drop-not-drain, both lanes, both origins ------

    /// Documented deviation 3: a close discards what is still queued instead of
    /// draining it first, on both lanes and from both close origins — and the
    /// bytes those discarded datagrams reserved come back.
    #[tokio::test(flavor = "current_thread")]
    async fn a_close_drops_queued_datagrams_instead_of_draining_them() {
        for lane in ["batch", "single"] {
            for origin in ["local", "terminal"] {
                let h = DatagramTestHarness::new("batch-drop-not-drain", 16, 1 << 20);
                let state = h.read_state();
                let parked = match lane {
                    "batch" => tokio::spawn(async move { state.read_batch(8).await }),
                    _ => tokio::spawn(async move { state.read_one().await.map(|one| vec![one]) }),
                };
                tokio::task::yield_now().await;
                assert!(
                    !parked.is_finished(),
                    "{lane}/{origin}: read must be parked"
                );

                // Queue three datagrams and close without letting the reader
                // run in between, so the biased select — not scheduling luck —
                // decides the outcome.
                for tag in 0..3u8 {
                    h.charge_and_enqueue(payload(tag));
                }
                assert_eq!(h.queued_bytes(), 3 * PAYLOAD as u64);
                match origin {
                    "local" => h.handle.initiate_close(0, "test".to_string()),
                    _ => mark_client_closed_and_notify(&h.closed, &h.lifecycle_notify),
                }

                let result = timeout(BOUND, parked)
                    .await
                    .unwrap_or_else(|_| panic!("{lane}/{origin}: close must wake the read"))
                    .expect("join");
                assert!(
                    result.is_none(),
                    "{lane}/{origin}: a closed session reports EOF, it does not drain"
                );
                h.assert_queued_bytes_settles_to(0).await;
            }
        }
    }

    /// A read entered after the close reports EOF straight away and settles the
    /// bytes of whatever the close left behind.
    #[tokio::test(flavor = "current_thread")]
    async fn a_read_entered_after_a_close_reports_eof_and_settles_the_remainder() {
        let h = DatagramTestHarness::new("batch-post-close-read", 16, 1 << 20);
        for tag in 0..4u8 {
            h.charge_and_enqueue(payload(tag));
        }
        h.handle.initiate_close(0, "test".to_string());

        assert!(timeout(BOUND, h.read_state().read_batch(8))
            .await
            .expect("bounded")
            .is_none());
        h.assert_queued_bytes_settles_to(0).await;
    }

    // --- teardown accounting -------------------------------------------

    /// The terminal sequence settles the queue when no reader is attached and
    /// none ever re-enters, and it fires the close callback along the way.
    #[tokio::test(flavor = "current_thread")]
    async fn the_terminal_sequence_settles_a_queue_no_reader_will_ever_take() {
        let h = DatagramTestHarness::new("batch-terminal-drain", 16, 1 << 20);
        for tag in 0..5u8 {
            h.charge_and_enqueue(payload(tag));
        }
        let (done_guard, forwarder_exited) = ForwarderDoneGuard::new();
        drop(done_guard); // stand-in for a forwarder that has already exited

        let closed_callback = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&closed_callback);
        timeout(
            TEARDOWN_BOUND,
            settle_client_receive_accounting_after_close(
                &h.rx,
                &h.metrics,
                &h.closed,
                &h.lifecycle_notify,
                forwarder_exited,
                move || flag.store(true, Ordering::Relaxed),
            ),
        )
        .await
        .expect("teardown is bounded");

        assert!(
            closed_callback.load(Ordering::Relaxed),
            "close callback fired"
        );
        assert!(h.closed.load(Ordering::Acquire));
        assert_eq!(h.queued_bytes(), 0);
    }

    /// A forwarder that never signals must not wedge teardown: the bounded wait
    /// expires, the final drain still runs, and the callback already fired.
    #[tokio::test(flavor = "current_thread")]
    async fn a_forwarder_that_never_signals_cannot_wedge_teardown() {
        let h = DatagramTestHarness::new("batch-terminal-timeout", 16, 1 << 20);
        h.charge_and_enqueue(payload(1));
        // Held for the whole test: this stands in for a forwarder that panicked
        // in a way that never runs its guard, so the wait can only expire.
        let (done_guard, forwarder_exited) = ForwarderDoneGuard::new();

        let closed_callback = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&closed_callback);
        let started = tokio::time::Instant::now();
        timeout(
            TEARDOWN_BOUND,
            settle_client_receive_accounting_after_close(
                &h.rx,
                &h.metrics,
                &h.closed,
                &h.lifecycle_notify,
                forwarder_exited,
                move || flag.store(true, Ordering::Relaxed),
            ),
        )
        .await
        .expect("the wait is bounded, not indefinite");
        assert!(
            started.elapsed() >= super::FORWARDER_EXIT_WAIT,
            "the wait really did run to its bound"
        );
        drop(done_guard);

        assert!(closed_callback.load(Ordering::Relaxed));
        assert_eq!(h.queued_bytes(), 0);
    }

    /// The required interleaving: the receive channel is FULL, no reader is
    /// attached, and the forwarder is parked mid-enqueue when the session
    /// closes. Teardown must still complete, fire the callback, and settle the
    /// bytes. Note that this passes on either design — the first drain frees
    /// the slot the forwarder is waiting for, so it unparks even without the
    /// select. `the_forwarder_refunds_everything_it_charged_on_its_own_exit` is
    /// the strict discriminator: it wedges the forwarder identically with no
    /// terminal drain at all, and an uninterruptible send hangs it forever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_close_unparks_a_forwarder_blocked_on_a_full_receive_channel() {
        let capacity = CLIENT_DATAGRAM_RECV_CAPACITY;
        let budget = (capacity as u64 + 1024) * PAYLOAD as u64;
        let h = DatagramTestHarness::new("batch-full-channel-close", capacity, budget);
        let wire = Arc::new(TokioMutex::new({
            let (wire_tx, wire_rx) = mpsc::channel::<bytes::Bytes>(capacity * 2);
            for tag in 0..(capacity as u32 + 8) {
                wire_tx.try_send(payload(tag as u8)).expect("wire slot");
            }
            drop(wire_tx);
            wire_rx
        }));

        let (done_guard, forwarder_exited) = ForwarderDoneGuard::new();
        let forwarder = {
            let tx = h.sender().clone();
            let rx = Arc::clone(&h.rx);
            let metrics = Arc::clone(&h.metrics);
            let closed = Arc::clone(&h.closed);
            let notify = Arc::clone(&h.lifecycle_notify);
            let wire = Arc::clone(&wire);
            tokio::spawn(async move {
                let _done = done_guard;
                let source = &wire;
                run_client_datagram_forwarder(
                    move || async move { source.lock().await.recv().await },
                    tx,
                    rx,
                    metrics,
                    budget,
                    closed,
                    notify,
                )
                .await;
            })
        };

        // Wait until the forwarder is genuinely wedged: the channel is full and
        // it has charged the payload it cannot hand over.
        let full_at = (capacity as u64 + 1) * PAYLOAD as u64;
        let deadline = tokio::time::Instant::now() + TEARDOWN_BOUND;
        while h.queued_bytes() < full_at {
            assert!(
                tokio::time::Instant::now() < deadline,
                "forwarder never filled the channel (queued {})",
                h.queued_bytes()
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        let closed_callback = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&closed_callback);
        timeout(
            TEARDOWN_BOUND,
            settle_client_receive_accounting_after_close(
                &h.rx,
                &h.metrics,
                &h.closed,
                &h.lifecycle_notify,
                forwarder_exited,
                move || flag.store(true, Ordering::Relaxed),
            ),
        )
        .await
        .expect("teardown must not deadlock against a send-parked forwarder");

        timeout(TEARDOWN_BOUND, forwarder)
            .await
            .expect("the forwarder exits after the close")
            .expect("forwarder task");
        assert!(closed_callback.load(Ordering::Relaxed));
        h.assert_queued_bytes_settles_to(0).await;
    }

    /// Own every task through terminal cleanup, including assertion failures
    /// inside a task. A timeout is retained even when abort cleanup succeeds.
    async fn join_close_test_tasks(
        tasks: &mut tokio::task::JoinSet<(&'static str, usize)>,
    ) -> Result<Vec<(&'static str, usize)>, String> {
        let mut results = Vec::new();
        let mut failures = Vec::new();
        let joined = timeout(TEARDOWN_BOUND, async {
            while let Some(result) = tasks.join_next().await {
                match result {
                    Ok(value) => results.push(value),
                    Err(error) => failures.push(error.to_string()),
                }
            }
        })
        .await;
        if joined.is_err() {
            failures.push("close test tasks did not finish within the bound".into());
            tasks.abort_all();
            let cleanup = timeout(TEARDOWN_BOUND, async {
                while let Some(result) = tasks.join_next().await {
                    if let Err(error) = result {
                        if !error.is_cancelled() {
                            failures.push(error.to_string());
                        }
                    }
                }
            })
            .await;
            if cleanup.is_err() {
                failures.push("aborted close test tasks did not join".into());
            }
        }
        if failures.is_empty() {
            Ok(results)
        } else {
            Err(failures.join("; "))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queued_ingress_does_not_acknowledge_a_delayed_reader() {
        let h = DatagramTestHarness::new("delayed-reader-close", 256, 1 << 22);
        let (wire_tx, wire_rx) = mpsc::channel(64);
        for tag in 0..64 {
            wire_tx.try_send(payload(tag)).expect("wire slot");
        }
        drop(wire_tx);
        let wire = Arc::new(TokioMutex::new(wire_rx));
        let (done_guard, forwarder_exited) = ForwarderDoneGuard::new();
        let mut tasks = tokio::task::JoinSet::new();
        let tx = h.sender().clone();
        let rx = Arc::clone(&h.rx);
        let metrics = Arc::clone(&h.metrics);
        let closed = Arc::clone(&h.closed);
        let notify = Arc::clone(&h.lifecycle_notify);
        tasks.spawn(async move {
            let _done = done_guard;
            let source = &wire;
            run_client_datagram_forwarder(
                move || async move { source.lock().await.recv().await },
                tx,
                rx,
                metrics,
                1 << 22,
                closed,
                notify,
            )
            .await;
            ("forwarder", 0)
        });
        let (release_reader, reader_gate) = tokio::sync::oneshot::channel();
        let (ack, mut acknowledged) = tokio::sync::oneshot::channel();
        let state = h.read_state();
        tasks.spawn(async move {
            timeout(TEARDOWN_BOUND, reader_gate)
                .await
                .expect("reader gate deadline")
                .expect("reader gate sender");
            let batch = timeout(TEARDOWN_BOUND, state.read_batch(32))
                .await
                .expect("reader EOF deadline");
            let delivered = batch.map_or(0, |items| items.len());
            if delivered > 0 {
                let _ = ack.send(delivered);
            }
            ("reader", delivered)
        });

        let enqueued = timeout(TEARDOWN_BOUND, async {
            while h.metrics.datagrams_in.load(Ordering::Relaxed) < 64 {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let not_acknowledged = matches!(
            acknowledged.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        );
        let callback = AtomicBool::new(false);
        let settled = timeout(
            TEARDOWN_BOUND,
            settle_client_receive_accounting_after_close(
                &h.rx,
                &h.metrics,
                &h.closed,
                &h.lifecycle_notify,
                forwarder_exited,
                || callback.store(true, Ordering::Relaxed),
            ),
        )
        .await;
        let released = release_reader.send(());
        let results = join_close_test_tasks(&mut tasks).await;

        // Assert only after releasing the gate and joining all owned tasks.
        enqueued.expect("64 items reached the queue");
        assert!(
            not_acknowledged,
            "enqueue must not acknowledge a held reader"
        );
        settled.expect("close must settle with the reader held outside its lock");
        released.expect("reader gate must remain live through close");
        let results = results.expect("all test tasks joined cleanly");
        assert!(callback.load(Ordering::Relaxed));
        h.assert_queued_bytes_settles_to(0).await;
        let delivered = results
            .iter()
            .find(|(role, _)| *role == "reader")
            .expect("reader result")
            .1;
        assert_eq!(
            delivered, 0,
            "close discards queued ingress before reader delivery"
        );
    }

    /// The same teardown while the forwarder is actively delivering onto a
    /// non-full channel with a reader parked on it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_close_while_the_forwarder_is_actively_delivering_settles_cleanly() {
        let h =
            DatagramTestHarness::new("batch-active-close", CLIENT_DATAGRAM_RECV_CAPACITY, 1 << 22);
        let (wire_tx, wire_rx) = mpsc::channel::<bytes::Bytes>(8);
        let wire = Arc::new(TokioMutex::new(wire_rx));

        let (done_guard, forwarder_exited) = ForwarderDoneGuard::new();
        let mut tasks = tokio::task::JoinSet::new();
        let deadline = tokio::time::Instant::now() + TEARDOWN_BOUND;
        let forwarder = {
            let tx = h.sender().clone();
            let rx = Arc::clone(&h.rx);
            let metrics = Arc::clone(&h.metrics);
            let closed = Arc::clone(&h.closed);
            let notify = Arc::clone(&h.lifecycle_notify);
            let wire = Arc::clone(&wire);
            tasks.spawn(async move {
                let _done = done_guard;
                let source = &wire;
                run_client_datagram_forwarder(
                    move || async move { source.lock().await.recv().await },
                    tx,
                    rx,
                    metrics,
                    1 << 22,
                    closed,
                    notify,
                )
                .await;
                ("forwarder", 0)
            })
        };

        let feeder_closed = Arc::clone(&h.closed);
        let feeder_notify = Arc::clone(&h.lifecycle_notify);
        let feeder = tasks.spawn(async move {
            let mut sent = 0usize;
            loop {
                let notified = feeder_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if feeder_closed.load(Ordering::Acquire) {
                    break;
                }
                // Close interrupts even a send parked on the full mock wire.
                let result = tokio::select! {
                    biased;
                    _ = notified => continue,
                    result = tokio::time::timeout_at(deadline, wire_tx.send(payload(sent as u8))) => result,
                };
                match result {
                    Ok(Ok(())) => sent += 1,
                    Ok(Err(_)) if feeder_closed.load(Ordering::Acquire) => break,
                    Ok(Err(_)) => panic!("wire disconnected before close"),
                    Err(_) => panic!("active feeder exceeded its absolute deadline"),
                }
            }
            ("feeder", sent)
        });

        let (acknowledge, acknowledged) = tokio::sync::oneshot::channel();
        {
            let state = h.read_state();
            tasks.spawn(async move {
                let mut seen = 0usize;
                let mut acknowledge = Some(acknowledge);
                while let Some(batch) = tokio::time::timeout_at(deadline, state.read_batch(32))
                    .await
                    .expect("active reader exceeded its absolute deadline")
                {
                    assert!(!batch.is_empty(), "read_batch must deliver data or EOF");
                    seen += batch.len();
                    if let Some(acknowledge) = acknowledge.take() {
                        let _ = acknowledge.send(seen);
                    }
                }
                ("reader", seen)
            });
        }

        // Only the reader can establish that real delivery has begun. The
        // source cannot naturally exhaust before we initiate close.
        let first_delivery = tokio::time::timeout_at(deadline, acknowledged).await;
        let source_live = !feeder.is_finished() && !forwarder.is_finished();

        let closed_callback = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&closed_callback);
        let settled = timeout(
            TEARDOWN_BOUND,
            settle_client_receive_accounting_after_close(
                &h.rx,
                &h.metrics,
                &h.closed,
                &h.lifecycle_notify,
                forwarder_exited,
                move || flag.store(true, Ordering::Relaxed),
            ),
        )
        .await;
        let results = join_close_test_tasks(&mut tasks).await;

        // All owned tasks have been joined (or aborted and joined on timeout)
        // before any parent assertion, including a missing acknowledgement.
        let first_delivery = first_delivery
            .expect("reader acknowledgement deadline")
            .expect("reader must acknowledge a nonempty batch");
        assert!(first_delivery > 0);
        assert!(
            source_live,
            "feeder and forwarder must remain live until close"
        );
        settled.expect("teardown is bounded while delivery is in flight");
        let results = results.expect("forwarder, feeder and reader settle cleanly");
        let delivered = results
            .iter()
            .find(|(role, _)| *role == "reader")
            .expect("reader EOF result")
            .1;
        assert!(delivered > 0, "the test must observe real delivery");
        assert!(closed_callback.load(Ordering::Relaxed));
        h.assert_queued_bytes_settles_to(0).await;
    }

    /// The forwarder's own exit-refund: whatever it charged but could not hand
    /// over comes back, without any terminal task running at all.
    ///
    /// This is the strict falsifier for both the interruptible enqueue (an
    /// uninterruptible `send().await` on the full channel never returns, so the
    /// forwarder never exits) and the forwarder's self-drain (without it the
    /// four datagrams left in the channel strand their reservation).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_forwarder_refunds_everything_it_charged_on_its_own_exit() {
        let h = DatagramTestHarness::new("batch-forwarder-refund", 4, 1 << 20);
        let wire = Arc::new(TokioMutex::new({
            let (wire_tx, wire_rx) = mpsc::channel::<bytes::Bytes>(16);
            for tag in 0..12u8 {
                wire_tx.try_send(payload(tag)).expect("wire slot");
            }
            drop(wire_tx);
            wire_rx
        }));

        let tx = h.sender().clone();
        let rx = Arc::clone(&h.rx);
        let metrics = Arc::clone(&h.metrics);
        let closed = Arc::clone(&h.closed);
        let notify = Arc::clone(&h.lifecycle_notify);
        let forwarder = tokio::spawn(async move {
            let source = &wire;
            run_client_datagram_forwarder(
                move || async move { source.lock().await.recv().await },
                tx,
                rx,
                metrics,
                1 << 20,
                closed,
                notify,
            )
            .await;
        });

        // Wedge it on a full 4-slot channel, then close with no reader and no
        // terminal drain: only the forwarder's own exit path can settle this.
        let deadline = tokio::time::Instant::now() + TEARDOWN_BOUND;
        while h.queued_bytes() < 5 * PAYLOAD as u64 {
            assert!(tokio::time::Instant::now() < deadline, "never filled");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        mark_client_closed_and_notify(&h.closed, &h.lifecycle_notify);

        timeout(TEARDOWN_BOUND, forwarder)
            .await
            .expect("the forwarder exits on close")
            .expect("forwarder task");
        assert_eq!(
            h.queued_bytes(),
            0,
            "the forwarder's own drain settles the queue"
        );
    }

    /// A clean end of connection is not a close. When the forwarder runs its
    /// source to exhaustion with datagrams still queued and the sticky flag
    /// still false, a reader is entitled to every one of them: the forwarder's
    /// exit must not drain them away. Only the disconnect-driven EOF follows.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_clean_connection_end_delivers_the_remainder_instead_of_discarding_it() {
        let mut h =
            DatagramTestHarness::new("batch-clean-eof", CLIENT_DATAGRAM_RECV_CAPACITY, 1 << 20);
        let queued = 40usize;
        let wire = Arc::new(TokioMutex::new({
            let (wire_tx, wire_rx) = mpsc::channel::<bytes::Bytes>(queued);
            for tag in 0..queued {
                wire_tx.try_send(payload(tag as u8)).expect("wire slot");
            }
            // Dropping the wire sender is what makes the source run dry, which
            // is how a cleanly ended connection reaches the forwarder.
            drop(wire_tx);
            wire_rx
        }));

        let tx = h.sender().clone();
        let rx = Arc::clone(&h.rx);
        let metrics = Arc::clone(&h.metrics);
        let closed = Arc::clone(&h.closed);
        let notify = Arc::clone(&h.lifecycle_notify);
        let forwarder = tokio::spawn(async move {
            let source = &wire;
            run_client_datagram_forwarder(
                move || async move { source.lock().await.recv().await },
                tx,
                rx,
                metrics,
                1 << 20,
                closed,
                notify,
            )
            .await;
        });
        timeout(TEARDOWN_BOUND, forwarder)
            .await
            .expect("the forwarder finishes when its source runs dry")
            .expect("forwarder task");

        // No close happened, so nothing may have been discarded.
        assert!(!h.closed.load(Ordering::Acquire), "this is not a close");
        h.close_senders();

        let mut delivered = Vec::new();
        while let Some(batch) = timeout(TEARDOWN_BOUND, h.read_state().read_batch(16))
            .await
            .expect("bounded")
        {
            delivered.extend(batch);
        }
        assert_eq!(
            delivered.len(),
            queued,
            "every datagram the forwarder accepted must still be deliverable"
        );
        for (index, item) in delivered.iter().enumerate() {
            assert_eq!(item, &payload(index as u8), "and in order");
        }
        assert_eq!(h.queued_bytes(), 0, "and their bytes settle on delivery");
    }

    /// A oneshot, not a notify: the guard fires even if the waiter registers
    /// after the forwarder has already finished, so there is no lost wake.
    #[tokio::test(flavor = "current_thread")]
    async fn the_forwarder_done_signal_cannot_be_lost() {
        let (guard, exited) = ForwarderDoneGuard::new();
        drop(guard);
        assert!(timeout(BOUND, exited).await.expect("bounded").is_ok());
    }

    /// The signal fires on panic unwind too, which is what makes the bounded
    /// wait panic insurance rather than a hang.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_forwarder_done_signal_fires_on_panic_unwind() {
        let (guard, exited) = ForwarderDoneGuard::new();
        let panicked = tokio::spawn(async move {
            let _guard = guard;
            panic!("forwarder body panicked");
        });
        assert!(timeout(BOUND, exited).await.expect("bounded").is_ok());
        assert!(panicked.await.is_err());
    }

    /// The napi read lanes both go through one routine, so `read_one` is the
    /// max=1 extraction over `read_batch` and shares its close path.
    #[tokio::test(flavor = "current_thread")]
    async fn the_single_read_lane_is_the_max_one_extraction() {
        let h = DatagramTestHarness::new("batch-single-lane", 8, 1 << 20);
        h.charge_and_enqueue(payload(1));
        h.charge_and_enqueue(payload(2));

        let one = timeout(BOUND, h.read_state().read_one())
            .await
            .expect("bounded")
            .expect("one item");
        assert_eq!(one, payload(1));
        assert_eq!(
            h.queued_bytes(),
            PAYLOAD as u64,
            "the single lane takes exactly one item's bytes"
        );
    }

    /// Binds a loopback client endpoint, connects it to a fresh server, and
    /// returns the connection with the client's local port and the server side.
    async fn loopback_client_connection() -> (
        wtransport::Connection,
        super::ClientEndpoint,
        u16,
        tokio::task::JoinHandle<(
            wtransport::Endpoint<wtransport::endpoint::endpoint_side::Server>,
            wtransport::Connection,
        )>,
    ) {
        use wtransport::{ClientConfig, Endpoint, Identity, ServerConfig};
        let identity = Identity::self_signed(["localhost", "127.0.0.1"]).expect("identity");
        let server = Endpoint::server(
            ServerConfig::builder()
                .with_bind_address(([127, 0, 0, 1], 0).into())
                .with_identity(identity)
                .build(),
        )
        .expect("server endpoint");
        let server_port = server.local_addr().expect("server addr").port();
        let accepted = tokio::spawn(async move {
            let request = server.accept().await.await.expect("incoming");
            let session = request.accept().await.expect("session");
            (server, session)
        });
        let client = Endpoint::client(
            ClientConfig::builder()
                .with_bind_address(([127, 0, 0, 1], 0).into())
                .with_no_cert_validation()
                .build(),
        )
        .expect("client endpoint");
        let client_port = client.local_addr().expect("client addr").port();
        let conn = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            client.connect(format!("https://127.0.0.1:{server_port}")),
        )
        .await
        .expect("connect in time")
        .expect("connect");
        (conn, client, client_port, accepted)
    }

    /// Whether the UDP port is free again, polled until `deadline`.
    async fn udp_port_released(port: u16, deadline: std::time::Duration) -> bool {
        let until = tokio::time::Instant::now() + deadline;
        loop {
            if std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok() {
                return true;
            }
            if tokio::time::Instant::now() >= until {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// The session close path, minus the napi handle: the connection is
    /// recorded as closing, the session is closed, and every other holder lets
    /// go. Nothing else touches the closing registry afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_recorded_close_lets_go_of_the_client_socket_without_a_later_close_or_flush() {
        let (conn, endpoint, port, accepted) = loopback_client_connection().await;
        let _server = accepted.await.expect("accept task");
        super::note_closing_connection(&conn, Some(&Arc::new(endpoint)));
        conn.close_session(0, "");
        drop(conn);
        assert!(
            udp_port_released(port, std::time::Duration::from_secs(5)).await,
            "the closing registry still holds the client socket on port {port}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_flush_returns_once_the_close_is_out_rather_than_at_the_age_limit() {
        let (conn, endpoint, _port, accepted) = loopback_client_connection().await;
        let _server = accepted.await.expect("accept task");
        super::note_closing_connection(&conn, Some(&Arc::new(endpoint)));
        conn.close_session(0, "");
        let started = std::time::Instant::now();
        let left = tokio::task::spawn_blocking(|| {
            super::wait_until_drained(
                super::prune_closing_connections,
                super::CLOSE_IN_FLIGHT_LIMIT,
            )
        })
        .await
        .expect("flush");
        assert_eq!(left, 0);
        assert!(
            started.elapsed() < super::CLOSE_IN_FLIGHT_LIMIT / 2,
            "the flush waited {:?}, as if the close were never seen to go out",
            started.elapsed()
        );
    }
}

//! Server session incoming stream discard draining helpers.

use super::*;

/// How long the queued-handle phase waits for the next already-accepted stream
/// before concluding the mode-switch window is drained.
pub(super) const STREAM_DISCARD_QUEUE_IDLE: Duration = Duration::from_millis(100);
/// Poll interval for the native direct-consume wait phase.
const STREAM_DISCARD_POLL: Duration = Duration::from_millis(50);

/// Delivery accounting for one bounded native stream drain.
///
/// The count is the evidence the caller asked for, so it is never replaced by
/// an error: stream failures are counted separately and the first error is
/// carried alongside as diagnostic metadata.
#[derive(Default)]
pub(crate) struct StreamDiscardOutcome {
    pub completed: u64,
    pub errored: u64,
    pub timed_out: bool,
    pub diagnostic: Option<String>,
}

impl StreamDiscardOutcome {
    fn observe_error(&mut self, error: String) {
        self.errored = self.errored.saturating_add(1);
        if self.diagnostic.is_none() {
            self.diagnostic = Some(error);
        }
    }
}

/// A connection-close race ends the drain but is not a drain failure: no more
/// streams can arrive, so the count collected so far is the final answer.
pub(super) fn discard_error_is_terminal(error: &str) -> bool {
    error.starts_with("E_SESSION_CLOSED")
}

/// Close and reset races are expected while a black-hole drain runs against a
/// peer that is tearing down. Anything else is worth a stderr note.
pub(super) fn discard_error_is_expected(error: &str) -> bool {
    discard_error_is_terminal(error) || error.starts_with("E_STREAM_RESET")
}

/// Accounting sink for a drain. Implemented by the session-owned discard state;
/// the indirection keeps the drain loops unit-testable without a live session.
pub(crate) trait StreamDiscardSink {
    fn record(&self, result: std::result::Result<(), String>);
    fn completed(&self) -> u64;
    fn error(&self) -> Option<String>;
    fn is_closed(&self) -> bool;
}

impl StreamDiscardSink for session_registry::StreamDiscardState {
    fn record(&self, result: std::result::Result<(), String>) {
        session_registry::StreamDiscardState::record(self, result);
    }

    fn completed(&self) -> u64 {
        session_registry::StreamDiscardState::completed(self)
    }

    fn error(&self) -> Option<String> {
        session_registry::StreamDiscardState::error(self)
    }

    fn is_closed(&self) -> bool {
        session_registry::StreamDiscardState::is_closed(self)
    }
}

/// A stream that can be consumed to EOF without materializing payload bytes.
pub(crate) trait DiscardableStream {
    fn discard_stream(
        &mut self,
        scratch: &mut [u8],
    ) -> impl std::future::Future<Output = std::result::Result<(), String>> + Send;
}

impl DiscardableStream for ClientBidiStreamHandle {
    fn discard_stream(
        &mut self,
        scratch: &mut [u8],
    ) -> impl std::future::Future<Output = std::result::Result<(), String>> + Send {
        self.discard_incoming(scratch)
    }
}

impl DiscardableStream for ClientUniRecvHandle {
    fn discard_stream(
        &mut self,
        scratch: &mut [u8],
    ) -> impl std::future::Future<Output = std::result::Result<(), String>> + Send {
        self.discard_incoming(scratch)
    }
}

/// Acquire the accept-queue lock under the caller deadline. A parked JS accept
/// pull holds this lock, so an unbounded wait here would hang the discard
/// promise regardless of the caller timeout.
pub(super) async fn lock_with_deadline<T>(
    lock: &tokio::sync::Mutex<T>,
    deadline: Option<Instant>,
) -> Option<tokio::sync::MutexGuard<'_, T>> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, lock.lock()).await.ok(),
        None => Some(lock.lock().await),
    }
}

/// Drain stream handles already queued at the mode switch. Returns `false` when
/// the drain hit its deadline or a connection-close race, meaning there is no
/// point waiting for further native direct streams.
pub(super) async fn drain_queued_discard_streams<T, S>(
    rx: &mut tokio::sync::mpsc::Receiver<Box<T>>,
    state: &S,
    deadline: Option<Instant>,
    outcome: &mut StreamDiscardOutcome,
) -> bool
where
    T: DiscardableStream,
    S: StreamDiscardSink,
{
    let mut scratch = None;
    loop {
        let wait = match deadline {
            Some(deadline) => {
                let now = Instant::now();
                if now >= deadline {
                    outcome.timed_out = true;
                    return false;
                }
                (deadline - now).min(STREAM_DISCARD_QUEUE_IDLE)
            }
            None => STREAM_DISCARD_QUEUE_IDLE,
        };
        let Ok(next) = tokio::time::timeout(wait, rx.recv()).await else {
            // Either the queue went idle (mode-switch window drained) or the
            // caller deadline cut the wait short.
            outcome.timed_out = deadline.is_some_and(|deadline| Instant::now() >= deadline);
            return !outcome.timed_out;
        };
        let Some(mut stream) = next else {
            return true;
        };
        let scratch = scratch
            .get_or_insert_with(|| vec![0u8; crate::client_stream::STREAM_READ_BUFFER_BYTES]);
        let drain = stream.discard_stream(scratch);
        let result = if let Some(deadline) = deadline {
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => {
                    outcome.timed_out = true;
                    return false;
                }
                result = drain => result,
            }
        } else {
            drain.await
        };
        state.record(result.clone());
        if let Err(error) = result {
            let terminal = discard_error_is_terminal(&error);
            outcome.observe_error(error);
            if terminal {
                return false;
            }
        }
    }
}

/// Wait for native direct-consume state until the session closes or the
/// bounded deadline expires. The completed count is authoritative; an error
/// recorded by the accept loop never ends the wait or replaces the count.
pub(super) async fn wait_for_stream_discard<S: StreamDiscardSink>(
    state: &S,
    deadline: Option<Instant>,
    outcome: &mut StreamDiscardOutcome,
) {
    loop {
        outcome.completed = state.completed();
        if outcome.diagnostic.is_none() {
            outcome.diagnostic = state.error();
        }
        if state.is_closed() {
            return;
        }
        match deadline {
            Some(deadline) => {
                let now = Instant::now();
                if now >= deadline {
                    outcome.timed_out = true;
                    return;
                }
                let poll = (deadline - now).min(STREAM_DISCARD_POLL);
                tokio::time::sleep(poll).await;
            }
            None => tokio::time::sleep(STREAM_DISCARD_POLL).await,
        }
    }
}

/// Project a drain outcome onto the N-API contract (`number | null`). `None`
/// means the drain saw nothing at all; every other case reports the delivered
/// count, including close races and deadline expiry.
pub(super) fn finish_stream_discard(kind: &str, outcome: StreamDiscardOutcome) -> Option<u64> {
    if let Some(error) = outcome.diagnostic.as_deref() {
        if !discard_error_is_expected(error) {
            eprintln!(
                "webtransport-native: {} discard completed {} stream(s) with {} error(s); first: {}",
                kind, outcome.completed, outcome.errored, error
            );
        }
    }
    if outcome.completed == 0
        && outcome.errored == 0
        && !outcome.timed_out
        && outcome.diagnostic.is_none()
    {
        None
    } else {
        Some(outcome.completed)
    }
}

pub(super) async fn discard_streams_for_session<T, S>(
    kind: &str,
    accept_rx: Arc<tokio::sync::Mutex<tokio::sync::mpsc::Receiver<Box<T>>>>,
    state: S,
    deadline: Option<Instant>,
) -> Option<u64>
where
    T: DiscardableStream,
    S: StreamDiscardSink,
{
    let mut outcome = StreamDiscardOutcome::default();
    match lock_with_deadline(&accept_rx, deadline).await {
        Some(mut rx) => {
            let keep_waiting =
                drain_queued_discard_streams(&mut rx, &state, deadline, &mut outcome).await;
            // The accept queue is empty after the mode-switch window. Do not
            // retain the guard (or a scratch allocation) while waiting for
            // native direct streams.
            drop(rx);
            if keep_waiting {
                wait_for_stream_discard(&state, deadline, &mut outcome).await;
            } else {
                outcome.completed = state.completed();
            }
        }
        None => {
            // A parked accept pull still owns the queue; report what the accept
            // loop consumed directly rather than hanging past the deadline.
            outcome.timed_out = true;
            outcome.completed = state.completed();
        }
    }
    finish_stream_discard(kind, outcome)
}

/// Consume accepted bidi streams without materializing N-API stream handles.
/// Native direct mode drains future streams in the QUIC accept loop; only
/// handles already queued at the mode switch cross this function.
pub(crate) async fn discard_bidi_streams_for_session(
    id: &str,
    timeout: Option<Duration>,
) -> Result<Option<u64>> {
    let deadline = timeout.map(|limit| Instant::now() + limit);
    let Some(state) = session_registry::enable_bidi_discard(id) else {
        return Ok(None);
    };
    let Some((bidi_rx, _, _, _)) = session_registry::get_stream_accept_state(id) else {
        return Ok(None);
    };
    Ok(discard_streams_for_session("bidi", bidi_rx, state, deadline).await)
}

/// Consume accepted uni streams without crossing the N-API wrapper boundary.
pub(crate) async fn discard_uni_streams_for_session(
    id: &str,
    timeout: Option<Duration>,
) -> Result<Option<u64>> {
    let deadline = timeout.map(|limit| Instant::now() + limit);
    let Some(state) = session_registry::enable_uni_discard(id) else {
        return Ok(None);
    };
    let Some((_, uni_rx, _, _)) = session_registry::get_stream_accept_state(id) else {
        return Ok(None);
    };
    Ok(discard_streams_for_session("uni", uni_rx, state, deadline).await)
}

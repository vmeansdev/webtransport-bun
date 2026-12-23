//! Server session stream creation, acceptance, and probe operations.

use super::*;
use crate::stream_open_wait::open_within;

// The writer can observe session loss before the registry drops this
// entry. Subscribe before checking the sticky flag, including while
// waiting for a place in the stream creation channel.
async fn while_stream_session_open<T>(
    sm: &SessionMetrics,
    operation: impl std::future::Future<Output = WtResult<T>>,
) -> WtResult<T> {
    let closing = sm.lifecycle.closing();
    if sm.lifecycle.is_closed() {
        return Err(WtError::exact("E_SESSION_CLOSED"));
    }
    tokio::select! {
        biased;
        _=closing=>Err(WtError::exact("E_SESSION_CLOSED")),
        result=operation=> result,
    }
}

async fn request_stream<T>(
    sessions: &SessionRegistry,
    id: &str,
    tx: tokio::sync::mpsc::Sender<session_registry::CreateRequest<T>>,
    attempt: session_registry::OpenAttempt,
) -> WtResult<T> {
    let closed = || WtError::exact("E_SESSION_CLOSED");
    let sm = sessions.get_session_metrics(id).ok_or_else(closed)?;
    let (reply, response) = tokio::sync::oneshot::channel();
    while_stream_session_open(&sm, async {
        tx.send(session_registry::CreateRequest { reply, attempt })
            .await
            .map_err(|_| closed())
    })
    .await?;
    // Once submitted, consume the response even if closing. Dropping
    // the reply channel would report a spurious delivery failure.
    let result = crate::queued_reply::queued_reply(&tx, response)
        .await
        .ok_or_else(closed)?;
    if sm.lifecycle.is_closed() {
        return Err(closed());
    }
    result
}

pub async fn create_bidi_stream_for_session(
    sessions: &SessionRegistry,
    id: &str,
    attempt: session_registry::OpenAttempt,
) -> WtResult<BidiStream> {
    let Some(session_registry::SessionHandles {
        metrics,
        create_bi_tx,
        ..
    }) = sessions.get(id)
    else {
        return Err(WtError::exact("E_SESSION_CLOSED"));
    };
    let start = std::time::Instant::now();
    let result = request_stream(sessions, id, create_bi_tx, attempt).await;
    if let Ok(stream) = &result {
        metrics.stream_open_histogram.observe(start.elapsed());
        // From here the handle is the application's to finish.
        stream.mark_delivered();
    }
    result
}

/// A concurrent accept or discard can hold the queue while this pull parks.
/// Observe the same lifecycle signal during both acquisition and receive.
async fn accept_while_live<T>(
    rx: &tokio::sync::Mutex<tokio::sync::mpsc::Receiver<Box<T>>>,
    closed: &std::sync::atomic::AtomicBool,
    notify: &Notify,
) -> Option<Box<T>> {
    let closing = async {
        loop {
            // Create the listener before checking the flag: notify_waiters
            // remembers a close since creation even before the first poll.
            let wake = notify.notified();
            if closed.load(Ordering::Acquire) {
                return;
            }
            wake.await;
        }
    };
    tokio::select! {
        biased;
        _ = closing => None,
        stream = async { rx.lock().await.recv().await } => stream.filter(|_| !closed.load(Ordering::Acquire)),
    }
}

pub async fn accept_bidi_stream_for_session(
    sessions: &SessionRegistry,
    id: &str,
) -> WtResult<Option<BidiStream>> {
    let Some(session_registry::StreamAcceptState {
        bidi_rx,
        closed: lifecycle_closed,
        closed_notify: lifecycle_notify,
        ..
    }) = sessions.get_stream_accept_state(id)
    else {
        return Ok(None);
    };
    Ok(
        accept_while_live(&bidi_rx, &lifecycle_closed, &lifecycle_notify)
            .await
            .map(|stream| {
                stream.mark_delivered();
                *stream
            }),
    )
}

/// Handle one ordered bidi probe without materializing an N-API stream object.
/// The load/evidence harness calls this only for the two protocol probes that
/// precede its steady-state stream workload.
pub async fn handle_bidi_probe_for_session(sessions: &SessionRegistry, id: &str) -> WtResult<bool> {
    let Some(stream) = accept_bidi_stream_for_session(sessions, id).await? else {
        return Ok(false);
    };
    stream.handle_native_probe().await?;
    Ok(true)
}

pub async fn create_uni_stream_for_session(
    sessions: &SessionRegistry,
    id: &str,
    attempt: session_registry::OpenAttempt,
) -> WtResult<UniSendStream> {
    let Some(session_registry::SessionHandles {
        metrics,
        create_uni_tx,
        ..
    }) = sessions.get(id)
    else {
        return Err(WtError::exact("E_SESSION_CLOSED"));
    };
    let start = std::time::Instant::now();
    let result = request_stream(sessions, id, create_uni_tx, attempt).await;
    if let Ok(stream) = &result {
        metrics.stream_open_histogram.observe(start.elapsed());
        // From here the handle is the application's to finish.
        stream.mark_delivered();
    }
    result
}

pub async fn accept_uni_stream_for_session(
    sessions: &SessionRegistry,
    id: &str,
) -> WtResult<Option<UniRecvStream>> {
    let Some(session_registry::StreamAcceptState {
        uni_rx,
        closed: lifecycle_closed,
        closed_notify: lifecycle_notify,
        ..
    }) = sessions.get_stream_accept_state(id)
    else {
        return Ok(None);
    };
    Ok(
        accept_while_live(&uni_rx, &lifecycle_closed, &lifecycle_notify)
            .await
            .map(|stream| {
                stream.mark_delivered();
                *stream
            }),
    )
}

/// Handle one ordered uni probe without crossing the N-API stream-wrapper
/// boundary. The return value is `0` when no stream was accepted, `1` when an
/// incoming probe was handled, and `2` when it also emitted the uni echo.
pub async fn handle_uni_probe_for_session(sessions: &SessionRegistry, id: &str) -> WtResult<u32> {
    let Some(stream) = accept_uni_stream_for_session(sessions, id).await? else {
        return Ok(0);
    };
    let payload = stream.read_native_probe().await?;
    let result = if payload.starts_with(b"probe:uni-echo:") {
        let send =
            create_uni_stream_for_session(sessions, id, session_registry::OpenAttempt::First)
                .await?;
        send.write_bytes(payload).await?;
        send.finish_wait_inner().await?;
        send.dispose();
        2
    } else {
        let _ = stream.stop_sending(0);
        1
    };
    stream.dispose();
    Ok(result)
}

/// [`create_bidi_stream_for_session`], waiting for a stream slot or the
/// peer's credit for up to `timeout_ms`.
pub async fn open_bidi_stream_within(
    sessions: &SessionRegistry,
    id: Arc<str>,
    timeout_ms: u32,
    attempt: session_registry::OpenAttempt,
) -> WtResult<BidiStream> {
    open_within(
        timeout_ms,
        attempt,
        |attempt| create_bidi_stream_for_session(sessions, &id, attempt),
        || |deadline| wait_for_slot(sessions, &id, deadline, StreamKind::Bidi),
    )
    .await
}

/// [`create_uni_stream_for_session`], waiting as [`open_bidi_stream_within`]
/// does.
pub async fn open_uni_stream_within(
    sessions: &SessionRegistry,
    id: Arc<str>,
    timeout_ms: u32,
    attempt: session_registry::OpenAttempt,
) -> WtResult<UniSendStream> {
    open_within(
        timeout_ms,
        attempt,
        |attempt| create_uni_stream_for_session(sessions, &id, attempt),
        || |deadline| wait_for_slot(sessions, &id, deadline, StreamKind::Uni),
    )
    .await
}

async fn wait_for_slot(
    sessions: &SessionRegistry,
    id: &Arc<str>,
    deadline: tokio::time::Instant,
    kind: StreamKind,
) -> WtResult<()> {
    let left = deadline.saturating_duration_since(Instant::now());
    let left_ms = u32::try_from(left.as_millis()).unwrap_or(u32::MAX);
    wait_session_stream_capacity(sessions, Arc::clone(id), left_ms, kind).await
}

pub(super) async fn wait_session_stream_capacity(
    sessions: &SessionRegistry,
    id: std::sync::Arc<str>,
    timeout_ms: u32,
    kind: crate::client_stream::StreamKind,
) -> WtResult<()> {
    let sm = sessions
        .get_session_metrics(&id)
        .ok_or_else(|| WtError::exact("E_SESSION_CLOSED"))?;
    while_stream_session_open(
        &sm,
        wait_stream_kind_capacity_with_timeout(timeout_ms, kind, &mut || {
            let metrics = sessions.get(&id)?.metrics;

            let limits = sessions.get_limits(&id)?;
            let notify = sessions.get_stream_capacity_notify(&id)?;
            Some(StreamCapacityView {
                global_active: metrics.streams_active.load(Ordering::Relaxed),
                max_global: limits.max_streams_global,
                bidi_active: sm.streams_bidi_active.load(Ordering::Relaxed),
                uni_active: sm.streams_uni_active.load(Ordering::Relaxed),
                max_bidi: limits.max_streams_per_session_bidi,
                max_uni: limits.max_streams_per_session_uni,
                global_notify: Arc::clone(&metrics.stream_capacity_notify),
                notify,
            })
        }),
    )
    .await
}

//! Server session stream creation, acceptance, and probe operations.

use super::*;

pub(crate) async fn create_bidi_stream_for_session(
    id: &str,
    already_refused: bool,
) -> Result<ClientBidiStreamHandle> {
    let Some((_, _, metrics, _, _, create_bi_tx, _)) = session_registry::get(id) else {
        return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
    };
    let start = std::time::Instant::now();
    let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
    create_bi_tx
        .send(session_registry::CreateRequest {
            reply: resp_tx,
            already_refused,
        })
        .await
        .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?;
    let result = resp_rx
        .await
        .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?
        .map_err(wt_from_upstream_error);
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

pub(crate) async fn accept_bidi_stream_for_session(
    id: &str,
) -> Result<Option<ClientBidiStreamHandle>> {
    let Some((bidi_rx, _, lifecycle_closed, lifecycle_notify)) =
        session_registry::get_stream_accept_state(id)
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
pub(crate) async fn handle_bidi_probe_for_session(id: &str) -> Result<bool> {
    let Some(stream) = accept_bidi_stream_for_session(id).await? else {
        return Ok(false);
    };
    stream.handle_native_probe().await?;
    Ok(true)
}

pub(crate) async fn create_uni_stream_for_session(
    id: &str,
    already_refused: bool,
) -> Result<ClientUniSendHandle> {
    let Some((_, _, metrics, _, _, _, create_uni_tx)) = session_registry::get(id) else {
        return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
    };
    let start = std::time::Instant::now();
    let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
    create_uni_tx
        .send(session_registry::CreateRequest {
            reply: resp_tx,
            already_refused,
        })
        .await
        .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?;
    let result = resp_rx
        .await
        .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?
        .map_err(wt_from_upstream_error);
    if let Ok(stream) = &result {
        metrics.stream_open_histogram.observe(start.elapsed());
        // From here the handle is the application's to finish.
        stream.mark_delivered();
    }
    result
}

pub(crate) async fn accept_uni_stream_for_session(id: &str) -> Result<Option<ClientUniRecvHandle>> {
    let Some((_, uni_rx, lifecycle_closed, lifecycle_notify)) =
        session_registry::get_stream_accept_state(id)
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
pub(crate) async fn handle_uni_probe_for_session(id: &str) -> Result<u32> {
    let Some(stream) = accept_uni_stream_for_session(id).await? else {
        return Ok(0);
    };
    let payload = stream.read_native_probe().await?;
    let result = if payload.starts_with(b"probe:uni-echo:") {
        let send = create_uni_stream_for_session(id, false).await?;
        send.write_bytes(payload).await?;
        send.finish_wait_inner().await?;
        let _ = send.dispose();
        2
    } else {
        let _ = stream.stop_sending(0);
        1
    };
    let _ = stream.dispose();
    Ok(result)
}

pub(crate) async fn wait_session_stream_capacity(
    id: std::sync::Arc<str>,
    timeout_ms: u32,
    kind: &'static str,
) -> Result<()> {
    wait_stream_kind_capacity_with_timeout(timeout_ms, kind, &mut || {
        let (_, _, metrics, _, _, _, _) = session_registry::get(&id)?;
        let sm = session_registry::get_session_metrics(&id)?;
        let limits = session_registry::get_limits(&id)?;
        let notify = session_registry::get_stream_capacity_notify(&id)?;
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
    })
    .await
}

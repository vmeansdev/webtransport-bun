//! Session capacity, datagram, and stream helpers (NAPI-free).
//! NAPI bindings live in `session_napi.rs`. Coverage floors target this module.

use napi::Result;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::Notify;
use tokio::time::{Duration, Instant};

use crate::client_stream::{ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle};
use crate::error::from_upstream_error as wt_from_upstream_error;
use crate::session_registry;
use crate::session_registry::SessionMetrics;

pub(crate) struct StreamCapacityView {
    pub global_active: u64,
    pub max_global: u64,
    pub bidi_active: u64,
    pub uni_active: u64,
    pub max_bidi: u64,
    pub max_uni: u64,
    pub notify: Arc<Notify>,
    pub global_notify: Arc<Notify>,
}

/// Outcome of asking the JS-facing datagram channel for room.
pub(crate) enum DatagramPermit<'a, T> {
    /// A slot is reserved; sending through the permit cannot block or fail.
    Queued(tokio::sync::mpsc::Permit<'a, T>),
    /// The channel is full: the datagram must be dropped, never awaited on.
    Dropped,
    /// The receiving side is gone: the forwarder should stop.
    Closed,
}

/// Takes a channel slot without waiting. A forwarder that awaited a full
/// channel would outlive its connection whenever the app never reads
/// datagrams, so overflow is dropped instead (SPEC "Incoming datagram delivery").
pub(crate) fn reserve_datagram_permit<T>(
    tx: &tokio::sync::mpsc::Sender<T>,
) -> DatagramPermit<'_, T> {
    match tx.try_reserve() {
        Ok(permit) => DatagramPermit::Queued(permit),
        Err(tokio::sync::mpsc::error::TrySendError::Full(())) => DatagramPermit::Dropped,
        Err(tokio::sync::mpsc::error::TrySendError::Closed(())) => DatagramPermit::Closed,
    }
}

/// Pure capacity predicate used by stream-open waiters.
#[cfg(test)]
pub(crate) fn stream_kind_has_capacity(
    kind: &str,
    global_active: u64,
    max_global: u64,
    session_metrics: &SessionMetrics,
    max_bidi: u64,
    max_uni: u64,
) -> bool {
    stream_kind_view_has_capacity(
        kind,
        global_active,
        max_global,
        session_metrics.streams_bidi_active.load(Ordering::Relaxed),
        session_metrics.streams_uni_active.load(Ordering::Relaxed),
        max_bidi,
        max_uni,
    )
}

pub(crate) fn stream_kind_view_has_capacity(
    kind: &str,
    global_active: u64,
    max_global: u64,
    bidi_active: u64,
    uni_active: u64,
    max_bidi: u64,
    max_uni: u64,
) -> bool {
    let global_ok = global_active < max_global;
    let kind_ok = match kind {
        "bidi" => bidi_active < max_bidi,
        "uni" => uni_active < max_uni,
        _ => false,
    };
    global_ok && kind_ok
}

/// Async wait loop shared by `wait_bidi_capacity` / `wait_uni_capacity`.
/// `load` returns `None` when the session is gone (`E_SESSION_CLOSED`). It
/// takes `load` as a trait object so the loop exists once, not once per
/// caller's closure type.
pub(crate) async fn wait_stream_kind_capacity_with_timeout(
    timeout_ms: u32,
    kind: &'static str,
    load: &mut (dyn FnMut() -> Option<StreamCapacityView> + Send),
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
    let closed = || napi::Error::from_reason("E_SESSION_CLOSED");
    let timed_out = || napi::Error::from_reason("E_BACKPRESSURE_TIMEOUT");
    // The session and its owning server keep these notifiers for their
    // lifetime. This first snapshot can already be stale when load returns.
    let signals = load().ok_or_else(closed)?;
    loop {
        // Register both before reading the counters. A guard may be dropped
        // or a provisional reservation rolled back during that read.
        let local = signals.notify.notified();
        let global = signals.global_notify.notified();
        tokio::pin!(local, global);
        local.as_mut().enable();
        global.as_mut().enable();
        let view = load().ok_or_else(closed)?;
        if stream_kind_view_has_capacity(
            kind,
            view.global_active,
            view.max_global,
            view.bidi_active,
            view.uni_active,
            view.max_bidi,
            view.max_uni,
        ) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(timed_out());
        }
        // While locally blocked, only this session can free the necessary
        // slot or end the wait by closing. Recheck both limits on every wake.
        let local_blocked = match kind {
            "bidi" => view.bidi_active >= view.max_bidi,
            "uni" => view.uni_active >= view.max_uni,
            _ => true,
        };
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => return Err(timed_out()),
            _ = local => {},
            _ = global, if !local_blocked => {},
        }
    }
}

pub(crate) fn session_metrics_snapshot_from(
    sm: Option<&SessionMetrics>,
) -> crate::metrics::SessionMetricsSnapshot {
    if let Some(sm) = sm {
        crate::metrics::SessionMetricsSnapshot {
            datagrams_in: sm.datagrams_in.load(Ordering::Relaxed) as f64,
            datagrams_out: sm.datagrams_out.load(Ordering::Relaxed) as f64,
            streams_active: sm.streams_active() as u32,
            queued_bytes: (sm.queued_bytes.load(Ordering::Relaxed)
                + sm.queued_bytes_send.load(Ordering::Relaxed)) as f64,
            stream_write_wait_count: sm.stream_write_wait_count.load(Ordering::Relaxed) as f64,
            stream_write_timeout_count: sm.stream_write_timeout_count.load(Ordering::Relaxed)
                as f64,
            streams_abandoned: Some(sm.streams_abandoned.load(Ordering::Relaxed) as f64),
            datagrams_dropped_outgoing: None,
            datagrams_dropped_incoming: None,
        }
    } else {
        crate::metrics::SessionMetricsSnapshot {
            datagrams_in: 0.0,
            datagrams_out: 0.0,
            streams_active: 0,
            queued_bytes: 0.0,
            stream_write_wait_count: 0.0,
            stream_write_timeout_count: 0.0,
            streams_abandoned: Some(0.0),
            datagrams_dropped_outgoing: None,
            datagrams_dropped_incoming: None,
        }
    }
}

/// What a session handle's `metricsSnapshot()` reports: the metrics block it
/// retained when it was built, so a closed session keeps its last counters
/// after its registry entry is gone; the registry's block when none was
/// retained (a handle built for an unknown or already-removed session).
pub(crate) fn session_metrics_for_handle(
    retained: Option<&Arc<SessionMetrics>>,
    session_id: &str,
) -> crate::metrics::SessionMetricsSnapshot {
    match retained {
        Some(sm) => session_metrics_snapshot_from(Some(sm)),
        None => session_metrics_snapshot_from(
            session_registry::get_session_metrics(session_id).as_deref(),
        ),
    }
}

mod datagrams_park;
mod datagrams_recv;
mod datagrams_send;
mod stream_discard;
mod streams;

#[cfg(test)]
pub(crate) use datagrams_park::send_datagram_for_session;
pub(crate) use datagrams_park::{
    begin_datagram_batch, begin_datagram_send, send_datagram_batch_for_session,
};
#[cfg(test)]
use datagrams_recv::{clamp_batch_max, read_datagram_batch_from_state};
pub(crate) use datagrams_recv::{
    discard_datagram_for_session, discard_datagrams_for_session, read_datagram_batch_for_session,
    read_datagram_for_session,
};
#[cfg(test)]
pub(crate) use datagrams_send::send_datagram_mirror_paced_with;
use datagrams_send::send_refusal_code;
pub(crate) use datagrams_send::{
    send_datagram_mirror_for_owner, send_datagram_mirror_paced_for_owner,
    try_send_datagram_for_session, try_send_datagram_on_state, WOULD_BLOCK,
};
pub(crate) use stream_discard::{
    discard_bidi_streams_for_session, discard_uni_streams_for_session,
};
#[cfg(test)]
use stream_discard::{
    discard_error_is_expected, discard_error_is_terminal, discard_streams_for_session,
    drain_queued_discard_streams, finish_stream_discard, lock_with_deadline,
    wait_for_stream_discard, DiscardableStream, StreamDiscardOutcome, StreamDiscardSink,
    STREAM_DISCARD_QUEUE_IDLE,
};
pub(crate) use streams::*;

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;

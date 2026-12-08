//! Server session datagram send, batch send, and mirror operations.

use super::*;

/// Error code the non-parking send returns when the byte budget cannot fit the
/// payload right now. Not a failure: the caller is expected to fall back to the
/// parking send, which is the only path allowed to wait.
pub(crate) const WOULD_BLOCK: &str = "E_WOULD_BLOCK";

/// Send one datagram without ever waiting.
///
/// This exists because of what an async N-API method costs on the host side:
/// napi-rs backs every promise it hands JavaScript with a ThreadsafeFunction,
/// and a live TSFN is a *reference on the host event loop*. The Rust future
/// finishing is not the same event as that reference being released — the
/// release is queued back to the JS thread — so a per-datagram promise puts one
/// host-loop reference per datagram through a path the addon cannot see or
/// count. A send that has budget needs none of that: quinn's `send_datagram` is
/// synchronous, and the only asynchronous part of the old path was our own
/// capacity wait.
///
/// Returns `None` when the datagram was queued, `Some(WOULD_BLOCK)` when the
/// caller should fall back to the parking send, and `Some(code)` for a real
/// failure. It never rejects and never blocks the JS thread.
pub(crate) fn try_send_datagram_for_session(id: &str, bytes: &[u8]) -> Option<&'static str> {
    let Some(state) = session_registry::get_datagram_send_state(id) else {
        return Some("E_SESSION_CLOSED");
    };
    try_send_datagram_on_state(&state, bytes)
}

/// The whole non-parking send, against an already-resolved session state.
///
/// Split out so the mirror send (`send_datagram_mirror_for_owner`) and the
/// single-datagram binding run the *same* code rather than two implementations
/// tested into agreement: budget check, reservation, quinn call, release and
/// both counters are here once. A one-target mirror is therefore
/// `trySendDatagram` by construction, which is what M-T1 pins.
pub(crate) fn try_send_datagram_on_state(
    state: &session_registry::DatagramSendState,
    bytes: &[u8],
) -> Option<&'static str> {
    let (conn, metrics, sm, limits, datagram_capacity_notify, lifecycle_closed) = state;
    let sz = bytes.len();
    if sz > limits.max_datagram_size {
        return Some("E_QUEUE_FULL");
    }
    if lifecycle_closed.load(Ordering::Acquire) {
        return Some("E_SESSION_CLOSED");
    }
    let sz_u64 = sz as u64;
    if !metrics
        .try_reserve_queued_bytes_with_session(
            &sm.queued_bytes,
            sz_u64,
            limits.max_queued_bytes_global,
            limits.max_queued_bytes_per_session,
        )
        .is_ok()
    {
        return Some(WOULD_BLOCK);
    }
    let start = std::time::Instant::now();
    // Same order as the parking path: the reservation is released whatever the
    // send does, so a failed send cannot strand budget.
    let sent = conn.send_datagram(bytes).is_ok();
    metrics.release_datagram_capacity(&sm.queued_bytes, datagram_capacity_notify, sz_u64);
    if !sent {
        return Some("E_SESSION_CLOSED");
    }
    metrics.datagram_enqueue_histogram.observe(start.elapsed());
    metrics.datagrams_out.fetch_add(1, Ordering::Relaxed);
    sm.datagrams_out.fetch_add(1, Ordering::Relaxed);
    None
}

/// Send one payload to many sessions across one N-API crossing.
///
/// The whole call is this loop. Nothing awaits, so there is no deadline to
/// divide and no way for one slow subscriber to hold the other 9,999: a target
/// with no byte budget right now yields `E_WOULD_BLOCK` in the envelope and the
/// caller retries just that one on the parking send. The peak reservation
/// across the call is **one payload** — reserving `N × len` would be nonsense
/// against a per-session budget and a self-inflicted failure against the global
/// one, which is the park-forever class `5ad0245` fixed.
///
/// `payload` is copied out of JS-owned memory once, before the loop, and shared
/// by reference with every target. `wtransport`'s `send_datagram` borrows and
/// re-frames behind each session's own quarter-stream-id varint, so v1 still
/// pays one framing copy per target; removing that is a separately-landable
/// refinement owed a byte-equality falsifier (design M7).
///
/// Targets are resolved **owner-scoped**: an id belonging to another server in
/// this process reports `E_SESSION_CLOSED` and receives nothing.
///
/// The egress pacer is deliberately **not** reachable from here, whatever
/// `WEBTRANSPORT_PACER_PPS` says. Pacing changes what the envelope's `sent`
/// means — from "quinn took it" to "a schedule accepted it" — and that is the
/// one word this contract sells. A caller that wants the schedule asks for it by
/// name through `send_datagram_mirror_paced_for_owner`, whose envelope reports
/// admission and never says `sent` at all.
pub(crate) fn send_datagram_mirror_for_owner(
    owner_server_id: u64,
    targets: &[String],
    payload: &[u8],
    metrics: &crate::server_metrics::ServerMetrics,
) -> crate::datagram_mirror::MirrorOutcome {
    metrics
        .datagram_mirror_calls
        .fetch_add(1, Ordering::Relaxed);
    // Targets *attempted*, so `attempted - delivered` reads against per-session
    // `datagrams_out`. An over-cap tail is reported, never attempted, so it is
    // not counted here either.
    metrics.datagram_mirror_targets.fetch_add(
        crate::datagram_mirror::split_at_cap(targets.len()) as u64,
        Ordering::Relaxed,
    );
    crate::datagram_mirror::fan_out(targets.len(), |index| {
        let Some(state) =
            session_registry::get_datagram_send_state_for_owner(&targets[index], owner_server_id)
        else {
            return Some("E_SESSION_CLOSED");
        };
        try_send_datagram_on_state(&state, payload)
    })
}

/// Hand one payload and many targets to the egress pacer's schedule.
///
/// The sibling of [`send_datagram_mirror_for_owner`], and deliberately a
/// different function rather than a knob inside it: this one returns
/// **admission**, not delivery. Nothing about a target has been examined when it
/// returns — not existence, not ownership, not byte budget — so the envelope
/// counts targets accepted onto the schedule and the per-target outcomes are
/// reported later, out of band, through the bounded reports ring
/// (`egress_pacer::drain_reports`).
///
/// `None` means the pacer knob is off. The caller turns that into a typed error
/// rather than silently running the inline loop: a caller that asked for the
/// schedule by name and got the burst instead would have no way to tell.
pub(crate) fn send_datagram_mirror_paced_for_owner(
    owner_server_id: u64,
    targets: &[String],
    payload: &[u8],
    metrics: &crate::server_metrics::ServerMetrics,
) -> Option<crate::datagram_mirror::MirrorOutcome> {
    let cfg = crate::egress_pacer::config()?;
    metrics
        .datagram_mirror_paced_calls
        .fetch_add(1, Ordering::Relaxed);
    // Targets *offered to admission*, so `offered - admitted` reconciles against
    // the pacer's own `refusedTargets`. An over-cap tail is reported, never
    // offered, so it is not counted here either.
    metrics.datagram_mirror_paced_targets.fetch_add(
        crate::datagram_mirror::split_at_cap(targets.len()) as u64,
        Ordering::Relaxed,
    );
    Some(crate::egress_pacer::submit(
        cfg,
        owner_server_id,
        targets,
        payload,
    ))
}

pub(crate) async fn send_datagram_for_session(id: &str, bytes: &[u8]) -> Result<()> {
    let Some(state) = session_registry::get_datagram_send_state(id) else {
        return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
    };
    // Counted here rather than at the binding: this function *is* the parking
    // path, so the counter reads as "datagrams that needed an N-API promise",
    // which is the exposure this server has to the host-loop reference class.
    state.1.datagram_sends_async.fetch_add(1, Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_millis(state.3.backpressure_timeout_ms);
    send_datagram_on_state(&state, bytes, deadline).await
}

/// Send up to `DATAGRAM_BATCH_MAX` datagrams across one N-API crossing.
///
/// The session's send state and the backpressure deadline are both resolved
/// once, at entry, and shared by every element: a caller who asked for one call
/// gets one call's worth of patience, where per-element deadlines would let a
/// 256-element batch park for 256 × `backpressure_timeout_ms`.
///
/// `elapsed_ms` extends that guarantee past the 256-element crossing cap. An
/// array longer than the cap becomes several of these calls, and each one would
/// otherwise start a fresh deadline — buying a 1024-element caller four
/// deadlines for the one call it made. The chunker reports how long the call has
/// already run and the deadline is what remains of the budget, so the patience
/// belongs to the call rather than to the crossing. A budget already spent still
/// sends everything that does not have to wait: `reserve_datagram_capacity`
/// tries the reservation before it ever looks at the deadline.
///
/// Reservation
/// stays strictly per element — reserving `sum(len)` against
/// `max_queued_bytes_per_session` would be the park-forever class fixed by
/// `5ad0245`, waiting on a release that can never come whenever a configured
/// budget is smaller than the batch. At N=1 this is the same state lookup, the
/// same deadline expression and the same reservation call as
/// `send_datagram_for_session`, so batch-of-1 is that function.
pub(crate) async fn send_datagram_batch_for_session(
    id: &str,
    prepared: crate::datagram_batch::PreparedBatch,
    elapsed_ms: u64,
) -> crate::datagram_batch::DatagramBatchResult {
    let Some(state) = session_registry::get_datagram_send_state(id) else {
        return crate::datagram_batch::DatagramBatchResult::new(
            0,
            Some("E_SESSION_CLOSED".to_string()),
        );
    };
    // Every element of a batched send rides one N-API promise, so each one is
    // exposed to the host-loop reference class the single-send path counts.
    state
        .1
        .datagram_sends_async
        .fetch_add(prepared.items.len() as u64, Ordering::Relaxed);
    let deadline = Instant::now()
        + Duration::from_millis(state.3.backpressure_timeout_ms.saturating_sub(elapsed_ms));
    crate::datagram_batch::send_prepared(prepared, |bytes| {
        let state = &state;
        async move {
            send_datagram_on_state(state, &bytes, deadline)
                .await
                .map_err(|err| err.reason.clone())
        }
    })
    .await
}

/// One datagram against an already-resolved session state and deadline.
async fn send_datagram_on_state(
    state: &session_registry::DatagramSendState,
    bytes: &[u8],
    deadline: Instant,
) -> Result<()> {
    let (conn, metrics, sm, limits, datagram_capacity_notify, lifecycle_closed) = state;
    let sz = bytes.len();
    if sz > limits.max_datagram_size {
        return Err(napi::Error::from_reason("E_QUEUE_FULL"));
    }
    let sz_u64 = sz as u64;
    session_registry::reserve_datagram_capacity(
        metrics,
        sm,
        datagram_capacity_notify,
        lifecycle_closed,
        limits,
        sz_u64,
        deadline,
    )
    .await
    .map_err(|err| match err {
        session_registry::DatagramCapacityError::Closed => {
            napi::Error::from_reason("E_SESSION_CLOSED")
        }
        session_registry::DatagramCapacityError::Timeout => {
            napi::Error::from_reason("E_BACKPRESSURE_TIMEOUT")
        }
    })?;
    let start = std::time::Instant::now();
    let result = conn
        .send_datagram(bytes)
        .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"));
    metrics.release_datagram_capacity(&sm.queued_bytes, datagram_capacity_notify, sz_u64);
    result?;
    metrics.datagram_enqueue_histogram.observe(start.elapsed());
    metrics.datagrams_out.fetch_add(1, Ordering::Relaxed);
    sm.datagrams_out.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

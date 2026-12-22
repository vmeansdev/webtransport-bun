//! Server session non-parking datagram send and mirror operations.

use super::*;
use crate::engine::EngineRef;

/// Why a datagram was not sent at the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SendRefusal {
    /// No byte budget right now, or sends already waiting. Not a failure: the
    /// caller falls back to the parking send, the only path allowed to wait.
    WouldBlock,
    SessionClosed,
    /// Too large for the session's limit or the path.
    QueueFull,
}

impl SendRefusal {
    /// The code JavaScript sees.
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::WouldBlock => "E_WOULD_BLOCK",
            Self::SessionClosed => "E_SESSION_CLOSED",
            Self::QueueFull => "E_QUEUE_FULL",
        }
    }

    /// A refused transport send: a payload too long for the path is the
    /// caller's, anything else means the session is over.
    pub(super) fn from_transport(error: &wtransport::error::SendDatagramError) -> Self {
        use wtransport::error::SendDatagramError;
        match error {
            SendDatagramError::TooLarge => Self::QueueFull,
            SendDatagramError::NotConnected | SendDatagramError::UnsupportedByPeer => {
                Self::SessionClosed
            }
        }
    }
}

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
/// `Err(WouldBlock)` means the caller should fall back to the parking send;
/// any other refusal is final. It never rejects and never blocks the JS
/// thread.
pub(crate) fn try_send_datagram_for_session(
    sessions: &SessionRegistry,
    id: &str,
    bytes: &[u8],
) -> std::result::Result<(), SendRefusal> {
    let Some(state) = sessions.get_datagram_send_state(id) else {
        return Err(SendRefusal::SessionClosed);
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
) -> std::result::Result<(), SendRefusal> {
    let session_registry::DatagramSendState {
        conn,
        metrics,
        session_metrics: sm,
        limits,
        lifecycle_closed,
    } = state;
    let sz = bytes.len();
    if sz > limits.max_datagram_size {
        return Err(SendRefusal::QueueFull);
    }
    if lifecycle_closed.load(Ordering::Acquire) {
        return Err(SendRefusal::SessionClosed);
    }
    let sz_u64 = sz as u64;
    // Behind a waiting send this one waits too, so it cannot overtake it.
    if !sm.datagram_send_line.is_empty()
        || !metrics
            .try_reserve_queued_bytes_with_session(
                &sm.queued_bytes,
                sz_u64,
                limits.max_queued_bytes_global,
                limits.max_queued_bytes_per_session,
            )
            .is_ok()
    {
        return Err(SendRefusal::WouldBlock);
    }
    let start = std::time::Instant::now();
    // Same order as the parking path: the reservation is released whatever the
    // send does, so a failed send cannot strand budget.
    let sent = conn.send_datagram(bytes);
    metrics.release_datagram_capacity(sm, sz_u64);
    if let Err(error) = sent {
        return Err(SendRefusal::from_transport(&error));
    }
    metrics.datagram_enqueue_histogram.observe(start.elapsed());
    metrics.datagrams_out.fetch_add(1, Ordering::Relaxed);
    sm.datagrams_out.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Send one payload to many sessions across one N-API crossing.
///
/// The whole call is this loop. Nothing awaits, so there is no deadline to
/// divide and no way for one slow subscriber to hold the other 9,999: a target
/// with no byte budget right now yields `WouldBlock` in the envelope and the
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
    sessions: &SessionRegistry,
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
            sessions.get_datagram_send_state_for_owner(&targets[index], owner_server_id)
        else {
            return Err(SendRefusal::SessionClosed);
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
    engine: &EngineRef,
    owner_server_id: u64,
    targets: Vec<String>,
    payload: Vec<u8>,
    metrics: &crate::server_metrics::ServerMetrics,
) -> Option<crate::datagram_mirror::MirrorOutcome> {
    let cfg = crate::egress_pacer::config()?;
    Some(send_datagram_mirror_paced_with(
        engine,
        cfg,
        owner_server_id,
        targets,
        payload,
        metrics,
    ))
}

/// The paced mirror against an explicit configuration. The process resolves
/// the pacer configuration once, so taking it as an argument is what lets the
/// counters and the hand-off be tested in a process whose pacer is off.
pub(crate) fn send_datagram_mirror_paced_with(
    engine: &EngineRef,
    cfg: &crate::egress_pacer::PacerConfig,
    owner_server_id: u64,
    targets: Vec<String>,
    payload: Vec<u8>,
    metrics: &crate::server_metrics::ServerMetrics,
) -> crate::datagram_mirror::MirrorOutcome {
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
    crate::egress_pacer::submit(engine, cfg, owner_server_id, targets, payload)
}

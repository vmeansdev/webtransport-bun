//! Pure protocol limits, deadline, backpressure, and QPACK predicates.

use super::*;

pub(super) fn clamp_varint_to_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Remap an outbound WebTransport application error code onto its QUIC
/// stream-error code per draft §4.4. The image is always < 2^62, so the VarInt
/// conversion never fails; `VarInt::MAX` is an unreachable safety fallback.
pub(super) fn remap_wt_app_error(code: u32) -> VarInt {
    VarInt::from_u64(crate::wt_error::remap_application_error(code)).unwrap_or(VarInt::MAX)
}

/// The application code behind a peer's RESET_STREAM / STOP_SENDING on a WT
/// stream (§4.4 inverse), or `None` for `WT_SESSION_GONE`: the peer's session
/// ended under the stream, which is not a stream error. The session-close
/// sweep reports such a stream as `E_SESSION_CLOSED`, as native does. Any
/// other code outside the WT application range passes through clamped to
/// u32, matching native's `stream_fault::peer_app_code`.
pub(super) fn classify_peer_stream_code(value: u64) -> Option<u32> {
    if value == u64::from(crate::wt_error::WT_SESSION_GONE) {
        return None;
    }
    Some(
        crate::wt_error::unmap_application_error(value)
            .unwrap_or_else(|| clamp_varint_to_u32(value)),
    )
}

/// Default SETTINGS_WT_MAX_SESSIONS (≥ 2 for multi-session proof). JS bridge
/// may override via optional `wtMaxSessions`; otherwise this Rust default applies.
pub(super) const WT_MAX_SESSIONS_DEFAULT: u64 = 2;
/// Hard upper bound for per-connection WT sessions (DoS / resource cap).
pub(super) const WT_MAX_SESSIONS_HARD_CAP: u64 = 256;

/// Credit we grant by capsule when a session is established (all three
/// capsules, on every session, whenever local `wt_max_sessions > 1`). Safari on
/// macOS 26 waits for it before opening any stream; no browser objects to it.
/// The stream limits start at the configured per-session stream caps and are
/// replenished as the peer's streams finish (`RecvFlow`). The data limit is the
/// largest value the draft allows (2^62-1) and stays there: quinn-proto does
/// not expose the final size of a stream the peer resets, so a real data
/// window would drift. Measured in
/// `.scratch/wasm-flow-control/evidence-2026-12-06.md`.
pub(super) const GRANT_MAX_DATA: u64 = (1 << 62) - 1;

/// The initial limits of a true multi-session peer: both sides allow more than
/// one session and the peer announced the draft-13 max-sessions codepoint, so
/// its `WT_INITIAL_MAX_*` SETTINGS are authoritative. The draft-07 codepoint
/// alone does not count: an older build of this engine sends it and never
/// grants credit.
pub(super) fn true_multi_session_limits(
    local_max_sessions: u64,
    peer: &h3::PeerSettings,
) -> Option<crate::flow_control::InitialLimits> {
    (local_max_sessions > 1 && peer.max_sessions_d13 > 1).then_some(
        crate::flow_control::InitialLimits {
            streams_bidi: peer.wt_initial_max_streams_bidi,
            streams_uni: peer.wt_initial_max_streams_uni,
            data: peer.wt_initial_max_data,
        },
    )
}

pub(super) fn clamp_wt_max_sessions(value: u64) -> u64 {
    value.clamp(1, WT_MAX_SESSIONS_HARD_CAP)
}

/// Whether the primary CONNECT session still counts as live.
pub(super) fn primary_wt_session_live(
    established: bool,
    connect_closed: bool,
    has_connect_stream: bool,
) -> bool {
    established && !connect_closed && has_connect_stream
}

/// Client sessions awaiting CONNECT answers contribute a deadline.
pub(super) fn should_track_connect_deadline(established: bool, connect_closed: bool) -> bool {
    !established && !connect_closed
}

/// Pick the sooner of two deadlines (used by `next_timeout_ms`).
pub(super) fn sooner_deadline(current: Option<Instant>, candidate: Instant) -> Option<Instant> {
    Some(match current {
        Some(s) if s <= candidate => s,
        _ => candidate,
    })
}

/// Push a buffered UDP payload only when both a destination and bytes exist.
pub(super) fn push_transmit_if_ready(
    out: &mut Vec<(Vec<u8>, SocketAddr)>,
    buf: Vec<u8>,
    dest: Option<SocketAddr>,
) {
    if let Some(destination) = dest {
        if !buf.is_empty() {
            out.push((buf, destination));
        }
    }
}

/// Backpressure when the byte budget is exhausted and the stream made no
/// progress (still open). Shared by peer-accepted and self-bidi read pumps.
pub(super) fn should_backpressure_zero_progress_read(
    read_limit: usize,
    made_progress: bool,
    outcome_open: bool,
) -> bool {
    read_limit == 0 && !made_progress && outcome_open
}

/// Emit StreamData when there is payload or a FIN/terminal signal.
pub(super) fn should_emit_stream_payload(payload_empty: bool, finished: bool) -> bool {
    !payload_empty || finished
}

/// Emit a self-bidi chunk when bytes arrived or the half finished.
pub(super) fn should_emit_self_bidi_chunk(made_progress: bool, finished: bool) -> bool {
    made_progress || finished
}

/// Convert a soonest-deadline instant into the JS-facing timeout ms value.
pub(super) fn next_timeout_value(now: Instant, soonest: Option<Instant>) -> f64 {
    match soonest {
        Some(t) if t > now => (t - now).as_secs_f64() * 1000.0,
        Some(_) => 0.0,
        None => -1.0,
    }
}

/// Client CONNECT deadline has elapsed without establish/close.
pub(super) fn connect_deadline_expired(
    established: bool,
    connect_closed: bool,
    deadline: Option<Instant>,
    now: Instant,
) -> bool {
    !established && !connect_closed && deadline.is_some_and(|d| d <= now)
}

/// A connection that finished its handshake and has no session left
/// (live or awaiting its answer) is on the grace-period deadline.
pub(super) fn session_less_after_handshake(established: bool, live_sessions: usize) -> bool {
    established && live_sessions == 0
}

/// The grace period of a session-less connection has run out.
pub(super) fn idle_deadline_expired(
    established: bool,
    live_sessions: usize,
    deadline: Option<Instant>,
    now: Instant,
) -> bool {
    session_less_after_handshake(established, live_sessions) && deadline.is_some_and(|d| d <= now)
}

/// Whether an outbound datagram exceeds local and/or negotiated size caps.
pub(super) fn datagram_payload_exceeds_caps(
    payload_len: usize,
    local_limit: usize,
    negotiated: Option<usize>,
) -> bool {
    payload_len > local_limit || negotiated.is_some_and(|max| payload_len > max)
}

/// Stop pumping a stream once it is no longer open or made no progress.
pub(super) fn should_stop_read_batch(outcome_open: bool, made_progress: bool) -> bool {
    !outcome_open || !made_progress
}

/// Wait when a read needs host event slots that are currently unavailable.
pub(super) fn should_wait_for_event_slots(required_slots: usize, has_capacity: bool) -> bool {
    required_slots != 0 && !has_capacity
}

/// The halves `sid` has on our side, as `(send, recv)`: a uni stream has only
/// the half of whichever side opened it. quinn-proto asserts when asked for
/// the other one, so every caller holding a JS-supplied handle must check.
pub(super) fn stream_halves(is_server: bool, sid: StreamId) -> (bool, bool) {
    let local = if is_server {
        Side::Server
    } else {
        Side::Client
    };
    let bidi = sid.dir() == Dir::Bi;
    let opened_locally = sid.initiator() == local;
    (bidi || opened_locally, bidi || !opened_locally)
}

/// Rejected WT bidi streams need their local send half reset as well.
pub(super) fn should_reset_send_on_wt_reject(bidi: bool) -> bool {
    bidi
}

/// SETTINGS_QPACK_BLOCKED_STREAMS = 0 forbids waiting on encoder inserts.
pub(super) fn qpack_blocking_forbidden(max_blocked_streams: u64) -> bool {
    max_blocked_streams == 0
}

/// Record a Blocked header stream, or close the connection when over the
/// advertised SETTINGS_QPACK_BLOCKED_STREAMS cap (including max=0).
/// When `stream_id` is `None` (primary CONNECT not yet indexed), only the
/// max=0 fail-closed check applies.
pub(super) fn note_qpack_header_blocked(
    sessions: &mut HashMap<ConnectionHandle, Session>,
    h: ConnectionHandle,
    stream_id: Option<StreamId>,
) -> Result<(), &'static [u8]> {
    let Some(s) = sessions.get_mut(&h) else {
        return Ok(());
    };
    let max_blocked = s.qpack_decoder.max_blocked_streams();
    if qpack_blocking_forbidden(max_blocked) {
        return Err(b"QPACK blocked streams not permitted");
    }
    let Some(stream_id) = stream_id else {
        return Ok(());
    };
    let max = usize::try_from(max_blocked).unwrap_or(usize::MAX);
    let already = s.qpack_blocked_streams.contains(&stream_id);
    if !already && s.qpack_blocked_streams.len() >= max {
        return Err(b"QPACK blocked stream limit exceeded");
    }
    s.qpack_blocked_streams.insert(stream_id);
    Ok(())
}

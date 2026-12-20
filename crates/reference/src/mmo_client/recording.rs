use super::*;
use crate::latency_probe::{CLASS_ACK, CLASS_RAID, read_stamp};
use std::sync::atomic::Ordering;

#[expect(
    clippy::too_many_arguments,
    reason = "records against the same window state sync_send_window takes, passed through unchanged"
)]
pub(super) fn record_reconnect_failure(
    shared: &Shared,
    shard: Option<&ShardStats>,
    track_schedule: bool,
    active_window: &mut Option<ActiveSendWindow>,
    options: &Options,
    phase_offset: f64,
    severed: bool,
    error: String,
) {
    sync_send_window(
        shared,
        shard,
        track_schedule,
        active_window,
        None,
        options,
        phase_offset,
        severed,
        tokio::time::Instant::now(),
    );
    shared
        .sessions
        .reconnect_err
        .fetch_add(1, Ordering::Relaxed);
    shared.record_error(error);
}

/// Count an unexpected loss in every applicable population. The deliberate
/// disconnect of a severed storm session is not a loss; every other receive
/// failure is, and a survivor failure must remain visible in S-C1 without
/// borrowing a whole-realm counter.
pub(super) fn record_session_loss(
    phase: u8,
    severed: bool,
    shared: &Shared,
    shard: Option<&ShardStats>,
) {
    if severed && (phase == PHASE_STORM || phase == PHASE_SEVER) {
        return;
    }
    shared.sessions.lost.fetch_add(1, Ordering::Relaxed);
    shared.lifetime.record_session_loss();
    if phase_records_steady_drain(phase) {
        shared.steady_drain.record_session_loss();
        if let Some(shard) = shard {
            shard.steady_drain.record_session_loss();
        }
        if phase == PHASE_STEADY {
            shared.steady.record_session_loss();
            if let Some(shard) = shard {
                shard.steady.record_session_loss();
            }
        }
    }
    if phase_records_storm_survivors(phase, severed) {
        shared.storm_survivors.record_session_loss();
        if let Some(shard) = shard {
            shard.storm_survivors.record_session_loss();
        }
    }
}

/// Fold one received datagram into the right counters and the right histogram.
///
/// Split out of the session loop so the classification — which class was this,
/// does the ack carry a usable token, whose clock is the token on — is one
/// place, and so the "record a round trip measured from zero" mistake has to be
/// made deliberately rather than by omission.
pub(super) fn record_arrival(
    payload: &[u8],
    now_ns: u64,
    severed: bool,
    phase: u8,
    shared: &Shared,
    shard: Option<&ShardStats>,
) {
    // Lifetime always; steadyDrain and the survivor window when the phase
    // says so — process-wide first, then this session's shard's copy.
    let steady_drain = phase_records_steady_drain(phase);
    let survivors = phase_records_storm_survivors(phase, severed);
    let windows: [Option<&WindowStats>; 5] = [
        Some(&shared.lifetime),
        steady_drain.then_some(&shared.steady_drain),
        survivors.then_some(&shared.storm_survivors),
        shard.filter(|_| steady_drain).map(|s| &s.steady_drain),
        shard.filter(|_| survivors).map(|s| &s.storm_survivors),
    ];
    let windows = || windows.iter().flatten();
    let Some(stamp) = read_stamp(payload) else {
        windows().for_each(|w| w.record_unstamped());
        return;
    };
    windows().for_each(|w| w.record_class(stamp.class));

    if stamp.class == CLASS_RAID {
        // Publisher and subscriber are two processes on ONE host, so `actual`
        // is a client-clock instant here and the one-way is honest. It is the
        // only one-way this gate can make; the client↔server legs are RTT-only.
        let one_way = now_ns as i64 - stamp.actual_ns as i64;
        windows().for_each(|w| w.one_way.record_signed(one_way));
        return;
    }

    if stamp.class != CLASS_ACK {
        return;
    }
    if stamp.echo_actual_ns == 0 {
        // The server did not reflect. Counted, never recorded: a round trip
        // measured from the epoch is not a small number, it is a wrong one.
        windows().for_each(|w| w.record_ack_unreflected());
        return;
    }
    let rtt = now_ns as i64 - stamp.echo_actual_ns as i64;
    // Equal receive and send readings are valid. The echoed timestamp
    // above distinguishes reflected ACKs from missing timing samples.
    windows().for_each(|w| w.server_hold.record(stamp.hold_ns));
    windows().for_each(|w| w.rtt.record_signed(rtt));
}

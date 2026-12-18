// Frozen instrument (exception, proposal-p4 4.53): the raid payload copy, the
// connection-list clone and the per-target payload clone on every raid
// datagram are part of the measured relay. Spec 3.17 keeps measurement cadence
// and load generation as they are, and changing them would move server CPU and
// phase-boundary timing in sealed comparisons; the WebSocket comparator
// carries its own costs. Expires with the next g6 instrument revision (a new
// campaign baseline), which should forward one shared `Bytes` payload.
use super::*;
use crate::g6_protocol::{
    CLASS_ACTION, CLASS_RAID, CLASS_RAID_JOIN, encode_reflected_ack, read_stamp,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use wtransport::Connection;

pub(super) fn action_ack(
    stamp: &latency_probe::Stamp,
    received_ns: u64,
    send_ns: u64,
) -> [u8; latency_probe::STAMP_BYTES_V3] {
    // The client timestamp is opaque here. Only the two server samples
    // share a monotonic clock, even when both machines report nanoseconds.
    encode_reflected_ack(
        stamp.actual_ns,
        send_ns,
        send_ns.saturating_sub(received_ns),
        stamp.sequence,
    )
}

pub(super) async fn receive_loop(handle: SessionHandle, shared: Arc<SharedState>) {
    loop {
        let datagram = match handle.connection.receive_datagram().await {
            Ok(datagram) => datagram,
            Err(_) => break,
        };
        let now_ns = latency_probe::monotonic_ns();
        if !datagram_allowed(&shared, datagram.len(), now_ns / 1_000_000) {
            continue;
        }
        let mut maybe_forward = None;
        let mut ack = None;
        {
            let mut counters = shared
                .counters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            counters.rx_total += 1;
            let Some(stamp) = read_stamp(datagram.as_ref()) else {
                counters.rx_unstamped += 1;
                continue;
            };
            if !note_class(&mut counters, stamp.class) {
                counters.rx_unstamped += 1;
                continue;
            }
            if stamp.class == CLASS_RAID_JOIN {
                if let Ok(mut kind) = handle.kind.lock() {
                    *kind = SessionKind::Raid;
                }
                continue;
            }
            if stamp.class == CLASS_RAID {
                if let Ok(mut kind) = handle.kind.lock() {
                    *kind = SessionKind::Publisher;
                }
                maybe_forward = Some(datagram.as_ref().to_vec());
            }
            if stamp.class == CLASS_ACTION {
                ack = Some(stamp);
            }
        }
        if let Some(payload) = maybe_forward {
            let targets = shared
                .connections
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            for target in targets {
                if !target.alive.load(Ordering::Relaxed) {
                    continue;
                }
                let kind = target
                    .kind
                    .lock()
                    .map(|value| *value)
                    .unwrap_or(SessionKind::Player);
                if kind != SessionKind::Raid {
                    continue;
                }
                if target.connection.send_datagram(payload.clone()).is_ok() {
                    let mut counters = shared
                        .counters
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    counters.emitter.raid_forwarded += 1;
                } else {
                    let mut counters = shared
                        .counters
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    counters.emitter.send_errors += 1;
                }
            }
            continue;
        }
        if let Some(stamp) = ack {
            let ack = action_ack(&stamp, now_ns, latency_probe::monotonic_ns());
            let sent_ok = handle.connection.send_datagram(ack).is_ok();
            let mut counters = shared
                .counters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            record_action_ack(&mut counters, sent_ok);
        }
    }
    handle.alive.store(false, Ordering::Relaxed);
    release_session_slot(&shared);
}

pub(super) async fn reject_incoming_bidi_streams(connection: Connection, shared: Arc<SharedState>) {
    loop {
        tokio::select! {
            _ = connection.closed() => break,
            accepted = connection.accept_bi() => {
                let Ok((mut send, recv)) = accepted else {
                    break;
                };
                if !admit_stream(&shared, monotonic_ms()) {
                    let _ = send.reset(0u32);
                    recv.stop(0u32);
                    continue;
                }
                let _ = send.reset(0u32);
                recv.stop(0u32);
                release_stream(&shared);
            }
        }
    }
}

pub(super) async fn reject_incoming_uni_streams(connection: Connection, shared: Arc<SharedState>) {
    loop {
        tokio::select! {
            _ = connection.closed() => break,
            accepted = connection.accept_uni() => {
                let Ok(recv) = accepted else {
                    break;
                };
                if !admit_stream(&shared, monotonic_ms()) {
                    recv.stop(0u32);
                    continue;
                }
                recv.stop(0u32);
                release_stream(&shared);
            }
        }
    }
}

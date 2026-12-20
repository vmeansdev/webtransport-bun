use super::latency_probe::{monotonic_ns, read_stamp};
use super::*;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[expect(
    clippy::too_many_arguments,
    reason = "per-datagram accounting across the session's receive counters, kept as borrows on the hot path"
)]
pub(super) fn account(
    datagram: &[u8],
    reader: Option<&String>,
    direct: Option<&deadline::Registration>,
    sent: &mut u64,
    selected: &mut bool,
    duration: Duration,
    start: Instant,
    latency: Option<&LatencyProbe>,
    counters: &Counters,
) {
    if let Some(id) = reader {
        if let Some(reg) = direct {
            *sent = reg.sent();
        }
        if *selected || !valid_echo(datagram, id, *sent, start.elapsed() < duration) {
            counters.datagrams_err.fetch_add(1, Ordering::Relaxed);
        } else {
            *selected = true;
        }
    }
    counters.datagrams_received.fetch_add(1, Ordering::Relaxed);
    counters
        .datagram_bytes_received
        .fetch_add(datagram.len() as u64, Ordering::Relaxed);
    if let Some(probe) = latency {
        // The server echoes the same payload back, so the
        // stamp is the one this process wrote — round-trip
        // time against a single clock, no cross-process
        // assumption anywhere in it. The server adds one
        // field on the way out, its own send instant, which
        // splits that round trip into legs.
        match read_stamp(datagram) {
            Some(stamp) => {
                let now = monotonic_ns() as i64;
                probe.rtt.record_signed(now - stamp.actual_ns as i64);
                if stamp.echo_actual_ns == 0 {
                    probe
                        .echo_missing_echo_instant
                        .fetch_add(1, Ordering::Relaxed);
                } else {
                    probe
                        .egress
                        .record_signed(now - stamp.echo_actual_ns as i64);
                    probe
                        .upstream_plus_turnaround
                        .record_signed(stamp.echo_actual_ns as i64 - stamp.actual_ns as i64);
                }
            }
            None => {
                probe.echo_unstamped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

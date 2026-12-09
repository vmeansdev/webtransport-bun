use crate::g6_protocol::TickObservation;
use crate::latency_probe::{AtomicHistogram, CLASS_ACK, CLASS_RAID, CLASS_SNAPSHOT};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) fn percentile(sorted: &[u64], p: f64) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted.get(idx).copied()
}

pub(super) fn json_num(v: Option<f64>) -> String {
    match v {
        Some(n) if n.is_finite() => format!("{n:.3}"),
        _ => "null".to_string(),
    }
}

pub(super) fn json_u64(v: Option<u64>) -> String {
    match v {
        Some(n) => n.to_string(),
        None => "null".to_string(),
    }
}

pub(super) fn json_string(v: Option<&str>) -> String {
    match v {
        Some(value) => format!("\"{}\"", escape(value)),
        None => "null".to_string(),
    }
}

pub(super) fn escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            '"' => vec!['\\', '"'],
            '\\' => vec!['\\', '\\'],
            '\n' | '\r' | '\t' => vec![' '],
            c if (c as u32) < 0x20 => vec![' '],
            c => vec![c],
        })
        .collect()
}

/* -------------------------------------------------------------------------- */
/* Counters                                                                    */
/* -------------------------------------------------------------------------- */

/// One set of counters. Two instances exist during the storm: the realm's, and
/// the survivors' alone — §5.3 requires the survivor clause to be computed over
/// the survivor cohort and never over a realm-wide aggregate the reconnecting
/// cohort's own traffic would contaminate.
#[derive(Default)]
pub(super) struct Counters {
    pub(super) sent: AtomicU64,
    send_err: AtomicU64,
    pub(super) ticks_due: AtomicU64,
    pub(super) ticks_fired: AtomicU64,
    pub(super) ticks_skipped: AtomicU64,
    /// Ticks the registered schedule made due inside the window that the
    /// session's ticker never presented before the window closed. Measured per
    /// session at close from its own schedule position — a fourth counter,
    /// never inferred from the other three after the fact.
    pub(super) ticks_unpresented: AtomicU64,
    pub(super) rx_snapshot: AtomicU64,
    pub(super) rx_ack: AtomicU64,
    rx_raid: AtomicU64,
    pub(super) rx_other: AtomicU64,
    pub(super) rx_unstamped: AtomicU64,
    /// Acks whose reflected token was zero — a server that forgot to reflect.
    /// Counted rather than recorded as a round trip measured from the epoch.
    pub(super) ack_unreflected: AtomicU64,
    /// Unexpected session losses attributable to this measurement population.
    pub(super) sessions_lost: AtomicU64,
}

impl Counters {
    fn ticks_reconciled(&self) -> bool {
        self.ticks_due.load(Ordering::Relaxed)
            == self
                .ticks_fired
                .load(Ordering::Relaxed)
                .saturating_add(self.ticks_skipped.load(Ordering::Relaxed))
                .saturating_add(self.ticks_unpresented.load(Ordering::Relaxed))
    }

    fn to_json_fields(&self) -> String {
        format!(
            concat!(
                "\"sent\":{},\"sendErr\":{},",
                "\"scheduleTicksDue\":{},\"scheduleTicksFired\":{},",
                "\"scheduleTicksSkipped\":{},\"scheduleTicksUnpresented\":{},",
                "\"scheduleTicksReconciled\":{},",
                "\"rxSnapshot\":{},\"rxAck\":{},\"rxRaid\":{},\"rxOther\":{},",
                "\"rxUnstamped\":{},\"ackUnreflected\":{},\"sessionsLost\":{}"
            ),
            self.sent.load(Ordering::Relaxed),
            self.send_err.load(Ordering::Relaxed),
            self.ticks_due.load(Ordering::Relaxed),
            self.ticks_fired.load(Ordering::Relaxed),
            self.ticks_skipped.load(Ordering::Relaxed),
            self.ticks_unpresented.load(Ordering::Relaxed),
            self.ticks_reconciled(),
            self.rx_snapshot.load(Ordering::Relaxed),
            self.rx_ack.load(Ordering::Relaxed),
            self.rx_raid.load(Ordering::Relaxed),
            self.rx_other.load(Ordering::Relaxed),
            self.rx_unstamped.load(Ordering::Relaxed),
            self.ack_unreflected.load(Ordering::Relaxed),
            self.sessions_lost.load(Ordering::Relaxed),
        )
    }
}

#[derive(Default)]
pub(super) struct WindowStats {
    pub(super) counters: Counters,
    pub(super) rtt: AtomicHistogram,
    pub(super) one_way: AtomicHistogram,
    pub(super) server_hold: AtomicHistogram,
    schedule_lag: AtomicHistogram,
}

impl WindowStats {
    pub(super) fn record_class(&self, class: u8) {
        match class {
            CLASS_SNAPSHOT => self.counters.rx_snapshot.fetch_add(1, Ordering::Relaxed),
            CLASS_ACK => self.counters.rx_ack.fetch_add(1, Ordering::Relaxed),
            CLASS_RAID => self.counters.rx_raid.fetch_add(1, Ordering::Relaxed),
            _ => self.counters.rx_other.fetch_add(1, Ordering::Relaxed),
        };
    }

    pub(super) fn record_unstamped(&self) {
        self.counters.rx_unstamped.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn record_ack_unreflected(&self) {
        self.counters
            .ack_unreflected
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn record_session_loss(&self) {
        self.counters.sessions_lost.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn record_send(&self, ok: bool) {
        if ok {
            self.counters.sent.fetch_add(1, Ordering::Relaxed);
        } else {
            self.counters.send_err.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn record_tick(&self, observation: TickObservation) {
        self.counters.ticks_fired.fetch_add(1, Ordering::Relaxed);
        self.counters
            .ticks_skipped
            .fetch_add(observation.skipped_ticks, Ordering::Relaxed);
        self.schedule_lag.record(observation.lag_ns);
    }

    pub(super) fn record_due(&self, due: u64) {
        self.counters.ticks_due.fetch_add(due, Ordering::Relaxed);
    }

    pub(super) fn record_unpresented(&self, unpresented: u64) {
        self.counters
            .ticks_unpresented
            .fetch_add(unpresented, Ordering::Relaxed);
    }

    pub(super) fn to_json(&self) -> String {
        format!(
            concat!(
                "{{",
                "{},",
                "\"scheduleLag\":{},",
                "\"rtt\":{},",
                "\"oneWay\":{},",
                "\"serverHold\":{}",
                "}}"
            ),
            self.counters.to_json_fields(),
            self.schedule_lag.to_json(),
            self.rtt.to_json(),
            self.one_way.to_json(),
            self.server_hold.to_json(),
        )
    }
}

#[derive(Default)]
pub(super) struct SessionCounters {
    pub(super) ok: AtomicU64,
    pub(super) err: AtomicU64,
    pub(super) lost: AtomicU64,
    pub(super) connect_done: AtomicU64,
    /// Severed sessions that got back in. The *client's* view; the gate's accept
    /// series is the server's, and these two are never conflated.
    pub(super) reconnect_ok: AtomicU64,
    pub(super) reconnect_err: AtomicU64,
}

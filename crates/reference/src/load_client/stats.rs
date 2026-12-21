use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub(super) struct Counters {
    pub(super) workload_deadlines: AtomicU64,
    #[cfg(test)]
    pub(super) test_stream_gate:
        Option<std::sync::Arc<super::schedule_diagnostics::TestStreamGate>>,
    pub(super) diagnostics: Option<super::schedule_diagnostics::Diagnostics>,
    pub(super) soak: Option<SoakStats>,
    pub(super) closes: super::close_outcome::CloseOutcomes,
    pub(super) sessions_ok: AtomicU64,
    pub(super) sessions_err: AtomicU64,
    pub(super) expired: AtomicU64,
    pub(super) max_submit_ns: AtomicU64,
    pub(super) max_lag_ns: AtomicU64,
    pub(super) late_sends: AtomicU64,
    pub(super) skipped: AtomicU64,
    pub(super) datagrams_sent: AtomicU64,
    pub(super) datagrams_err: AtomicU64,
    pub(super) datagrams_received: AtomicU64,
    pub(super) datagram_bytes_sent: AtomicU64,
    pub(super) datagram_bytes_received: AtomicU64,
    pub(super) streams_opened: AtomicU64,
    pub(super) load_streams_opened: AtomicU64,
    pub(super) streams_err: AtomicU64,
    pub(super) datagram_echo_ok: AtomicU64,
    pub(super) uni_echo_ok: AtomicU64,
    pub(super) bidi_echo_ok: AtomicU64,
    pub(super) stream_reset_ok: AtomicU64,
    pub(super) stop_sending_ok: AtomicU64,
    pub(super) reconnects_ok: AtomicU64,
}

impl Counters {
    pub(super) fn for_run() -> Self {
        Self {
            diagnostics: super::schedule_diagnostics::Diagnostics::from_env(),
            soak: (std::env::var("LOAD_SOAK_ACCOUNTING").as_deref() == Ok("1"))
                .then(SoakStats::default),
            closes: super::close_outcome::CloseOutcomes::from_env(),
            ..Default::default()
        }
    }
    pub(super) fn print_timing(&self) {
        println!(
            "load-client: skipped ticks={}",
            self.skipped.load(Ordering::Relaxed)
        );
        println!(
            "load-client: clock expired={} late={} maxLagNs={} maxSubmitNs={}",
            self.expired.load(Ordering::Relaxed),
            self.late_sends.load(Ordering::Relaxed),
            self.max_lag_ns.load(Ordering::Relaxed),
            self.max_submit_ns.load(Ordering::Relaxed)
        );
    }
}

pub(super) fn load_summary_json(mode: ClientMode, counters: &Counters) -> String {
    format!(
        concat!(
            "{{",
            "\"mode\":\"{}\",",
            "\"requiredOperationClasses\":[",
            "\"datagram-echo\",\"uni-echo\",\"bidi-echo\",\"stream-reset\",\"stop-sending\"",
            "],",
            "\"observedOperationCounts\":{{",
            "\"datagram-echo\":{},",
            "\"uni-echo\":{},",
            "\"bidi-echo\":{},",
            "\"stream-reset\":{},",
            "\"stop-sending\":{}",
            "}},",
            "\"observedReconnects\":{},",
            "\"datagramsReceived\":{},",
            "\"datagramBytesSent\":{},",
            "\"datagramBytesReceived\":{}",
            "}}"
        ),
        mode.as_str(),
        counters.datagram_echo_ok.load(Ordering::Relaxed),
        counters.uni_echo_ok.load(Ordering::Relaxed),
        counters.bidi_echo_ok.load(Ordering::Relaxed),
        counters.stream_reset_ok.load(Ordering::Relaxed),
        counters.stop_sending_ok.load(Ordering::Relaxed),
        counters.reconnects_ok.load(Ordering::Relaxed),
        counters.datagrams_received.load(Ordering::Relaxed),
        counters.datagram_bytes_sent.load(Ordering::Relaxed),
        counters.datagram_bytes_received.load(Ordering::Relaxed),
    )
}

pub(super) fn record_datagram(
    counters: &Counters,
    sent: &mut u64,
    payload_bytes: usize,
    success: bool,
) {
    if let Some(stats) = &counters.soak {
        stats.datagrams.begin();
        stats.datagrams.finish(success);
    }
    if success {
        *sent += 1;
        counters.datagrams_sent.fetch_add(1, Ordering::Relaxed);
        counters
            .datagram_bytes_sent
            .fetch_add(payload_bytes as u64, Ordering::Relaxed);
    } else {
        counters.datagrams_err.fetch_add(1, Ordering::Relaxed);
    }
}

// Soak-only terminal accounting is separate from historical send/open gauges.
// Opening a stream and then failing FIN is one failed operation, not two.
#[derive(Default)]
pub(super) struct Outcomes {
    attempts: AtomicU64,
    completed: AtomicU64,
    failed: AtomicU64,
}

impl Outcomes {
    pub(super) fn begin(&self) {
        self.attempts.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn finish(&self, success: bool) {
        let bucket = if success {
            &self.completed
        } else {
            &self.failed
        };
        bucket.fetch_add(1, Ordering::Relaxed);
    }

    fn report(&self, name: &str) -> String {
        format!(
            "{name}={}/{}/{}",
            self.attempts.load(Ordering::Relaxed),
            self.completed.load(Ordering::Relaxed),
            self.failed.load(Ordering::Relaxed)
        )
    }
}

#[derive(Default)]
pub(super) struct SoakStats {
    pub(super) sessions: AtomicU64,
    pub(super) probes: AtomicU64,
    pub(super) probe_sends: AtomicU64,
    pub(super) refused_streams: AtomicU64,
    pub(super) streams: Outcomes,
    pub(super) datagrams: Outcomes,
}

impl SoakStats {
    pub(super) fn report(&self) -> String {
        format!(
            "load-client: accounting sessions={} suites={} probeSends={} refusedStreams={} {} {}",
            self.sessions.load(Ordering::Relaxed),
            self.probes.load(Ordering::Relaxed),
            self.probe_sends.load(Ordering::Relaxed),
            self.refused_streams.load(Ordering::Relaxed),
            self.datagrams.report("datagrams"),
            self.streams.report("streams")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn soak_outcomes_count_terminal_status_once() {
        let counters = Counters {
            soak: Some(SoakStats::default()),
            ..Default::default()
        };
        let stats = counters.soak.as_ref().unwrap();
        let mut sent = 0;
        record_datagram(&counters, &mut sent, 17, true);
        assert_eq!(sent, 1, "success advances local count");
        assert_eq!(
            counters.datagrams_sent.load(Ordering::Relaxed),
            1,
            "first global success"
        );
        assert_eq!(
            counters.datagrams_err.load(Ordering::Relaxed),
            0,
            "success emits no error"
        );
        assert_eq!(
            stats.report(),
            "load-client: accounting sessions=0 suites=0 probeSends=0 refusedStreams=0 datagrams=1/1/0 streams=0/0/0",
            "success terminal accounting"
        );
        record_datagram(&counters, &mut sent, 31, false);
        assert_eq!(
            counters.datagram_bytes_sent.load(Ordering::Relaxed),
            17,
            "count only accepted bytes"
        );
        for finished in [true, false, false] {
            stats.streams.begin();
            stats.streams.finish(finished);
        }
        assert_eq!(sent, 1, "failed datagram preserves local successes");
        assert_eq!(
            counters.datagrams_sent.load(Ordering::Relaxed),
            1,
            "failure preserves global successes"
        );
        assert_eq!(
            counters.datagrams_err.load(Ordering::Relaxed),
            1,
            "global failure counted"
        );
        assert_eq!(
            stats.report(),
            "load-client: accounting sessions=0 suites=0 probeSends=0 refusedStreams=0 datagrams=2/1/1 streams=3/1/2",
            "disjoint terminal outcomes"
        );

        record_datagram(&counters, &mut sent, 5, true);
        record_datagram(&counters, &mut sent, 7, false);
        assert_eq!(sent, 2, "accumulate local successes");
        assert_eq!(
            counters.datagrams_sent.load(Ordering::Relaxed),
            2,
            "accumulate global successes"
        );
        assert_eq!(
            counters.datagrams_err.load(Ordering::Relaxed),
            2,
            "accumulate failures"
        );
        assert_eq!(
            counters.datagram_bytes_sent.load(Ordering::Relaxed),
            22,
            "accumulate accepted bytes"
        );
    }
}

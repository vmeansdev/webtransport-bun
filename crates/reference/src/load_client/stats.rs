use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub(super) struct Counters {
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

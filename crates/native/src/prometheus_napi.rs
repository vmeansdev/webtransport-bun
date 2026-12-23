//! Test access to the core's Prometheus text. `metricsToPrometheus` stays in
//! TypeScript because it must also work where no addon ships.

use crate::metrics as core;
use crate::metrics_napi::{HistogramSnapshot, ServerMetricsSnapshot};
use napi_derive::napi;

/// Test seam: the core's text for a snapshot in its JavaScript form. Only the
/// fields the text reads are taken. No production path calls it.
#[napi]
pub fn prometheus_text_for_tests(
    snapshot: ServerMetricsSnapshot,
    prefix: String,
    label_names: Vec<String>,
    label_values: Vec<String>,
) -> napi::Result<String> {
    crate::napi_error::catch_panic(|| {
        let labels: Vec<_> = label_names.into_iter().zip(label_values).collect();
        let metrics = core_snapshot(snapshot);
        Ok(webtransport_core::prometheus::prometheus_text(
            &metrics, &prefix, &labels,
        ))
    })
}

fn core_snapshot(js: ServerMetricsSnapshot) -> core::ServerMetricsSnapshot {
    core::ServerMetricsSnapshot {
        sessions_active: js.sessions_active,
        handshakes_in_flight: js.handshakes_in_flight,
        streams_active: js.streams_active,
        session_tasks_active: js.session_tasks_active,
        stream_tasks_active: js.stream_tasks_active,
        queued_bytes_global: js.queued_bytes_global as u64,
        datagrams_in: js.datagrams_in as u64,
        datagrams_out: js.datagrams_out as u64,
        datagrams_dropped: js.datagrams_dropped as u64,
        backpressure_wait_count: js.backpressure_wait_count as u64,
        backpressure_timeout_count: js.backpressure_timeout_count as u64,
        stream_write_wait_count: js.stream_write_wait_count as u64,
        stream_write_timeout_count: js.stream_write_timeout_count as u64,
        rate_limited_count: js.rate_limited_count as u64,
        limit_exceeded_count: js.limit_exceeded_count as u64,
        sni_cert_selections: js.sni_cert_selections as u64,
        default_cert_selections: js.default_cert_selections as u64,
        unknown_sni_rejected_count: js.unknown_sni_rejected_count as u64,
        datagrams_dropped_transport_buffer: js.datagrams_dropped_transport_buffer.unwrap_or(0.0)
            as u64,
        streams_abandoned: js.streams_abandoned.unwrap_or(0.0) as u64,
        handshake_latency: core_histogram(js.handshake_latency),
        datagram_enqueue_latency: core_histogram(js.datagram_enqueue_latency),
        stream_open_latency: core_histogram(js.stream_open_latency),
        ..Default::default()
    }
}

fn core_histogram(js: Option<HistogramSnapshot>) -> core::HistogramSnapshot {
    js.map(|js| core::HistogramSnapshot {
        le: js.le,
        cumulative_count: js.cumulative_count.into_iter().map(|n| n as u64).collect(),
        count: js.count as u64,
        sum_secs: js.sum_secs,
    })
    .unwrap_or_default()
}

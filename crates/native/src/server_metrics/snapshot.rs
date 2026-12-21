//! ServerMetrics snapshot assembly and latency histogram export.

use super::*;

impl ServerMetrics {
    pub(crate) fn snapshot(
        &self,
        tls_metrics: Option<crate::server_tls::ResolverMetricsSnapshot>,
    ) -> crate::metrics::ServerMetricsSnapshot {
        use crate::metrics::ServerMetricsSnapshot;
        let tls_metrics = tls_metrics.unwrap_or(crate::server_tls::ResolverMetricsSnapshot {
            sni_cert_selections: 0,
            default_cert_selections: 0,
            unknown_sni_rejected_count: 0,
        });
        let ring_bypass = crate::datagram_reflector::ring_bypass_stats();
        // The lifetime total and the reason are updated separately. Derive
        // the exported total from these exact reads so a snapshot taken
        // between the two writes still satisfies the drop identity.
        let rate_limited = self.datagrams_dropped_rate_limited.load(Ordering::Relaxed) as f64;
        let too_large = self.datagrams_dropped_too_large.load(Ordering::Relaxed) as f64;
        let queue_global = self.datagrams_dropped_queue_global.load(Ordering::Relaxed) as f64;
        let queue_session = self.datagrams_dropped_queue_session.load(Ordering::Relaxed) as f64;
        let transport_buffer = self
            .datagrams_dropped_transport_buffer
            .load(Ordering::Relaxed) as f64;
        ServerMetricsSnapshot {
            now_ms: js_sys_timestamp(),
            sessions_active: self.sessions_active.load(Ordering::Relaxed) as u32,
            session_high_water: self.session_high_water.load(Ordering::Relaxed) as f64,
            session_reservations: self.session_reservations.load(Ordering::Relaxed) as f64,
            session_cap_refusals: self.session_cap_refusals.load(Ordering::Relaxed) as f64,
            session_tasks_active: self.session_tasks_active.load(Ordering::Relaxed) as u32,
            stream_tasks_active: self.stream_tasks_active.load(Ordering::Relaxed) as u32,
            handshakes_in_flight: self.handshakes_in_flight.load(Ordering::Relaxed) as u32,
            streams_active: self.streams_active.load(Ordering::Relaxed) as u32,
            datagrams_in: self.datagrams_in.load(Ordering::Relaxed) as f64,
            datagrams_out: self.datagrams_out.load(Ordering::Relaxed) as f64,
            datagrams_dropped: too_large
                + queue_session
                + queue_global
                + rate_limited
                + transport_buffer,
            datagrams_dropped_rate_limited: Some(rate_limited),
            datagrams_dropped_too_large: Some(too_large),
            datagrams_dropped_queue_global: Some(queue_global),
            datagrams_dropped_queue_session: Some(queue_session),
            datagrams_dropped_transport_buffer: Some(transport_buffer),
            datagrams_skipped_queue_full: Some(
                self.datagrams_skipped_queue_full.load(Ordering::Relaxed) as f64,
            ),
            queued_bytes_global: (self.queued_bytes_global.load(Ordering::Relaxed)
                + self.queued_bytes_global_send.load(Ordering::Relaxed))
                as f64,
            backpressure_wait_count: self.backpressure_wait_count.load(Ordering::Relaxed) as f64,
            backpressure_timeout_count: self.backpressure_timeout_count.load(Ordering::Relaxed)
                as f64,
            stream_write_wait_count: self.stream_write_wait_count.load(Ordering::Relaxed) as f64,
            stream_write_timeout_count: self.stream_write_timeout_count.load(Ordering::Relaxed)
                as f64,
            datagram_sends_async: Some(self.datagram_sends_async.load(Ordering::Relaxed) as f64),
            datagram_mirror_calls: Some(self.datagram_mirror_calls.load(Ordering::Relaxed) as f64),
            datagram_mirror_targets: Some(
                self.datagram_mirror_targets.load(Ordering::Relaxed) as f64
            ),
            datagram_mirror_paced_calls: Some(
                self.datagram_mirror_paced_calls.load(Ordering::Relaxed) as f64,
            ),
            datagram_mirror_paced_targets: Some(
                self.datagram_mirror_paced_targets.load(Ordering::Relaxed) as f64,
            ),
            mirror_reports_dropped: Some(crate::egress_pacer::reports_dropped() as f64),
            datagram_reflect_hits: Some(self.datagram_reflect_hits.load(Ordering::Relaxed) as f64),
            datagram_reflect_sent: Some(self.datagram_reflect_sent.load(Ordering::Relaxed) as f64),
            datagram_reflect_queue_full: Some(
                self.datagram_reflect_queue_full.load(Ordering::Relaxed) as f64,
            ),
            datagram_reflect_send_errors: Some(
                self.datagram_reflect_send_errors.load(Ordering::Relaxed) as f64,
            ),
            datagram_reflect_ring_bypass_marked: Some(ring_bypass.marked as f64),
            datagram_reflect_ring_bypass_refreshed: Some(ring_bypass.refreshed as f64),
            datagram_reflect_ring_bypass_refused: Some(ring_bypass.refused as f64),
            datagram_reflect_ring_bypass_expired: Some(ring_bypass.expired as f64),
            datagram_reflect_ring_bypassed: Some(ring_bypass.bypassed as f64),
            datagram_reflect_ring_direct_blocked: Some(ring_bypass.direct_blocked as f64),
            datagram_reflect_ring_direct_errors: Some(ring_bypass.direct_errors as f64),
            datagram_reflect_ring_gso_fallback: Some(ring_bypass.gso_fallback as f64),
            udp_send_batch_calls: Some(crate::udp_send_batch::stats().calls as f64),
            udp_send_batch_messages: Some(crate::udp_send_batch::stats().messages as f64),
            udp_send_batch_fallback: Some(crate::udp_send_batch::stats().fallback as f64),
            udp_send_batch_blocked: Some(crate::udp_send_batch::stats().blocked as f64),
            udp_send_batch_dropped: Some(crate::udp_send_batch::stats().dropped as f64),
            udp_send_batch_congestion_dropped: Some(
                crate::udp_send_batch::stats().congestion_dropped as f64,
            ),
            udp_send_batch_oversized: Some(crate::udp_send_batch::stats().oversized as f64),
            udp_send_batch_errors: Some(crate::udp_send_batch::stats().errors as f64),
            udp_send_batch_max_batch: Some(crate::udp_send_batch::stats().max_batch as f64),
            udp_send_batch_transient_dropped: Some(
                crate::udp_send_batch::stats().transient_dropped as f64,
            ),
            datagram_pumps_spawned: Some(wtransport::datagram_driver_stats().pumps_spawned as f64),
            datagram_pumps_live: Some(wtransport::datagram_driver_stats().pumps_live as f64),
            datagram_reflect_send_errors_by_reason: Some(
                crate::metrics::ReflectSendErrorsSnapshot {
                    not_connected: self
                        .datagram_reflect_send_not_connected
                        .load(Ordering::Relaxed) as f64,
                    unsupported_by_peer: self
                        .datagram_reflect_send_unsupported
                        .load(Ordering::Relaxed) as f64,
                    too_large: self.datagram_reflect_send_too_large.load(Ordering::Relaxed) as f64,
                },
            ),
            datagram_reflect_hold: if self.datagram_reflect_hold.count() > 0 {
                Some(histogram_to_snapshot(&self.datagram_reflect_hold))
            } else {
                None
            },
            rate_limited_count: self.rate_limited_count.load(Ordering::Relaxed) as f64,
            limit_exceeded_count: self.limit_exceeded_count.load(Ordering::Relaxed) as f64,
            streams_abandoned: Some(self.streams_abandoned.load(Ordering::Relaxed) as f64),
            sessions_closed_by_idle: Some(
                self.sessions_closed_by_idle.load(Ordering::Relaxed) as f64
            ),
            sessions_closed_by_reap: Some(
                self.sessions_closed_by_reap.load(Ordering::Relaxed) as f64
            ),
            sessions_closed_other: Some(self.sessions_closed_other.load(Ordering::Relaxed) as f64),
            native_async_ops_pending: 0,
            sni_cert_selections: tls_metrics.sni_cert_selections as f64,
            default_cert_selections: tls_metrics.default_cert_selections as f64,
            unknown_sni_rejected_count: tls_metrics.unknown_sni_rejected_count as f64,
            native_session_registry_entries: 0,
            native_tracked_tasks: 0,
            native_rate_limit_entries: 0,
            native_bidi_handles_live: 0,
            native_uni_send_handles_live: 0,
            native_uni_recv_handles_live: 0,
            sinks_active: None,
            sink_dropped_records: None,
            handshake_latency: Some(histogram_to_snapshot(&self.handshake_histogram)),
            datagram_enqueue_latency: Some(histogram_to_snapshot(&self.datagram_enqueue_histogram)),
            stream_open_latency: Some(histogram_to_snapshot(&self.stream_open_histogram)),
            quic_sessions: None,
            quic_udp_datagrams_received: None,
            quic_udp_datagrams_sent: None,
            quic_datagram_frames_received: None,
            quic_datagram_frames_sent: None,
            quic_packets_sent: None,
            quic_packets_lost: None,
        }
    }
}

pub(super) fn histogram_to_snapshot(h: &LatencyHistogram) -> HistogramSnapshot {
    let (buckets, count, sum_secs) = h.snapshot();
    HistogramSnapshot {
        le: histogram::BUCKETS.to_vec(),
        cumulative_count: buckets.iter().map(|&c| c as f64).collect::<Vec<_>>(),
        count: count as f64,
        sum_secs,
    }
}

pub(super) fn js_sys_timestamp() -> f64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        0.0
    }
}

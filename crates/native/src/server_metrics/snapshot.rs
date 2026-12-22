//! ServerMetrics snapshot assembly and latency histogram export.

use super::*;

impl ServerMetrics {
    /// [`Self::snapshot`] with the process and registry gauges of one server.
    pub(crate) fn snapshot_for_owner(
        &self,
        engine: &crate::engine::EngineState,
        server_id: u64,
        tls_metrics: crate::server_tls::ResolverMetricsSnapshot,
    ) -> crate::metrics::ServerMetricsSnapshot {
        // First, so the counters read below include the live sessions'
        // receive-buffer evictions it folds in.
        let quic = engine.sessions.owner_quic_aggregate(server_id);
        let (bidi, uni_send, uni_recv) = crate::client_stream::live_native_stream_handles();
        crate::metrics::ServerMetricsSnapshot {
            native_session_registry_entries: engine.sessions.owner_entry_count(server_id) as u32,
            native_tracked_tasks: engine.tasks.server_task_count(server_id) as u32,
            native_rate_limit_entries: crate::rate_limit::owner_entry_count(server_id) as u32,
            native_async_ops_pending: engine
                .async_ops
                .owner_pending(server_id)
                .min(u32::MAX as u64) as u32,
            native_bidi_handles_live: bidi as u32,
            native_uni_send_handles_live: uni_send as u32,
            native_uni_recv_handles_live: uni_recv as u32,
            sinks_active: crate::stream_sink::SINKS_ACTIVE.load(Ordering::Relaxed) as u32,
            sink_dropped_records: crate::stream_sink::SINK_DROPPED_RECORDS_TOTAL
                .load(Ordering::Relaxed),
            quic,
            ..self.snapshot(Some(tls_metrics))
        }
    }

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
        let rate_limited = self.datagrams_dropped_rate_limited.load(Ordering::Relaxed);
        let too_large = self.datagrams_dropped_too_large.load(Ordering::Relaxed);
        let queue_global = self.datagrams_dropped_queue_global.load(Ordering::Relaxed);
        let queue_session = self.datagrams_dropped_queue_session.load(Ordering::Relaxed);
        let transport_buffer = self
            .datagrams_dropped_transport_buffer
            .load(Ordering::Relaxed);
        ServerMetricsSnapshot {
            now_ms: js_sys_timestamp(),
            sessions_active: self.sessions_active.load(Ordering::Relaxed) as u32,
            session_high_water: self.session_high_water.load(Ordering::Relaxed),
            session_reservations: self.session_reservations.load(Ordering::Relaxed),
            session_cap_refusals: self.session_cap_refusals.load(Ordering::Relaxed),
            session_tasks_active: self.session_tasks_active.load(Ordering::Relaxed) as u32,
            stream_tasks_active: self.stream_tasks_active.load(Ordering::Relaxed) as u32,
            handshakes_in_flight: self.handshakes_in_flight.load(Ordering::Relaxed) as u32,
            streams_active: self.streams_active.load(Ordering::Relaxed) as u32,
            datagrams_in: self.datagrams_in.load(Ordering::Relaxed),
            datagrams_out: self.datagrams_out.load(Ordering::Relaxed),
            datagrams_dropped: too_large
                + queue_session
                + queue_global
                + rate_limited
                + transport_buffer,
            datagrams_dropped_rate_limited: rate_limited,
            datagrams_dropped_too_large: too_large,
            datagrams_dropped_queue_global: queue_global,
            datagrams_dropped_queue_session: queue_session,
            datagrams_dropped_transport_buffer: transport_buffer,
            datagrams_skipped_queue_full: self.datagrams_skipped_queue_full.load(Ordering::Relaxed),
            queued_bytes_global: (self.queued_bytes_global.load(Ordering::Relaxed)
                + self.queued_bytes_global_send.load(Ordering::Relaxed)),
            backpressure_wait_count: self.backpressure_wait_count.load(Ordering::Relaxed),
            backpressure_timeout_count: self.backpressure_timeout_count.load(Ordering::Relaxed),
            stream_write_wait_count: self.stream_write_wait_count.load(Ordering::Relaxed),
            stream_write_timeout_count: self.stream_write_timeout_count.load(Ordering::Relaxed),
            datagram_sends_async: self.datagram_sends_async.load(Ordering::Relaxed),
            datagram_mirror_calls: self.datagram_mirror_calls.load(Ordering::Relaxed),
            datagram_mirror_targets: self.datagram_mirror_targets.load(Ordering::Relaxed),
            datagram_mirror_paced_calls: self.datagram_mirror_paced_calls.load(Ordering::Relaxed),
            datagram_mirror_paced_targets: self
                .datagram_mirror_paced_targets
                .load(Ordering::Relaxed),
            mirror_reports_dropped: crate::egress_pacer::reports_dropped(),
            datagram_reflect_hits: self.datagram_reflect_hits.load(Ordering::Relaxed),
            datagram_reflect_sent: self.datagram_reflect_sent.load(Ordering::Relaxed),
            datagram_reflect_queue_full: self.datagram_reflect_queue_full.load(Ordering::Relaxed),
            datagram_reflect_send_errors: self.datagram_reflect_send_errors.load(Ordering::Relaxed),
            datagram_reflect_ring_bypass_marked: ring_bypass.marked,
            datagram_reflect_ring_bypass_refreshed: ring_bypass.refreshed,
            datagram_reflect_ring_bypass_refused: ring_bypass.refused,
            datagram_reflect_ring_bypass_expired: ring_bypass.expired,
            datagram_reflect_ring_bypassed: ring_bypass.bypassed,
            datagram_reflect_ring_direct_blocked: ring_bypass.direct_blocked,
            datagram_reflect_ring_direct_errors: ring_bypass.direct_errors,
            datagram_reflect_ring_gso_fallback: ring_bypass.gso_fallback,
            udp_send_batch_calls: crate::udp_send_batch::stats().calls,
            udp_send_batch_messages: crate::udp_send_batch::stats().messages,
            udp_send_batch_fallback: crate::udp_send_batch::stats().fallback,
            udp_send_batch_blocked: crate::udp_send_batch::stats().blocked,
            udp_send_batch_dropped: crate::udp_send_batch::stats().dropped,
            udp_send_batch_congestion_dropped: crate::udp_send_batch::stats().congestion_dropped,
            udp_send_batch_oversized: crate::udp_send_batch::stats().oversized,
            udp_send_batch_errors: crate::udp_send_batch::stats().errors,
            udp_send_batch_max_batch: crate::udp_send_batch::stats().max_batch,
            udp_send_batch_transient_dropped: crate::udp_send_batch::stats().transient_dropped,
            datagram_pumps_spawned: wtransport::datagram_driver_stats().pumps_spawned,
            datagram_pumps_live: wtransport::datagram_driver_stats().pumps_live,
            datagram_reflect_send_errors_by_reason: crate::metrics::ReflectSendErrorsSnapshot {
                not_connected: self
                    .datagram_reflect_send_not_connected
                    .load(Ordering::Relaxed),
                unsupported_by_peer: self
                    .datagram_reflect_send_unsupported
                    .load(Ordering::Relaxed),
                too_large: self.datagram_reflect_send_too_large.load(Ordering::Relaxed),
            },
            datagram_reflect_hold: if self.datagram_reflect_hold.count() > 0 {
                Some(histogram_to_snapshot(&self.datagram_reflect_hold))
            } else {
                None
            },
            rate_limited_count: self.rate_limited_count.load(Ordering::Relaxed),
            limit_exceeded_count: self.limit_exceeded_count.load(Ordering::Relaxed),
            streams_abandoned: self.streams_abandoned.load(Ordering::Relaxed),
            sessions_closed_by_idle: self.sessions_closed_by_idle.load(Ordering::Relaxed),
            sessions_closed_by_reap: self.sessions_closed_by_reap.load(Ordering::Relaxed),
            sessions_closed_other: self.sessions_closed_other.load(Ordering::Relaxed),
            native_async_ops_pending: 0,
            sni_cert_selections: tls_metrics.sni_cert_selections,
            default_cert_selections: tls_metrics.default_cert_selections,
            unknown_sni_rejected_count: tls_metrics.unknown_sni_rejected_count,
            native_session_registry_entries: 0,
            native_tracked_tasks: 0,
            native_rate_limit_entries: 0,
            native_bidi_handles_live: 0,
            native_uni_send_handles_live: 0,
            native_uni_recv_handles_live: 0,
            sinks_active: 0,
            sink_dropped_records: 0,
            handshake_latency: histogram_to_snapshot(&self.handshake_histogram),
            datagram_enqueue_latency: histogram_to_snapshot(&self.datagram_enqueue_histogram),
            stream_open_latency: histogram_to_snapshot(&self.stream_open_histogram),
            quic: Default::default(),
        }
    }
}

pub(super) fn histogram_to_snapshot(h: &LatencyHistogram) -> HistogramSnapshot {
    let (buckets, count, sum_secs) = h.snapshot();
    HistogramSnapshot {
        le: histogram::BUCKETS.to_vec(),
        cumulative_count: buckets.to_vec(),
        count,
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

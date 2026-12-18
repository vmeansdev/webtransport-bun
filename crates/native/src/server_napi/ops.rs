//! ServerHandle lifecycle, TLS rotation, metrics snapshot, and datagram reflector helpers.

use super::*;

impl ServerHandle {
    pub(super) fn with_state<T>(
        &self,
        f: impl FnOnce(&mut ServerRuntimeState) -> Result<T> + std::panic::UnwindSafe,
    ) -> Result<T> {
        panic_guard::catch_panic(|| {
            let mut state = self
                .state
                .lock()
                .map_err(|_| napi::Error::from_reason("E_INTERNAL: server state lock poisoned"))?;
            f(&mut state)
        })
    }

    /// Locks poisoned by an earlier panic are used as they are: the flag, the
    /// shutdown sender and the event senders are each set in one step, and a
    /// server that refused to close could never be stopped.
    pub(super) async fn close_impl(&self) -> Result<()> {
        let close_log = panic_guard::catch_panic(|| {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(tx) = state.shutdown_tx.take() {
                let _ = tx.send(());
            }
            crate::rate_limit::cleanup_server_entries(self.server_id);
            crate::datagram_reflector::clear_owner(self.server_id);
            crate::session_registry::close_all_for_owner(
                self.server_id,
                crate::SERVER_CLOSING_CLOSE_CODE,
                crate::SERVER_CLOSING_CLOSE_REASON.as_bytes(),
            );
            self.session_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            // Kept until the drain ends so its one socket note can be heard;
            // the channel still closes before this close resolves.
            Ok(self.log_tx.lock().unwrap_or_else(|e| e.into_inner()).take())
        })?;
        let metrics = Arc::clone(&self.metrics);
        let close_err = wait_for_server_drain(
            &metrics,
            self.server_id,
            CloseDrainTiming::production(),
            &close_log,
        )
        .await;
        drop(close_log);
        // Sessions that were still draining re-created bucket entries for this
        // server after the first cleanup; nothing can add more once drained.
        crate::rate_limit::cleanup_server_entries(self.server_id);
        if let Some(msg) = close_err {
            return Err(napi::Error::from_reason(msg));
        }
        Ok(())
    }

    pub(super) fn metrics_snapshot_impl(&self) -> WtResult<crate::metrics::ServerMetricsSnapshot> {
        panic_guard::catch_panic(|| {
            let state = self
                .state
                .lock()
                .map_err(|_| napi::Error::from_reason("E_INTERNAL: server state lock poisoned"))?;
            // First, so the counters read below include the live sessions'
            // receive-buffer evictions it folds in.
            let quic = crate::session_registry::owner_quic_aggregate(self.server_id);
            let mut snapshot = self
                .metrics
                .snapshot(Some(state.tls_resolver.metrics_snapshot()));
            snapshot.native_session_registry_entries =
                crate::session_registry::owner_entry_count(self.server_id) as u32;
            snapshot.native_tracked_tasks =
                crate::spawn_tracked::server_task_count(self.server_id) as u32;
            snapshot.native_rate_limit_entries =
                crate::rate_limit::owner_entry_count(self.server_id) as u32;
            snapshot.native_async_ops_pending =
                crate::async_ops::owner_pending(self.server_id).min(u32::MAX as u64) as u32;
            let (bidi, uni_send, uni_recv) = crate::client_stream::live_native_stream_handles();
            snapshot.native_bidi_handles_live = bidi as u32;
            snapshot.native_uni_send_handles_live = uni_send as u32;
            snapshot.native_uni_recv_handles_live = uni_recv as u32;
            snapshot.sinks_active = Some(
                crate::stream_sink::SINKS_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) as u32,
            );
            snapshot.sink_dropped_records = Some(
                crate::stream_sink::SINK_DROPPED_RECORDS_TOTAL
                    .load(std::sync::atomic::Ordering::Relaxed) as f64,
            );
            snapshot.quic_sessions = Some(quic.sessions as f64);
            snapshot.quic_udp_datagrams_received = Some(quic.udp_datagrams_received as f64);
            snapshot.quic_udp_datagrams_sent = Some(quic.udp_datagrams_sent as f64);
            snapshot.quic_datagram_frames_received = Some(quic.datagram_frames_received as f64);
            snapshot.quic_datagram_frames_sent = Some(quic.datagram_frames_sent as f64);
            snapshot.quic_packets_sent = Some(quic.packets_sent as f64);
            snapshot.quic_packets_lost = Some(quic.packets_lost as f64);
            Ok(snapshot)
        })
        .map_err(wt_from_reason)
    }
}

impl ServerHandle {
    pub(super) fn set_datagram_reflector_impl(
        &self,
        rule: Option<crate::datagram_reflector::DatagramReflectorRuleInput>,
    ) -> Result<()> {
        let compiled = match rule {
            None => None,
            Some(input) => match crate::datagram_reflector::compile(&input) {
                Ok(rule) => Some(std::sync::Arc::new(rule)),
                Err(crate::datagram_reflector::RuleError::Shape(message)) => {
                    return Err(napi::Error::new(
                        napi::Status::InvalidArg,
                        format!("TypeError: {message}"),
                    ));
                }
                Err(crate::datagram_reflector::RuleError::Range(message)) => {
                    return Err(napi::Error::new(
                        napi::Status::InvalidArg,
                        format!("RangeError: {message}"),
                    ));
                }
            },
        };
        crate::datagram_reflector::set_rule(self.server_id, compiled).map_err(|error| {
            wt_from_reason(format!(
                "E_INTERNAL: cannot start datagram reflector: {error}"
            ))
        })
    }
}

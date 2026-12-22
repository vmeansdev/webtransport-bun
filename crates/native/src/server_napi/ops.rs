//! ServerHandle lifecycle, TLS rotation, metrics snapshot, and datagram reflector helpers.

use super::*;
use crate::error::WtError;
use crate::promise_napi::SpawnSettled;

/// What a TLS rotation's promise rejects with when its task ends without
/// settling it.
const ROTATION_UNSETTLED: &str = "E_INTERNAL: server TLS rotation ended unsettled";

fn with_core_state<T>(
    core: &ServerCore,
    f: impl FnOnce(&mut ServerRuntimeState) -> WtResult<T> + std::panic::UnwindSafe,
) -> WtResult<T> {
    panic_guard::catch_panic(|| {
        let mut state = core
            .state
            .lock()
            .map_err(|_| WtError::exact("E_INTERNAL: server state lock poisoned"))?;
        f(&mut state)
    })
}

impl ServerHandle {
    pub(super) fn with_state<T>(
        &self,
        f: impl FnOnce(&mut ServerRuntimeState) -> WtResult<T> + std::panic::UnwindSafe,
    ) -> WtResult<T> {
        with_core_state(&self.core, f)
    }

    /// A TLS rotation, run on the N-API runtime as an `async fn` method ran
    /// it. Its task owns the core, not the handle, and its promise settles
    /// through promise_napi, so a worker torn down with a rotation in flight
    /// leaves both intact.
    pub(super) fn rotate(
        &self,
        env: &Env,
        f: impl FnOnce(&mut ServerRuntimeState) -> WtResult<()>
        + std::panic::UnwindSafe
        + Send
        + 'static,
    ) -> Result<JsObject> {
        env.spawn_settled(ROTATION_UNSETTLED, self.rotation(f))
    }

    /// The rotation's task: owns the core, so it can outlive the handle.
    pub(super) fn rotation<F>(&self, f: F) -> impl Future<Output = WtResult<()>> + Send + use<F>
    where
        F: FnOnce(&mut ServerRuntimeState) -> WtResult<()>
            + std::panic::UnwindSafe
            + Send
            + 'static,
    {
        let core = Arc::clone(&self.core);
        async move { with_core_state(&core, f) }
    }

    /// Close's first step, on the JS thread before `close()` returns, and the
    /// drain still to run. The server is marked closing first, so the
    /// environment's teardown never closes it a second time once its close
    /// has begun; it stays noted until the drain ends, so that teardown still
    /// takes its event callbacks back. The drain owns the core: a handle
    /// finalized while it runs (a worker torn down mid-close) leaves what it
    /// reads intact.
    pub(super) fn begin_closing(
        &self,
    ) -> WtResult<impl Future<Output = Option<String>> + Send + 'static> {
        self.core.closing.store(true, Ordering::Release);
        let close_log = panic_guard::catch_panic(|| Ok(self.core.begin_close()))?;
        let core = Arc::clone(&self.core);
        Ok(async move {
            let outcome = core.drain(close_log, CloseDrainTiming::production()).await;
            teardown::forget(core.server_id);
            outcome
        })
    }

    /// The promise settles through a callback the environment's teardown
    /// finalizes, so a close still draining when its worker is terminated
    /// settles nothing rather than touching a freed function. A failure
    /// rejects the promise, as it did when close was an `async fn`; only an
    /// environment that cannot make a promise at all makes close() throw, and
    /// the close it asked for still runs.
    pub(super) fn close_impl(&self, env: &Env) -> Result<JsObject> {
        let begun = self.begin_closing();
        let made =
            crate::promise_napi::promise::<()>(env, "E_INTERNAL: server close ended unsettled")
                .map(|(promise, settle)| (promise, move |result| settle.settle(result)));
        finish_close(&self.core.runtime, begun, made)
    }

    pub(super) fn metrics_snapshot_impl(
        &self,
    ) -> NapiReturn<crate::metrics::ServerMetricsSnapshot> {
        panic_guard::catch_panic(|| {
            let state = self
                .core
                .state
                .lock()
                .map_err(|_| WtError::exact("E_INTERNAL: server state lock poisoned"))?;
            // First, so the counters read below include the live sessions'
            // receive-buffer evictions it folds in.
            let quic = crate::session_registry::owner_quic_aggregate(self.core.server_id);
            let mut snapshot = self
                .core
                .metrics
                .snapshot(Some(state.tls_resolver.metrics_snapshot()));
            snapshot.native_session_registry_entries =
                crate::session_registry::owner_entry_count(self.core.server_id) as u32;
            snapshot.native_tracked_tasks =
                crate::spawn_tracked::server_task_count(self.core.server_id) as u32;
            snapshot.native_rate_limit_entries =
                crate::rate_limit::owner_entry_count(self.core.server_id) as u32;
            snapshot.native_async_ops_pending =
                crate::async_ops::owner_pending(self.core.server_id).min(u32::MAX as u64) as u32;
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
        .into_napi()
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
        crate::datagram_reflector::set_rule(self.core.server_id, compiled).map_err(|error| {
            wt_from_reason(format!(
                "E_INTERNAL: cannot start datagram reflector: {error}"
            ))
            .into_napi()
        })
    }
}

/// Keep the drain alive even if the caller cannot receive a promise.
pub(super) fn finish_close<P>(
    runtime: &tokio::runtime::Handle,
    begun: WtResult<impl Future<Output = Option<String>> + Send + 'static>,
    made: Result<(P, impl FnOnce(WtResult<()>) + Send + 'static)>,
) -> Result<P> {
    let (promise, settle) = match made {
        Ok(made) => made,
        Err(err) => {
            if let Ok(drain) = begun {
                runtime.spawn(drain);
            }
            return Err(err);
        }
    };
    match begun {
        Ok(drain) => {
            runtime.spawn(async move {
                settle(
                    drain
                        .await
                        .map_or(Ok(()), |reason| Err(WtError::exact(reason))),
                );
            });
        }
        Err(err) => settle(Err(err)),
    }
    Ok(promise)
}

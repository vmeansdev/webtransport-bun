//! SessionHandle N-API helper methods running on the server runtime.

use super::*;
use crate::datagram_batch::BatchOutcome;
use crate::datagram_batch_napi::DatagramBatchResult;
use crate::napi_error::IntoNapi;
use crate::promise_napi::SpawnSettled;

/// What a session promise rejects with when its task ends without settling
/// it.
const UNSETTLED: &str = "E_INTERNAL: session operation ended unsettled";

impl SessionHandle {
    /// Spawn an N-API future that counts itself against this session's owner
    /// for as long as it is unsettled. Every async method on this handle goes
    /// through here: an operation invisible to the counters is an operation
    /// that can pin the event loop past `server.close()` with no evidence.
    ///
    /// Its promise settles through `promise_napi`, so one still in flight
    /// when its environment is torn down settles nothing; the future owns
    /// what it reads, never the handle.
    pub(super) fn spawn_counted<T, F>(
        &self,
        env: Env,
        kind: AsyncOpKind,
        fut: F,
    ) -> Result<JsObject>
    where
        T: 'static + Send + napi::bindgen_prelude::ToNapiValue,
        F: 'static + Send + std::future::Future<Output = WtResult<T>>,
    {
        let guard = AsyncOpGuard::new(&self.ops, kind);
        env.spawn_settled(UNSETTLED, async move {
            // Uncounted before it settles, so a caller that has seen it
            // settle reads the counters without it.
            let _guard = guard;
            fut.await
        })
    }

    pub(super) fn spawn_on_runtime<T, F>(
        &self,
        env: Env,
        kind: AsyncOpKind,
        fut: F,
    ) -> Result<JsObject>
    where
        T: 'static + Send + napi::bindgen_prelude::ToNapiValue,
        F: 'static + Send + std::future::Future<Output = WtResult<T>>,
    {
        self.spawn_counted(env, kind, async move {
            server_runtime()
                .spawn(fut)
                .await
                .map_err(wt_from_upstream_error)?
        })
    }

    pub(super) fn wait_draining_impl(&self, env: Env) -> Result<JsObject> {
        let id = self.id.clone();
        self.spawn_counted(env, AsyncOpKind::Lifecycle, async move {
            let Some(session_registry::SessionHandles { conn, .. }) = sessions().get(&id) else {
                return Ok(());
            };
            server_runtime()
                .spawn(async move {
                    tokio::select! {
                        _ = conn.draining() => {}
                        _ = conn.closed() => {}
                    }
                })
                .await
                .map_err(wt_from_upstream_error)?;
            Ok(())
        })
    }

    pub(super) fn send_datagram_batch_impl(
        &self,
        env: Env,
        data: Vec<Uint8Array>,
        elapsed_ms: Option<u32>,
    ) -> Result<JsObject> {
        let id = self.id.clone();
        let elapsed = u64::from(elapsed_ms.unwrap_or(0));
        // Charged with what it will copy before copying, as a client batch is.
        let charge = crate::datagram_batch::batch_charge(data.iter().map(|item| item.len()));
        let admitted = crate::session::begin_datagram_batch(sessions(), &id, charge)
            .map(|place| (place, crate::datagram_batch::prepare_batch(&data)));
        self.spawn_counted(env, AsyncOpKind::Datagram, async move {
            let (place, prepared) = match admitted {
                Ok(admitted) => admitted,
                Err(refusal) => {
                    return Ok(DatagramBatchResult::from(BatchOutcome::new(
                        0,
                        Some(refusal.code().to_string()),
                    )));
                }
            };
            let outcome =
                send_datagram_batch_for_session(sessions(), &id, prepared, elapsed, place).await;
            Ok(outcome.into())
        })
    }

    pub(super) fn discard_count_impl<F, Fut>(
        &self,
        env: Env,
        kind: AsyncOpKind,
        timeout_ms: Option<u32>,
        op: F,
    ) -> Result<JsObject>
    where
        F: FnOnce(std::sync::Arc<str>, Option<std::time::Duration>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = WtResult<Option<u64>>> + Send + 'static,
    {
        let id = self.id.clone();
        let timeout = timeout_ms.map(|ms| std::time::Duration::from_millis(ms.into()));
        self.spawn_on_runtime(env, kind, async move {
            Ok(op(id, timeout)
                .await?
                .map(|value| value.min(u32::MAX as u64) as u32))
        })
    }

    pub(super) fn connection_stats_impl(
        &self,
    ) -> NapiReturn<Option<crate::metrics_napi::QuicConnectionStats>> {
        let Some(session_registry::SessionHandles { conn, .. }) = sessions().get(&self.id) else {
            return Ok(None);
        };
        Ok(Some(crate::metrics::quic_stats_from_conn(&conn).into()))
    }

    pub(super) fn close_impl(&self, code: Option<u32>, reason: Option<String>) -> NapiReturn<()> {
        let c = code.unwrap_or(0);
        let r = reason.unwrap_or_default();
        sessions().close_session(&self.id, c, &r);
        Ok(())
    }

    pub(super) fn metrics_snapshot_impl(
        &self,
    ) -> NapiReturn<crate::metrics_napi::SessionMetricsSnapshot> {
        panic_guard::catch_panic(|| {
            Ok(session_metrics_for_handle(sessions(), self.metrics.as_ref(), &self.id).into())
        })
        .into_napi()
    }
}

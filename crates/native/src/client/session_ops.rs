//! The datagram and drain promises of [`ClientSessionHandle`].

use super::ClientSessionHandle;
use crate::datagram_batch::BatchOutcome;
use crate::datagram_batch_napi::DatagramBatchResult;
use crate::error::from_upstream_error as wt_from_upstream_error;
use crate::host::client_runtime;
use crate::promise_napi::SpawnSettled;
use napi::bindgen_prelude::{Buffer, Uint8Array};
use napi::{Env, JsObject, Result};

/// What a client session promise rejects with when its task ends without
/// settling it.
pub(super) const UNSETTLED: &str = "E_INTERNAL: client session operation ended unsettled";

impl ClientSessionHandle {
    pub(super) fn send_datagram_inner(&self, env: Env, data: Buffer) -> Result<JsObject> {
        // Settled or in line before this returns, on the JS thread, so waiting
        // sends keep the order they were made in.
        let send = self.session.begin_datagram_send(data.as_ref());
        env.spawn_settled(UNSETTLED, async move {
            Ok(send.finish().await.err().map(|error| error.to_string()))
        })
    }

    pub(super) fn send_datagram_batch_inner(
        &self,
        env: Env,
        data: Vec<Uint8Array>,
        elapsed_ms: Option<u32>,
    ) -> Result<JsObject> {
        let elapsed = u64::from(elapsed_ms.unwrap_or(0));
        let batch = self.session.begin_datagram_batch(&data, elapsed);
        env.spawn_settled(UNSETTLED, async move {
            let outcome = match batch {
                Ok(batch) => batch.finish().await,
                Err(refusal) => BatchOutcome::new(0, Some(refusal.code().to_string())),
            };
            Ok(DatagramBatchResult::from(outcome))
        })
    }

    // The receive state only waits on Tokio synchronization primitives.
    // Keep both reads on the N-API executor, just like server delivery.
    pub(super) fn read_datagram_inner(&self, env: Env) -> Result<JsObject> {
        let state = self.session.datagram_read_state();
        env.spawn_settled(UNSETTLED, async move {
            Ok(state
                .read_one()
                .await
                .map(crate::payload_buffer::PayloadBuffer::from))
        })
    }

    pub(super) fn read_datagram_batch_inner(&self, env: Env, max: u32) -> Result<JsObject> {
        let state = self.session.datagram_read_state();
        env.spawn_settled(UNSETTLED, async move {
            Ok(state.read_batch(max).await.map(|batch| {
                batch
                    .into_iter()
                    .map(crate::payload_buffer::PayloadBuffer::from)
                    .collect::<Vec<_>>()
            }))
        })
    }

    pub(super) fn wait_draining_inner(&self, env: Env) -> Result<JsObject> {
        let conn = self.session.transport.conn();
        env.spawn_settled(UNSETTLED, async move {
            let Some(conn) = conn else { return Ok(()) };
            client_runtime()
                .spawn(async move { conn.draining().await })
                .await
                .map_err(wt_from_upstream_error)?;
            Ok(())
        })
    }
}

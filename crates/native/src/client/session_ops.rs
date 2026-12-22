//! The datagram and drain promises of [`ClientSessionHandle`].

use super::{ClientSendLine, ClientSessionHandle};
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
        // Settled or in line before this returns, on the JS thread: a send
        // that has to wait takes its place now, so waiting sends keep the
        // order they were made in, and one that need not wait goes at once.
        let parked = match self.session.datagram_send_state() {
            None => Err(Err(crate::session::SendRefusal::SessionClosed)),
            Some(state) => match state.try_send_one(data.as_ref()) {
                // Charged before the copy; over the cap it is refused as the
                // server refuses a send over its budget.
                Err(crate::session::SendRefusal::WouldBlock) => match ClientSendLine::join_charged(
                    &state.line,
                    data.len() as u64,
                    state.datagram_budget_bytes,
                    false,
                ) {
                    Some(place) => Ok((state, place, data.to_vec())),
                    None => Err(Err(crate::session::SendRefusal::QueueFull)),
                },
                settled => Err(settled),
            },
        };
        env.spawn_settled(UNSETTLED, async move {
            let (state, place, bytes) = match parked {
                Ok(parked) => parked,
                Err(settled) => return Ok(settled.err().map(|refusal| refusal.code().to_string())),
            };
            let deadline = tokio::time::Instant::now()
                + tokio::time::Duration::from_millis(state.backpressure_timeout_ms);
            Ok(state
                .send_one(bytes, deadline, Some(&place))
                .await
                .err()
                .map(|error| error.to_string()))
        })
    }

    pub(super) fn send_datagram_batch_inner(
        &self,
        env: Env,
        data: Vec<Uint8Array>,
        elapsed_ms: Option<u32>,
    ) -> Result<JsObject> {
        // The batch's place in line, taken at the call and charged with what
        // it will copy before copying; its elements go out from the front of
        // the line, in order.
        let admitted = match self.session.datagram_send_state() {
            None => Err("E_SESSION_CLOSED"),
            Some(state) => match ClientSendLine::join_charged(
                &state.line,
                crate::datagram_batch::batch_charge(data.iter().map(|item| item.len())),
                state.datagram_budget_bytes,
                true,
            ) {
                Some(place) => Ok((state, place, crate::datagram_batch::prepare_batch(&data))),
                None => Err("E_QUEUE_FULL"),
            },
        };
        let elapsed = u64::from(elapsed_ms.unwrap_or(0));
        env.spawn_settled(UNSETTLED, async move {
            let (state, place, prepared) = match admitted {
                Ok(admitted) => admitted,
                Err(code) => {
                    return Ok(DatagramBatchResult::from(BatchOutcome::new(
                        0,
                        Some(code.to_string()),
                    )));
                }
            };
            let deadline = tokio::time::Instant::now()
                + tokio::time::Duration::from_millis(
                    state.backpressure_timeout_ms.saturating_sub(elapsed),
                );
            let place = Some(&place);
            let outcome = crate::datagram_batch::send_prepared(prepared, |bytes| {
                let state = &state;
                async move {
                    state
                        .send_one(bytes, deadline, place)
                        .await
                        .map_err(|err| err.to_string())
                }
            })
            .await;
            Ok(outcome.into())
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

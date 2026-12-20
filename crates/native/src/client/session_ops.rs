//! Inherent ClientSessionHandle operations (datagrams, streams, metrics, close).

use super::{
    ClientDatagramReadState, ClientDatagramSendState, ClientSendLine, ClientSessionHandle,
    mark_client_closed_and_notify, note_closing_connection,
};
use crate::CLIENT_RUNTIME;
use crate::client_stream::{ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle};
use crate::error::{AcceptRefusal, WtResult, from_upstream_error as wt_from_upstream_error};
use crate::promise_napi::SpawnSettled;
use napi::bindgen_prelude::{Buffer, Uint8Array};
use napi::{Env, JsObject, Result};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::{mpsc, oneshot};

/// What a client session promise rejects with when its task ends without
/// settling it.
pub(super) const UNSETTLED: &str = "E_INTERNAL: client session operation ended unsettled";

impl ClientSessionHandle {
    pub(super) fn send_datagram_inner(&self, env: Env, data: Buffer) -> Result<JsObject> {
        // Settled or in line before this returns, on the JS thread: a send
        // that has to wait takes its place now, so waiting sends keep the
        // order they were made in, and one that need not wait goes at once.
        let parked = match self.datagram_send_state() {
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
                .map(|error| error.reason))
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
        let admitted = match self.datagram_send_state() {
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
                    return Ok(crate::datagram_batch::DatagramBatchResult::new(
                        0,
                        Some(code.to_string()),
                    ));
                }
            };
            let deadline = tokio::time::Instant::now()
                + tokio::time::Duration::from_millis(
                    state.backpressure_timeout_ms.saturating_sub(elapsed),
                );
            let place = Some(&place);
            Ok(crate::datagram_batch::send_prepared(prepared, |bytes| {
                let state = &state;
                async move {
                    state
                        .send_one(bytes, deadline, place)
                        .await
                        .map_err(|err| err.reason)
                }
            })
            .await)
        })
    }

    pub(super) fn datagram_send_state(&self) -> Option<ClientDatagramSendState> {
        if self.closed.load(Ordering::Relaxed) {
            return None;
        }
        Some(ClientDatagramSendState {
            tx: self.dgram_send_tx.clone(),
            closed: Arc::clone(&self.closed),
            client_metrics: Arc::clone(&self.client_metrics),
            datagram_budget_bytes: self.datagram_budget_bytes,
            backpressure_timeout_ms: self.backpressure_timeout_ms,
            max_datagram_size: self.max_datagram_size,
            line: Arc::clone(&self.send_line),
            transport: Arc::clone(&self.transport),
        })
    }

    // The receive state only waits on Tokio synchronization primitives.
    // Keep both reads on the N-API executor, just like server delivery.
    pub(super) fn read_datagram_inner(&self, env: Env) -> Result<JsObject> {
        let state = self.datagram_read_state();
        env.spawn_settled(UNSETTLED, async move {
            Ok(state
                .read_one()
                .await
                .map(crate::payload_buffer::PayloadBuffer::from))
        })
    }

    pub(super) fn read_datagram_batch_inner(&self, env: Env, max: u32) -> Result<JsObject> {
        let state = self.datagram_read_state();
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
        let conn = self.transport.conn();
        env.spawn_settled(UNSETTLED, async move {
            let Some(conn) = conn else { return Ok(()) };
            CLIENT_RUNTIME
                .spawn(async move { conn.draining().await })
                .await
                .map_err(wt_from_upstream_error)?;
            Ok(())
        })
    }

    pub(super) fn metrics_snapshot_inner(
        &self,
    ) -> WtResult<crate::metrics::SessionMetricsSnapshot> {
        if let Some(conn) = self.transport.conn() {
            self.client_metrics.latch_transport_drops(&conn);
        }
        let writes = &self.client_metrics.stream_budget;
        Ok(crate::metrics::SessionMetricsSnapshot {
            datagrams_in: self.client_metrics.datagrams_in.load(Ordering::Relaxed) as f64,
            datagrams_out: self.client_metrics.datagrams_out.load(Ordering::Relaxed) as f64,
            streams_active: self.client_metrics.streams_active.load(Ordering::Relaxed) as u32,
            queued_bytes: self.client_metrics.queued_bytes_total() as f64,
            stream_write_wait_count: writes.stream_write_wait_count.load(Ordering::Relaxed) as f64,
            stream_write_timeout_count: writes.stream_write_timeout_count.load(Ordering::Relaxed)
                as f64,
            streams_abandoned: Some(
                self.client_metrics
                    .streams_abandoned
                    .load(Ordering::Relaxed) as f64,
            ),
            datagrams_dropped_outgoing: Some(
                self.client_metrics
                    .datagrams_dropped_outgoing
                    .load(Ordering::Relaxed) as f64,
            ),
            datagrams_dropped_incoming: Some(
                self.client_metrics.datagrams_dropped_incoming() as f64
            ),
        })
    }

    // The stream requests own a clone of their queue's sender, never the
    // handle: the promise awaiting one can outlive the handle (a worker torn
    // down with the request in flight finalizes it).
    pub(super) fn create_bidi_stream_inner(
        &self,
    ) -> impl Future<Output = Result<ClientBidiStreamHandle>> + Send + use<> {
        let reply = request(&self.stream_open_bi_tx, &self.closed);
        async move {
            let handle = reply.await?.map_err(napi::Error::from)?;
            handle.mark_delivered();
            Ok(handle)
        }
    }

    pub(super) fn create_uni_stream_inner(
        &self,
    ) -> impl Future<Output = Result<ClientUniSendHandle>> + Send + use<> {
        let reply = request(&self.stream_open_uni_tx, &self.closed);
        async move {
            let handle = reply.await?.map_err(napi::Error::from)?;
            handle.mark_delivered();
            Ok(handle)
        }
    }

    pub(super) fn accept_bidi_stream_inner(
        &self,
    ) -> impl Future<Output = Result<Option<ClientBidiStreamHandle>>> + Send + use<> {
        let reply = request(&self.stream_accept_bi_tx, &self.closed);
        async move {
            match reply.await? {
                Ok(h) => {
                    h.mark_delivered();
                    Ok(Some(h))
                }
                Err(AcceptRefusal::Ended) => Ok(None),
                Err(AcceptRefusal::Failed(e)) => Err(wt_from_upstream_error(e)),
            }
        }
    }

    pub(super) fn accept_uni_stream_inner(
        &self,
    ) -> impl Future<Output = Result<Option<ClientUniRecvHandle>>> + Send + use<> {
        let reply = request(&self.stream_accept_uni_tx, &self.closed);
        async move {
            match reply.await? {
                Ok(h) => {
                    h.mark_delivered();
                    Ok(Some(h))
                }
                Err(AcceptRefusal::Ended) => Ok(None),
                Err(AcceptRefusal::Failed(e)) => Err(wt_from_upstream_error(e)),
            }
        }
    }

    pub(crate) fn datagram_read_state(&self) -> ClientDatagramReadState {
        ClientDatagramReadState {
            rx: Arc::clone(&self.dgram_recv_rx),
            metrics: Arc::clone(&self.client_metrics),
            closed: Arc::clone(&self.closed),
            lifecycle_notify: Arc::clone(&self.datagram_lifecycle_notify),
        }
    }

    pub(super) fn initiate_close(&self, code: u32, reason: String) {
        mark_client_closed_and_notify(&self.closed, &self.datagram_lifecycle_notify);
        if self.close_tx.send((code, reason.clone())).is_err() {
            crate::report_channel_closed("client close signal");
        }
        if let Some((conn, endpoint)) = self.transport.get() {
            note_closing_connection(&conn, endpoint.as_ref());
            conn.close_session(code, &reason);
        }
    }
}

/// Queues a reply slot on a stream task's request queue and waits for the
/// reply; a task that is gone, before or after taking the slot, is
/// `E_SESSION_CLOSED`.
pub(super) fn request<R: Send + 'static>(
    requests: &mpsc::Sender<oneshot::Sender<R>>,
    closed: &std::sync::atomic::AtomicBool,
) -> impl Future<Output = Result<R>> + Send + use<R> {
    // The close callback can run before the forwarder drains and the
    // request workers exit. Reject at invocation even if the queue is live.
    let requests = (!closed.load(Ordering::Acquire)).then(|| requests.clone());
    async move {
        let requests = requests.ok_or_else(|| napi::Error::from_reason("E_SESSION_CLOSED"))?;
        let (reply_tx, reply_rx) = oneshot::channel();
        requests
            .send(reply_tx)
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?;
        reply_rx
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))
    }
}

//! Inherent ClientSessionHandle operations (datagrams, streams, metrics, close).

use super::{
    mark_client_closed_and_notify, note_closing_connection, ClientDatagramReadState,
    ClientDatagramSendState, ClientSendLine, ClientSessionHandle,
};
use crate::client_stream::{ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle};
use crate::error::{
    from_upstream_error as wt_from_upstream_error, is_session_end_message, WtResult,
};
use crate::CLIENT_RUNTIME;
use napi::bindgen_prelude::{Buffer, Uint8Array};
use napi::{Env, JsObject, Result};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::oneshot;

impl ClientSessionHandle {
    pub(super) fn send_datagram_inner(&self, env: Env, data: Buffer) -> Result<JsObject> {
        // Settled or in line before this returns, on the JS thread: a send
        // that has to wait takes its place now, so waiting sends keep the
        // order they were made in, and one that need not wait goes at once.
        let parked = match self.datagram_send_state() {
            None => Err(Some("E_SESSION_CLOSED")),
            Some(state) => match state.try_send_one(data.as_ref()) {
                Some(crate::session::WOULD_BLOCK) => {
                    let place = ClientSendLine::join(&state.line);
                    Ok((state, place, data.to_vec()))
                }
                settled => Err(settled),
            },
        };
        env.spawn_future(async move {
            let (state, place, bytes) = match parked {
                Ok(parked) => parked,
                Err(settled) => return Ok(settled.map(str::to_string)),
            };
            let deadline = tokio::time::Instant::now()
                + tokio::time::Duration::from_millis(state.backpressure_timeout_ms);
            Ok(state
                .send_one(bytes, deadline, Some(&place))
                .await
                .err()
                .map(|error| error.reason.clone()))
        })
    }

    pub(super) fn send_datagram_batch_inner(
        &self,
        env: Env,
        data: Vec<Uint8Array>,
        elapsed_ms: Option<u32>,
    ) -> Result<JsObject> {
        let prepared = crate::datagram_batch::prepare_batch(&data);
        let state = self.datagram_send_state();
        // The batch's place in line, taken at the call; its elements go out
        // from the front of the line, in order.
        let place = state
            .as_ref()
            .map(|state| ClientSendLine::join(&state.line));
        let elapsed = u64::from(elapsed_ms.unwrap_or(0));
        env.spawn_future(async move {
            let Some(state) = state else {
                return Ok(crate::datagram_batch::DatagramBatchResult::new(
                    0,
                    Some("E_SESSION_CLOSED".to_string()),
                ));
            };
            let deadline = tokio::time::Instant::now()
                + tokio::time::Duration::from_millis(
                    state.backpressure_timeout_ms.saturating_sub(elapsed),
                );
            let place = place.as_ref();
            Ok(crate::datagram_batch::send_prepared(prepared, |bytes| {
                let state = &state;
                async move {
                    state
                        .send_one(bytes, deadline, place)
                        .await
                        .map_err(|err| err.reason.clone())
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
            tx: self.dgram_send_tx.clone()?,
            closed: Arc::clone(&self.closed),
            client_metrics: Arc::clone(&self.client_metrics),
            datagram_budget_bytes: self.datagram_budget_bytes,
            backpressure_timeout_ms: self.backpressure_timeout_ms,
            max_datagram_size: self.max_datagram_size,
            line: Arc::clone(&self.send_line),
        })
    }

    pub(super) fn read_datagram_inner(&self, env: Env) -> Result<JsObject> {
        let state = self.datagram_read_state();
        env.spawn_future(async move {
            CLIENT_RUNTIME
                .spawn(async move {
                    Ok(state
                        .read_one()
                        .await
                        .map(crate::payload_buffer::PayloadBuffer::from))
                })
                .await
                .map_err(wt_from_upstream_error)?
        })
    }

    pub(super) fn read_datagram_batch_inner(&self, env: Env, max: u32) -> Result<JsObject> {
        let state = self.datagram_read_state();
        env.spawn_future(async move {
            CLIENT_RUNTIME
                .spawn(async move {
                    Ok(state.read_batch(max).await.map(|batch| {
                        batch
                            .into_iter()
                            .map(crate::payload_buffer::PayloadBuffer::from)
                            .collect::<Vec<_>>()
                    }))
                })
                .await
                .map_err(wt_from_upstream_error)?
        })
    }

    pub(super) fn wait_draining_inner(&self, env: Env) -> Result<JsObject> {
        let conn = self.transport.conn();
        env.spawn_future(async move {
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

    pub(super) async fn create_bidi_stream_inner(&self) -> Result<ClientBidiStreamHandle> {
        let Some(ref tx) = self.stream_open_bi_tx else {
            return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
        };
        let (resp_tx, resp_rx) = oneshot::channel();
        tx.send(resp_tx)
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?;
        let handle = resp_rx
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?
            .map_err(wt_from_upstream_error)?;
        handle.mark_delivered();
        Ok(handle)
    }

    pub(super) async fn create_uni_stream_inner(&self) -> Result<ClientUniSendHandle> {
        let Some(ref tx) = self.stream_open_uni_tx else {
            return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
        };
        let (resp_tx, resp_rx) = oneshot::channel();
        tx.send(resp_tx)
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?;
        let handle = resp_rx
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?
            .map_err(wt_from_upstream_error)?;
        handle.mark_delivered();
        Ok(handle)
    }

    pub(super) async fn accept_bidi_stream_inner(&self) -> Result<Option<ClientBidiStreamHandle>> {
        let Some(ref tx) = self.stream_accept_bi_tx else {
            return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
        };
        let (resp_tx, resp_rx) = oneshot::channel();
        tx.send(resp_tx)
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?;
        match resp_rx
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?
        {
            Ok(h) => {
                h.mark_delivered();
                Ok(Some(h))
            }
            Err(e) if is_session_end_message(&e) => Ok(None),
            Err(e) => Err(wt_from_upstream_error(e)),
        }
    }

    pub(super) async fn accept_uni_stream_inner(&self) -> Result<Option<ClientUniRecvHandle>> {
        let Some(ref tx) = self.stream_accept_uni_tx else {
            return Err(napi::Error::from_reason("E_SESSION_CLOSED"));
        };
        let (resp_tx, resp_rx) = oneshot::channel();
        tx.send(resp_tx)
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?;
        match resp_rx
            .await
            .map_err(|_| napi::Error::from_reason("E_SESSION_CLOSED"))?
        {
            Ok(h) => {
                h.mark_delivered();
                Ok(Some(h))
            }
            Err(e) if is_session_end_message(&e) => Ok(None),
            Err(e) => Err(wt_from_upstream_error(e)),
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
        if let Some(ref tx) = self.close_tx {
            if tx.send((code, reason.clone())).is_err() {
                crate::report_channel_closed("client close signal");
            }
        }
        if let Some((conn, endpoint)) = self.transport.get() {
            note_closing_connection(&conn, endpoint.as_ref());
            conn.close_session(code, &reason);
        }
    }
}

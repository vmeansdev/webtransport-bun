//! N-API ClientSessionHandle struct and thin binding surface.

use super::session_ops::UNSETTLED;
use super::{
    AcceptBiReq, AcceptUniReq, ClientMetrics, ClientSendLine, OpenBiReq, OpenUniReq,
    SessionTransport, effective_max_datagram_size,
};
use crate::client_stream::{ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle};
use crate::napi_error::NapiReturn;
use crate::promise_napi::SpawnSettled;
use napi::bindgen_prelude::{Buffer, Either, Uint8Array};
use napi::{Env, JsObject, Result};
use napi_derive::napi;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, watch};

#[napi]
#[derive(Clone)]
pub struct ClientSessionHandle {
    pub(super) id: String,
    pub(super) peer_ip: String,
    pub(super) peer_port: u32,
    pub(super) dgram_send_tx: mpsc::Sender<Vec<u8>>,
    pub(super) dgram_recv_rx: Arc<TokioMutex<mpsc::Receiver<bytes::Bytes>>>,
    pub(super) datagram_budget_bytes: u64,
    pub(super) backpressure_timeout_ms: u64,
    pub(super) max_datagram_size: usize,
    pub(super) stream_open_bi_tx: mpsc::Sender<OpenBiReq>,
    pub(super) stream_open_uni_tx: mpsc::Sender<OpenUniReq>,
    pub(super) stream_accept_bi_tx: mpsc::Sender<AcceptBiReq>,
    pub(super) stream_accept_uni_tx: mpsc::Sender<AcceptUniReq>,
    pub(super) close_tx: Arc<watch::Sender<(u32, String)>>,
    pub(super) client_metrics: Arc<ClientMetrics>,
    pub(super) closed: Arc<AtomicBool>,
    pub(super) datagram_lifecycle_notify: Arc<Notify>,
    /// The connection, for wire-level stats, drain and close; empty for
    /// detached/test handles and once the session has ended.
    pub(super) transport: Arc<SessionTransport>,
    /// The order of this session's datagram sends that wait.
    pub(super) send_line: Arc<ClientSendLine>,
    pub(super) zero_rtt: Option<crate::zero_rtt::ZeroRttHandleState>,
}

#[napi]
impl ClientSessionHandle {
    #[napi(getter)]
    pub fn id(&self) -> String {
        self.id.clone()
    }

    #[napi(getter)]
    pub fn peer_ip(&self) -> String {
        self.peer_ip.clone()
    }

    #[napi(getter)]
    pub fn peer_port(&self) -> u32 {
        self.peer_port
    }

    #[napi(getter, js_name = "has0Rtt")]
    pub fn has_0rtt(&self) -> bool {
        self.zero_rtt.as_ref().is_some_and(|z| z.has_0rtt)
    }

    #[napi(getter, js_name = "accepted0Rtt")]
    pub fn accepted_0rtt(&self) -> bool {
        self.zero_rtt
            .as_ref()
            .is_some_and(|z| z.has_0rtt && z.accepted.get().copied() == Some(true))
    }

    #[napi(getter, js_name = "handshakeConfirmed")]
    pub fn handshake_confirmed(&self) -> bool {
        match self.zero_rtt.as_ref() {
            Some(z) => z.accepted.get().is_some(),
            None => true,
        }
    }

    #[napi]
    pub fn connection_stats(&self) -> NapiReturn<Option<crate::metrics_napi::QuicConnectionStats>> {
        if self.closed.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let budget_drops = self
            .client_metrics
            .datagrams_dropped
            .load(Ordering::Relaxed);
        Ok(self.transport.conn().as_ref().map(|conn| {
            let mut stats = crate::metrics::quic_stats_from_conn(conn);
            stats.datagrams_dropped_incoming += budget_drops;
            stats.into()
        }))
    }

    /// Resolves once the session's QUIC connection has closed (at most
    /// `CONNECTION_GONE_WAIT` after the session ended): from then on its
    /// stream handles can be disposed without anything reaching the wire.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn connection_closed(&self, env: Env) -> Result<JsObject> {
        let transport = Arc::clone(&self.transport);
        env.spawn_settled(UNSETTLED, async move {
            transport.gone.wait().await;
            Ok(())
        })
    }

    #[napi]
    pub fn max_datagram_size(&self) -> u32 {
        let path = self.transport.max_datagram_size();
        effective_max_datagram_size(self.max_datagram_size, path)
    }

    #[napi]
    pub fn path_max_datagram_size(&self) -> NapiReturn<Option<u32>> {
        Ok(self.transport.max_datagram_size().map(|n| n as u32))
    }

    #[napi(ts_return_type = "Promise<string | null>")]
    pub fn send_datagram(&self, env: Env, data: Buffer) -> Result<JsObject> {
        self.send_datagram_inner(env, data)
    }

    #[napi(js_name = "trySendDatagram")]
    pub fn try_send_datagram(&self, data: Buffer) -> Option<String> {
        let Some(state) = self.datagram_send_state() else {
            return Some("E_SESSION_CLOSED".to_string());
        };
        state
            .try_send_one(data.as_ref())
            .err()
            .map(|refusal| refusal.code().to_string())
    }

    #[napi(ts_return_type = "Promise<DatagramBatchResult>")]
    pub fn send_datagram_batch(
        &self,
        env: Env,
        data: Vec<Uint8Array>,
        elapsed_ms: Option<u32>,
    ) -> Result<JsObject> {
        self.send_datagram_batch_inner(env, data, elapsed_ms)
    }

    #[napi(ts_return_type = "Promise<Uint8Array | null>")]
    pub fn read_datagram(&self, env: Env) -> Result<JsObject> {
        self.read_datagram_inner(env)
    }

    #[napi(ts_return_type = "Promise<Uint8Array[] | null>")]
    pub fn read_datagram_batch(&self, env: Env, max: u32) -> Result<JsObject> {
        self.read_datagram_batch_inner(env, max)
    }

    #[napi]
    pub fn close(&self, code: Option<u32>, reason: Option<String>) -> NapiReturn<()> {
        self.initiate_close(code.unwrap_or(0), reason.unwrap_or_default());
        Ok(())
    }

    #[napi]
    pub fn drain(&self) -> NapiReturn<()> {
        if let Some(conn) = self.transport.conn() {
            conn.drain_session();
        }
        Ok(())
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn wait_draining(&self, env: Env) -> Result<JsObject> {
        self.wait_draining_inner(env)
    }

    #[napi]
    pub fn metrics_snapshot(&self) -> NapiReturn<crate::metrics_napi::SessionMetricsSnapshot> {
        Ok(self.metrics_snapshot_inner().into())
    }

    #[napi(ts_return_type = "Promise<ClientBidiStreamHandle | string>")]
    pub fn create_bidi_stream(&self, env: Env) -> Result<JsObject> {
        let opened = self.create_bidi_stream_inner();
        env.spawn_settled(UNSETTLED, async move {
            Ok(match opened.await {
                Ok(stream) => Either::A(ClientBidiStreamHandle::from(stream)),
                Err(error) => Either::B(error.to_string()),
            })
        })
    }

    #[napi(ts_return_type = "Promise<ClientUniSendHandle | string>")]
    pub fn create_uni_stream(&self, env: Env) -> Result<JsObject> {
        let opened = self.create_uni_stream_inner();
        env.spawn_settled(UNSETTLED, async move {
            Ok(match opened.await {
                Ok(stream) => Either::A(ClientUniSendHandle::from(stream)),
                Err(error) => Either::B(error.to_string()),
            })
        })
    }

    #[napi(ts_return_type = "Promise<ClientBidiStreamHandle | null>")]
    pub fn accept_bidi_stream(&self, env: Env) -> Result<JsObject> {
        let accepted = self.accept_bidi_stream_inner();
        env.spawn_settled(UNSETTLED, async move {
            Ok(accepted.await?.map(ClientBidiStreamHandle::from))
        })
    }

    #[napi(ts_return_type = "Promise<ClientUniRecvHandle | null>")]
    pub fn accept_uni_stream(&self, env: Env) -> Result<JsObject> {
        let accepted = self.accept_uni_stream_inner();
        env.spawn_settled(UNSETTLED, async move {
            Ok(accepted.await?.map(ClientUniRecvHandle::from))
        })
    }
}

//! The N-API class over [`ClientSession`].

use super::ClientSession;
use super::session_ops::UNSETTLED;
use crate::client_stream::{ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle};
use crate::napi_error::{Failure, NapiReturn};
use crate::promise_napi::SpawnSettled;
use crate::session_registry::OpenAttempt;
use napi::bindgen_prelude::{Buffer, Either, Uint8Array};
use napi::{Env, JsObject, Result};
use napi_derive::napi;
use std::sync::Arc;

#[napi]
pub struct ClientSessionHandle {
    pub(super) session: ClientSession,
}

impl From<ClientSession> for ClientSessionHandle {
    fn from(session: ClientSession) -> Self {
        Self { session }
    }
}

#[napi]
impl ClientSessionHandle {
    #[napi(getter)]
    pub fn id(&self) -> String {
        self.session.id.clone()
    }

    #[napi(getter)]
    pub fn peer_ip(&self) -> String {
        self.session.peer_ip.clone()
    }

    #[napi(getter)]
    pub fn peer_port(&self) -> u32 {
        self.session.peer_port
    }

    #[napi(getter, js_name = "has0Rtt")]
    pub fn has_0rtt(&self) -> bool {
        self.session.has_0rtt()
    }

    #[napi(getter, js_name = "accepted0Rtt")]
    pub fn accepted_0rtt(&self) -> bool {
        self.session.accepted_0rtt()
    }

    #[napi(getter, js_name = "handshakeConfirmed")]
    pub fn handshake_confirmed(&self) -> bool {
        self.session.handshake_confirmed()
    }

    #[napi]
    pub fn connection_stats(&self) -> NapiReturn<Option<crate::metrics_napi::QuicConnectionStats>> {
        Ok(self.session.connection_stats().map(Into::into))
    }

    /// Resolves once the session's QUIC connection has closed (at most
    /// `CONNECTION_GONE_WAIT` after the session ended): from then on its
    /// stream handles can be disposed without anything reaching the wire.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn connection_closed(&self, env: Env) -> Result<JsObject> {
        let transport = Arc::clone(&self.session.transport);
        env.spawn_settled(UNSETTLED, async move {
            transport.gone.wait().await;
            Ok(())
        })
    }

    #[napi]
    pub fn max_datagram_size(&self) -> u32 {
        self.session.max_datagram_size()
    }

    #[napi]
    pub fn path_max_datagram_size(&self) -> NapiReturn<Option<u32>> {
        Ok(self.session.path_max_datagram_size())
    }

    #[napi(ts_return_type = "Promise<Error | null>")]
    pub fn send_datagram(&self, env: Env, data: Buffer) -> Result<JsObject> {
        self.send_datagram_inner(env, data)
    }

    #[napi(js_name = "trySendDatagram")]
    pub fn try_send_datagram(&self, data: Buffer) -> Option<String> {
        let Some(state) = self.session.datagram_send_state() else {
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
        self.session
            .close(code.unwrap_or(0), reason.unwrap_or_default());
        Ok(())
    }

    #[napi]
    pub fn drain(&self) -> NapiReturn<()> {
        self.session.drain();
        Ok(())
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn wait_draining(&self, env: Env) -> Result<JsObject> {
        self.wait_draining_inner(env)
    }

    #[napi]
    pub fn metrics_snapshot(&self) -> NapiReturn<crate::metrics_napi::SessionMetricsSnapshot> {
        Ok(self.session.metrics_snapshot().into())
    }

    #[napi(ts_return_type = "Promise<ClientBidiStreamHandle | Error>")]
    pub fn create_bidi_stream(&self, env: Env) -> Result<JsObject> {
        let opened = self.session.create_bidi_stream();
        env.spawn_settled(UNSETTLED, async move {
            Ok(match opened.await {
                Ok(stream) => Either::A(ClientBidiStreamHandle::from(stream)),
                Err(error) => Either::B(Failure(error)),
            })
        })
    }

    #[napi(ts_return_type = "Promise<ClientUniSendHandle | Error>")]
    pub fn create_uni_stream(&self, env: Env) -> Result<JsObject> {
        let opened = self.session.create_uni_stream();
        env.spawn_settled(UNSETTLED, async move {
            Ok(match opened.await {
                Ok(stream) => Either::A(ClientUniSendHandle::from(stream)),
                Err(error) => Either::B(Failure(error)),
            })
        })
    }

    // Waiting opens; the server handle's methods say how.
    #[napi(ts_return_type = "Promise<ClientBidiStreamHandle | Error>")]
    pub fn open_bidi_stream_within(
        &self,
        env: Env,
        timeout_ms: u32,
        already_refused: bool,
    ) -> Result<JsObject> {
        let attempt = OpenAttempt::after(already_refused);
        let opened = self.session.open_bidi_stream_within(timeout_ms, attempt);
        env.spawn_settled(UNSETTLED, async move {
            Ok(match opened.await {
                Ok(stream) => Either::A(ClientBidiStreamHandle::from(stream)),
                Err(error) => Either::B(Failure(error)),
            })
        })
    }

    #[napi(ts_return_type = "Promise<ClientUniSendHandle | Error>")]
    pub fn open_uni_stream_within(
        &self,
        env: Env,
        timeout_ms: u32,
        already_refused: bool,
    ) -> Result<JsObject> {
        let attempt = OpenAttempt::after(already_refused);
        let opened = self.session.open_uni_stream_within(timeout_ms, attempt);
        env.spawn_settled(UNSETTLED, async move {
            Ok(match opened.await {
                Ok(stream) => Either::A(ClientUniSendHandle::from(stream)),
                Err(error) => Either::B(Failure(error)),
            })
        })
    }

    #[napi(ts_return_type = "Promise<ClientBidiStreamHandle | null>")]
    pub fn accept_bidi_stream(&self, env: Env) -> Result<JsObject> {
        let accepted = self.session.accept_bidi_stream();
        env.spawn_settled(UNSETTLED, async move {
            Ok(accepted.await?.map(ClientBidiStreamHandle::from))
        })
    }

    #[napi(ts_return_type = "Promise<ClientUniRecvHandle | null>")]
    pub fn accept_uni_stream(&self, env: Env) -> Result<JsObject> {
        let accepted = self.session.accept_uni_stream();
        env.spawn_settled(UNSETTLED, async move {
            Ok(accepted.await?.map(ClientUniRecvHandle::from))
        })
    }
}

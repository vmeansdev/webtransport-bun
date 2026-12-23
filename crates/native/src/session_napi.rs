//! NAPI bindings for SessionHandle. Risk-module coverage floors target `session.rs` logic.
use crate::client_stream::{ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle};
use crate::napi_error::NapiReturn;
use napi::bindgen_prelude::{Buffer, Uint8Array};
use napi::{Env, JsObject, Result};
use napi_derive::napi;

use crate::async_ops::{AsyncOpGuard, AsyncOpKind};
use crate::error::{WtResult, from_upstream_error as wt_from_upstream_error};
use crate::host::{server_runtime, sessions};
use crate::panic_guard;
use crate::payload_buffer::PayloadBuffer;
use crate::session::{
    accept_bidi_stream_for_session, accept_uni_stream_for_session, create_bidi_stream_for_session,
    create_uni_stream_for_session, discard_bidi_streams_for_session, discard_datagram_for_session,
    discard_datagrams_for_session, discard_uni_streams_for_session, handle_bidi_probe_for_session,
    handle_uni_probe_for_session, open_bidi_stream_within, open_uni_stream_within,
    read_datagram_batch_for_session, read_datagram_for_session, send_datagram_batch_for_session,
    session_metrics_for_handle,
};
use crate::session_registry::{self, Arrival, OpenAttempt, ZeroRttState};

#[napi]
pub struct SessionHandle {
    pub(super) id: std::sync::Arc<str>,
    peer_ip: String,
    peer_port: u32,
    /// This session's owner counter block, resolved once at construction.
    pub(super) ops: std::sync::Arc<crate::async_ops::OwnerAsyncOps>,
    /// This session's metrics block, resolved once at construction so the
    /// counters outlive the registry entry. It holds the atomics only.
    pub(super) metrics: Option<std::sync::Arc<session_registry::SessionMetrics>>,
    /// The session's 0-RTT state, resolved once at construction so it
    /// outlives the registry entry. A handle whose id had no entry gets its
    /// own [`ZeroRtt::Off`](session_registry::ZeroRtt::Off) state.
    zero_rtt: ZeroRttState,
}

#[napi]
impl SessionHandle {
    #[napi(constructor)]
    pub fn new(id: String, peer_ip: String, peer_port: u32) -> Self {
        let ops = &crate::host::engine().async_ops;
        let ops = match sessions().owner_of(&id) {
            Some(owner) => ops.owner_ops(owner),
            None => ops.orphan_ops(),
        };
        let metrics = sessions().get_session_metrics(&id);
        let zero_rtt = sessions()
            .zero_rtt_state(&id)
            .unwrap_or_else(|| ZeroRttState::new(Arrival::Ordinary));
        Self {
            id: id.into(),
            peer_ip,
            peer_port,
            ops,
            metrics,
            zero_rtt,
        }
    }

    #[napi(getter)]
    pub fn id(&self) -> String {
        self.id.to_string()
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
        self.zero_rtt.get() != session_registry::ZeroRtt::Off
    }

    #[napi(getter, js_name = "accepted0Rtt")]
    pub fn accepted_0rtt(&self) -> bool {
        self.has_0rtt()
    }

    #[napi(getter, js_name = "handshakeConfirmed")]
    pub fn handshake_confirmed(&self) -> bool {
        self.zero_rtt.get() != session_registry::ZeroRtt::Early
    }

    #[napi]
    pub fn connection_stats(&self) -> NapiReturn<Option<crate::metrics_napi::QuicConnectionStats>> {
        self.connection_stats_impl()
    }

    #[napi]
    pub fn close(&self, code: Option<u32>, reason: Option<String>) -> NapiReturn<()> {
        self.close_impl(code, reason)
    }

    #[napi]
    pub fn drain(&self) -> NapiReturn<()> {
        sessions().drain_session(&self.id);
        Ok(())
    }

    #[napi(js_name = "goAway")]
    pub fn go_away(&self) -> NapiReturn<()> {
        sessions().send_goaway(&self.id);
        Ok(())
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn wait_draining(&self, env: Env) -> Result<JsObject> {
        self.wait_draining_impl(env)
    }

    #[napi(js_name = "trySendDatagram")]
    pub fn try_send_datagram(&self, data: Buffer) -> Option<String> {
        crate::session::try_send_datagram_for_session(sessions(), &self.id, data.as_ref())
            .err()
            .map(|refusal| refusal.code().to_string())
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn send_datagram(&self, env: Env, data: Buffer) -> Result<JsObject> {
        let bytes = data.as_ref().to_vec();
        // Takes the send's place in line now, on the JS thread, so parked
        // sends keep the order they were made in.
        let send = crate::session::begin_datagram_send(sessions(), &self.id, &bytes);
        self.spawn_counted(env, AsyncOpKind::Datagram, async move {
            send.finish(&bytes).await
        })
    }

    #[napi(ts_return_type = "Promise<DatagramBatchResult>")]
    pub fn send_datagram_batch(
        &self,
        env: Env,
        data: Vec<Uint8Array>,
        elapsed_ms: Option<u32>,
    ) -> Result<JsObject> {
        self.send_datagram_batch_impl(env, data, elapsed_ms)
    }

    #[napi(ts_return_type = "Promise<Buffer | null>")]
    pub fn read_datagram(&self, env: Env) -> Result<JsObject> {
        let id = self.id.clone();
        self.spawn_counted(env, AsyncOpKind::Datagram, async move {
            Ok(read_datagram_for_session(sessions(), &id)
                .await?
                .map(PayloadBuffer::from))
        })
    }

    #[napi(ts_return_type = "Promise<Uint8Array[] | null>")]
    pub fn read_datagram_batch(&self, env: Env, max: u32) -> Result<JsObject> {
        let id = self.id.clone();
        self.spawn_counted(env, AsyncOpKind::Datagram, async move {
            Ok(read_datagram_batch_for_session(sessions(), &id, max)
                .await?
                .map(|batch| -> Vec<PayloadBuffer> { batch.into_iter().map(Into::into).collect() }))
        })
    }

    #[napi(ts_return_type = "Promise<boolean | null>")]
    pub fn discard_datagram(&self, env: Env, timeout_ms: Option<u32>) -> Result<JsObject> {
        let id = self.id.clone();
        let timeout = timeout_ms.map(|ms| std::time::Duration::from_millis(ms.into()));
        self.spawn_counted(env, AsyncOpKind::Datagram, async move {
            discard_datagram_for_session(sessions(), &id, timeout).await
        })
    }

    #[napi(ts_return_type = "Promise<number | null>")]
    pub fn discard_datagrams(&self, env: Env, timeout_ms: Option<u32>) -> Result<JsObject> {
        self.discard_count_impl(env, AsyncOpKind::Datagram, timeout_ms, |id, t| async move {
            discard_datagrams_for_session(sessions(), &id, t).await
        })
    }

    #[napi(ts_return_type = "Promise<number | null>")]
    pub fn discard_bidi_streams(&self, env: Env, timeout_ms: Option<u32>) -> Result<JsObject> {
        self.discard_count_impl(env, AsyncOpKind::Stream, timeout_ms, |id, t| async move {
            discard_bidi_streams_for_session(sessions(), &id, t).await
        })
    }

    #[napi(ts_return_type = "Promise<number | null>")]
    pub fn discard_uni_streams(&self, env: Env, timeout_ms: Option<u32>) -> Result<JsObject> {
        self.discard_count_impl(env, AsyncOpKind::Stream, timeout_ms, |id, t| async move {
            discard_uni_streams_for_session(sessions(), &id, t).await
        })
    }

    #[napi(js_name = "enableBidiDiscard")]
    pub fn enable_bidi_discard(&self) {
        let _ = sessions().enable_bidi_discard(&self.id);
    }

    #[napi(js_name = "enableUniDiscard")]
    pub fn enable_uni_discard(&self) {
        let _ = sessions().enable_uni_discard(&self.id);
    }

    #[napi(ts_return_type = "Promise<ClientBidiStreamHandle>")]
    pub fn create_bidi_stream(&self, env: Env) -> Result<JsObject> {
        let id = self.id.clone();
        self.spawn_on_runtime(env, AsyncOpKind::Stream, async move {
            create_bidi_stream_for_session(sessions(), &id, OpenAttempt::First)
                .await
                .map(ClientBidiStreamHandle::from)
        })
    }

    /// `createBidiStream`, waiting for a slot or the peer's credit for up to
    /// `ms`. `refused`: the caller's open was just refused at a limit of ours,
    /// so another refusal is not counted again.
    #[napi(ts_return_type = "Promise<ClientBidiStreamHandle>")]
    pub fn open_bidi_stream_within(&self, env: Env, ms: u32, refused: bool) -> Result<JsObject> {
        let id = self.id.clone();
        self.spawn_on_runtime(env, AsyncOpKind::Stream, async move {
            open_bidi_stream_within(sessions(), id, ms, OpenAttempt::after(refused))
                .await
                .map(ClientBidiStreamHandle::from)
        })
    }

    #[napi(ts_return_type = "Promise<ClientBidiStreamHandle | null>")]
    pub fn accept_bidi_stream(&self, env: Env) -> Result<JsObject> {
        let id = self.id.clone();
        self.spawn_on_runtime(env, AsyncOpKind::Stream, async move {
            accept_bidi_stream_for_session(sessions(), &id)
                .await
                .map(|stream| stream.map(ClientBidiStreamHandle::from))
        })
    }

    #[napi(js_name = "handleBidiProbe", ts_return_type = "Promise<boolean>")]
    pub fn handle_bidi_probe(&self, env: Env) -> Result<JsObject> {
        let id = self.id.clone();
        self.spawn_on_runtime(env, AsyncOpKind::Stream, async move {
            handle_bidi_probe_for_session(sessions(), &id).await
        })
    }

    #[napi(ts_return_type = "Promise<ClientUniSendHandle>")]
    pub fn create_uni_stream(&self, env: Env) -> Result<JsObject> {
        let id = self.id.clone();
        self.spawn_on_runtime(env, AsyncOpKind::Stream, async move {
            create_uni_stream_for_session(sessions(), &id, OpenAttempt::First)
                .await
                .map(ClientUniSendHandle::from)
        })
    }

    /// `createUniStream`, waiting as `openBidiStreamWithin` does.
    #[napi(ts_return_type = "Promise<ClientUniSendHandle>")]
    pub fn open_uni_stream_within(&self, env: Env, ms: u32, refused: bool) -> Result<JsObject> {
        let id = self.id.clone();
        self.spawn_on_runtime(env, AsyncOpKind::Stream, async move {
            open_uni_stream_within(sessions(), id, ms, OpenAttempt::after(refused))
                .await
                .map(ClientUniSendHandle::from)
        })
    }

    #[napi(ts_return_type = "Promise<ClientUniRecvHandle | null>")]
    pub fn accept_uni_stream(&self, env: Env) -> Result<JsObject> {
        let id = self.id.clone();
        self.spawn_on_runtime(env, AsyncOpKind::Stream, async move {
            accept_uni_stream_for_session(sessions(), &id)
                .await
                .map(|stream| stream.map(ClientUniRecvHandle::from))
        })
    }

    #[napi(js_name = "handleUniProbe", ts_return_type = "Promise<number>")]
    pub fn handle_uni_probe(&self, env: Env) -> Result<JsObject> {
        let id = self.id.clone();
        self.spawn_on_runtime(env, AsyncOpKind::Stream, async move {
            handle_uni_probe_for_session(sessions(), &id).await
        })
    }

    #[napi]
    pub fn metrics_snapshot(&self) -> NapiReturn<crate::metrics_napi::SessionMetricsSnapshot> {
        self.metrics_snapshot_impl()
    }
}

mod ops;

#[cfg(test)]
#[path = "session_napi_handle_tests.rs"]
mod handle_tests;
#[cfg(test)]
#[path = "session_napi_tests.rs"]
mod tests;

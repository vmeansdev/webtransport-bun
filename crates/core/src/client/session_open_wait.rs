//! Client stream opens that wait for a slot or the peer's credit.

use super::ClientSession;
use super::session::request;
use crate::client_stream::{BidiStream, UniSendStream};
use crate::error::{WtCode, WtError, WtResult};
use crate::session_registry::OpenAttempt;
use crate::stream_open_wait::open_within;
use std::future::Future;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

impl ClientSession {
    /// [`Self::create_bidi_stream`], waiting for a stream slot or the peer's
    /// credit for up to `timeout_ms`.
    pub fn open_bidi_stream_within(
        &self,
        timeout_ms: u32,
        attempt: OpenAttempt,
    ) -> impl Future<Output = WtResult<BidiStream>> + Send + use<> {
        let opened = self.open_stream_within(&self.stream_open_bi_tx, timeout_ms, attempt);
        async move { opened.await.inspect(|stream| stream.mark_delivered()) }
    }

    /// [`Self::create_uni_stream`], waiting as
    /// [`Self::open_bidi_stream_within`] does.
    pub fn open_uni_stream_within(
        &self,
        timeout_ms: u32,
        attempt: OpenAttempt,
    ) -> impl Future<Output = WtResult<UniSendStream>> + Send + use<> {
        let opened = self.open_stream_within(&self.stream_open_uni_tx, timeout_ms, attempt);
        async move { opened.await.inspect(|stream| stream.mark_delivered()) }
    }

    /// Owns what it waits on, never the handle, which it can outlive.
    fn open_stream_within<T: Send + 'static>(
        &self,
        requests: &mpsc::Sender<oneshot::Sender<WtResult<T>>>,
        timeout_ms: u32,
        attempt: OpenAttempt,
    ) -> impl Future<Output = WtResult<T>> + Send + use<T> {
        let requests = requests.clone();
        let closed = Arc::clone(&self.closed);
        let metrics = Arc::clone(&self.client_metrics);
        async move {
            let lifecycle = &metrics.stream_budget.lifecycle;
            let watch_slots = || {
                let mut slots = metrics.slot_freed.subscribe();
                move |deadline| async move {
                    let closing = lifecycle.closing();
                    if lifecycle.is_closed() {
                        return Err(WtError::exact("E_SESSION_CLOSED"));
                    }
                    tokio::select! {
                        biased;
                        _ = closing => Err(WtError::exact("E_SESSION_CLOSED")),
                        _ = slots.changed() => Ok(()),
                        _ = tokio::time::sleep_until(deadline) => {
                            Err(WtError::bare(WtCode::EBackpressureTimeout))
                        }
                    }
                }
            };
            let open = |_| async { request(&requests, &closed).await? };
            open_within(timeout_ms, attempt, open, watch_slots).await
        }
    }
}

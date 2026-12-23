//! A connected client session: what a language binding holds and calls.

use super::{
    AcceptBiReq, AcceptUniReq, ClientDatagramReadState, ClientDatagramSendState, ClientMetrics,
    ClientSendLine, CloseSignal, OpenBiReq, OpenUniReq, SessionTransport,
    effective_max_datagram_size, mark_client_closed_and_notify, note_closing_connection,
};
use crate::client_stream::{BidiStream, UniRecvStream, UniSendStream};
use crate::engine::EngineRef;
use crate::error::{AcceptRefusal, WtResult, from_upstream_error as wt_from_upstream_error};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, oneshot};

/// A cheap handle: clones share one session, which ends when it is closed or
/// the last of them is dropped.
#[derive(Clone)]
pub struct ClientSession {
    pub(super) engine: EngineRef,
    pub id: String,
    pub peer_ip: String,
    pub peer_port: u32,
    pub(super) dgram_send_tx: mpsc::Sender<Vec<u8>>,
    pub(super) dgram_recv_rx: Arc<TokioMutex<mpsc::Receiver<bytes::Bytes>>>,
    pub(super) datagram_budget_bytes: u64,
    pub(super) backpressure_timeout_ms: u64,
    pub(super) max_datagram_size: usize,
    pub(super) stream_open_bi_tx: mpsc::Sender<OpenBiReq>,
    pub(super) stream_open_uni_tx: mpsc::Sender<OpenUniReq>,
    pub(super) stream_accept_bi_tx: mpsc::Sender<AcceptBiReq>,
    pub(super) stream_accept_uni_tx: mpsc::Sender<AcceptUniReq>,
    pub(super) close_tx: Arc<CloseSignal>,
    pub(super) client_metrics: Arc<ClientMetrics>,
    pub(super) closed: Arc<AtomicBool>,
    pub(super) datagram_lifecycle_notify: Arc<Notify>,
    /// The connection, for wire-level stats, drain and close; empty for
    /// detached/test handles and once the session has ended.
    pub transport: Arc<SessionTransport>,
    /// The order of this session's datagram sends that wait.
    pub(super) send_line: Arc<ClientSendLine>,
    pub(super) zero_rtt: Option<crate::zero_rtt::ZeroRttHandleState>,
}

impl ClientSession {
    pub fn has_0rtt(&self) -> bool {
        self.zero_rtt.as_ref().is_some_and(|z| z.has_0rtt)
    }

    pub fn accepted_0rtt(&self) -> bool {
        self.zero_rtt
            .as_ref()
            .is_some_and(|z| z.has_0rtt && z.accepted.get().copied() == Some(true))
    }

    pub fn handshake_confirmed(&self) -> bool {
        match self.zero_rtt.as_ref() {
            Some(z) => z.accepted.get().is_some(),
            None => true,
        }
    }

    /// Its counters, and the one lifecycle everything on it watches.
    pub(crate) fn stream_budget(&self) -> Arc<crate::session_registry::SessionMetrics> {
        Arc::clone(&self.client_metrics.stream_budget)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Whether the session has ended, or was closed from this side.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Closes the session by code and reason without keeping it open: the
    /// session's own handles do that.
    pub fn close_signal(&self) -> std::sync::Weak<CloseSignal> {
        Arc::downgrade(&self.close_tx)
    }

    /// None once the session has ended.
    pub fn connection_stats(&self) -> Option<crate::metrics::QuicConnectionStats> {
        if self.closed.load(Ordering::Relaxed) {
            return None;
        }
        let budget_drops = self
            .client_metrics
            .datagrams_dropped
            .load(Ordering::Relaxed);
        self.transport.conn().map(|conn| {
            let mut stats = crate::metrics::quic_stats_from_conn(&conn);
            stats.datagrams_dropped_incoming += budget_drops;
            stats
        })
    }

    pub fn max_datagram_size(&self) -> u32 {
        effective_max_datagram_size(self.max_datagram_size, self.transport.max_datagram_size())
    }

    pub fn path_max_datagram_size(&self) -> Option<u32> {
        self.transport.max_datagram_size().map(|n| n as u32)
    }

    /// Ask the peer to wind the session down.
    pub fn drain(&self) {
        if let Some(conn) = self.transport.conn() {
            conn.drain_session();
        }
    }

    pub fn datagram_send_state(&self) -> Option<ClientDatagramSendState> {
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

    pub fn metrics_snapshot(&self) -> crate::metrics::SessionMetricsSnapshot {
        if let Some(conn) = self.transport.conn() {
            self.client_metrics.latch_transport_drops(&conn);
        }
        let writes = &self.client_metrics.stream_budget;
        crate::metrics::SessionMetricsSnapshot {
            datagrams_in: self.client_metrics.datagrams_in.load(Ordering::Relaxed),
            datagrams_out: self.client_metrics.datagrams_out.load(Ordering::Relaxed),
            streams_active: self.client_metrics.streams_active.load(Ordering::Relaxed) as u32,
            queued_bytes: self.client_metrics.queued_bytes_total(),
            stream_write_wait_count: writes.stream_write_wait_count.load(Ordering::Relaxed),
            stream_write_timeout_count: writes.stream_write_timeout_count.load(Ordering::Relaxed),
            streams_abandoned: self
                .client_metrics
                .streams_abandoned
                .load(Ordering::Relaxed),
            datagrams_dropped_outgoing: Some(
                self.client_metrics
                    .datagrams_dropped_outgoing
                    .load(Ordering::Relaxed),
            ),
            datagrams_dropped_incoming: Some(self.client_metrics.datagrams_dropped_incoming()),
        }
    }

    // The stream requests own a clone of their queue's sender, never the
    // handle: the promise awaiting one can outlive the handle (a worker torn
    // down with the request in flight finalizes it).
    pub fn create_bidi_stream(&self) -> impl Future<Output = WtResult<BidiStream>> + Send + use<> {
        let reply = request(&self.stream_open_bi_tx, &self.closed);
        async move {
            let handle = reply.await??;
            handle.mark_delivered();
            Ok(handle)
        }
    }

    pub fn create_uni_stream(
        &self,
    ) -> impl Future<Output = WtResult<UniSendStream>> + Send + use<> {
        let reply = request(&self.stream_open_uni_tx, &self.closed);
        async move {
            let handle = reply.await??;
            handle.mark_delivered();
            Ok(handle)
        }
    }

    pub fn accept_bidi_stream(
        &self,
    ) -> impl Future<Output = WtResult<Option<BidiStream>>> + Send + use<> {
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

    pub fn accept_uni_stream(
        &self,
    ) -> impl Future<Output = WtResult<Option<UniRecvStream>>> + Send + use<> {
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

    pub fn datagram_read_state(&self) -> ClientDatagramReadState {
        ClientDatagramReadState {
            rx: Arc::clone(&self.dgram_recv_rx),
            metrics: Arc::clone(&self.client_metrics),
            closed: Arc::clone(&self.closed),
            lifecycle_notify: Arc::clone(&self.datagram_lifecycle_notify),
        }
    }

    pub fn close(&self, code: u32, reason: String) {
        mark_client_closed_and_notify(&self.closed, &self.datagram_lifecycle_notify);
        if self.close_tx.is_unheard() {
            crate::report_channel_closed("client close signal");
        }
        if !self.close_tx.ask(code, &reason) {
            return;
        }
        if let Some((conn, endpoint)) = self.transport.get() {
            note_closing_connection(&self.engine, &conn, endpoint.as_ref());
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
) -> impl Future<Output = WtResult<R>> + Send + use<R> {
    // The close callback can run before the forwarder drains and the
    // request workers exit. Reject at invocation even if the queue is live.
    let requests = (!closed.load(Ordering::Acquire)).then(|| requests.clone());
    async move {
        let requests = requests.ok_or_else(|| crate::error::WtError::exact("E_SESSION_CLOSED"))?;
        let (reply_tx, reply_rx) = oneshot::channel();
        requests
            .send(reply_tx)
            .await
            .map_err(|_| crate::error::WtError::exact("E_SESSION_CLOSED"))?;
        crate::queued_reply::queued_reply(&requests, reply_rx)
            .await
            .ok_or_else(|| crate::error::WtError::exact("E_SESSION_CLOSED"))
    }
}

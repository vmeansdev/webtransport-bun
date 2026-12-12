//! Client session task bootstrap (datagram send/recv forwarders and close settle).

use super::session_streams::spawn_client_stream_tasks;
use super::session_transport::CONNECTION_GONE_WAIT;
use super::until_ended;
use super::{
    client_recv_payload, finalize_client_terminal_state, run_client_datagram_forwarder,
    settle_client_receive_accounting_after_close, AcceptBiReq, AcceptUniReq, ClientEndpoint,
    ClientMetrics, ClientSessionClosed, ClientSessionHandle, ForwarderDoneGuard, OpenBiReq,
    OpenUniReq, SessionTransport, CLIENT_DATAGRAM_RECV_CAPACITY,
};
use crate::client_pool::PoolReleaseGuard;
use crate::client_stream::StreamBudget;
use crate::server_metrics::ServerMetrics;
use crate::CLIENT_RUNTIME;
use napi::threadsafe_function::{ErrorStrategy, ThreadsafeFunction};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, watch, Mutex as TokioMutex};

impl ClientSessionHandle {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_session_task(
        id: String,
        peer_ip: String,
        peer_port: u32,
        conn: wtransport::Connection,
        endpoint: Option<Arc<ClientEndpoint>>,
        _release_guard: Option<PoolReleaseGuard>,
        on_closed: Option<ThreadsafeFunction<ClientSessionClosed, ErrorStrategy::Fatal>>,
        backpressure_timeout_ms: u64,
        limits: crate::limits::Limits,
        zero_rtt: Option<crate::zero_rtt::ZeroRttHandleState>,
        log_channel: Option<crate::client_log::ClientLogChannel>,
    ) -> Self {
        let (dgram_send_tx, mut dgram_send_rx) = mpsc::channel::<Vec<u8>>(256);
        let (dgram_recv_tx, dgram_recv_rx) =
            mpsc::channel::<bytes::Bytes>(CLIENT_DATAGRAM_RECV_CAPACITY);
        let dgram_recv_rx = Arc::new(TokioMutex::new(dgram_recv_rx));
        let (open_bi_tx, open_bi_rx) = mpsc::channel::<OpenBiReq>(8);
        let (open_uni_tx, open_uni_rx) = mpsc::channel::<OpenUniReq>(8);
        let (accept_bi_tx, accept_bi_rx) = mpsc::channel::<AcceptBiReq>(8);
        let (accept_uni_tx, accept_uni_rx) = mpsc::channel::<AcceptUniReq>(8);
        let (close_tx, mut close_rx) = watch::channel((0u32, String::new()));
        let log = log_channel
            .as_ref()
            .map(|chan| chan.for_session(&id, &peer_ip, peer_port));
        let cm = Arc::new(ClientMetrics {
            log: log.clone(),
            ..ClientMetrics::default()
        });
        // The session's one ended flag: its stream budgets read it too.
        let closed_flag = cm.stream_budget.lifecycle.flag();
        let lifecycle_notify = cm.stream_budget.lifecycle.notifier();

        let budget_metrics = Arc::new(ServerMetrics::default());
        let session_metrics = Arc::clone(&cm.stream_budget);
        let max_global = limits.max_queued_bytes_global;
        let max_session = limits.max_queued_bytes_per_session;
        let max_stream = limits.max_queued_bytes_per_stream;
        let max_streams_bidi = limits.max_streams_per_session_bidi;
        let max_streams_uni = limits.max_streams_per_session_uni;
        let datagram_budget_bytes = std::cmp::min(max_global, max_session);
        let transport = Arc::new(SessionTransport::new(conn.clone(), endpoint));
        // Ends the request loops below with the session. They otherwise wait
        // on senders the JavaScript handle owns, keeping their connection
        // clones (and so the UDP socket) until it is garbage collected.
        let (ended_tx, ended_rx) = watch::channel(false);

        let handle = Self {
            id: id.clone(),
            peer_ip,
            peer_port,
            dgram_send_tx: Some(dgram_send_tx),
            dgram_recv_rx: Arc::clone(&dgram_recv_rx),
            datagram_budget_bytes,
            backpressure_timeout_ms,
            max_datagram_size: limits.max_datagram_size,
            stream_open_bi_tx: Some(open_bi_tx),
            stream_open_uni_tx: Some(open_uni_tx),
            stream_accept_bi_tx: Some(accept_bi_tx),
            stream_accept_uni_tx: Some(accept_uni_tx),
            close_tx: Some(Arc::new(close_tx)),
            client_metrics: Arc::clone(&cm),
            closed: Arc::clone(&closed_flag),
            datagram_lifecycle_notify: Arc::clone(&lifecycle_notify),
            transport: Arc::clone(&transport),
            send_line: Default::default(),
            zero_rtt,
        };

        let make_budget = move || StreamBudget {
            server_metrics: Arc::clone(&budget_metrics),
            session_metrics: Arc::clone(&session_metrics),
            stream_queued: Arc::new(AtomicU64::new(0)),
            max_global,
            max_session,
            max_stream,
            capacity_notify: StreamBudget::new_notify(),
            direction: crate::client_stream::BudgetDirection::Receive,
            backpressure_timeout_ms,
            client_log: log.clone(),
        };

        CLIENT_RUNTIME.spawn(async move {
            let _guard = _release_guard;
            // The only strong sender left once connect has returned: it goes
            // when this task ends, and with it the batcher and the JS callback.
            let _log_channel = log_channel;
            let conn_dgram_send = conn.clone();
            let conn_dgram_recv = conn.clone();
            let conn_closed = conn.clone();

            let cm_send = Arc::clone(&cm);
            let mut ended = ended_rx.clone();
            crate::panic_guard::spawn_quic_task_scoped(
                crate::panic_guard::PanicScope::Conn(conn.clone()),
                async move {
                    while let Some(bytes) = until_ended(&mut ended, dgram_send_rx.recv()).await {
                        let sz = bytes.len() as u64;
                        cm_send.queued_bytes.fetch_sub(sz, Ordering::Relaxed);
                        match conn_dgram_send.send_datagram(bytes.as_slice()) {
                            Ok(_) => {
                                cm_send.datagrams_out.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(
                                wtransport::error::SendDatagramError::NotConnected
                                | wtransport::error::SendDatagramError::UnsupportedByPeer
                                | wtransport::error::SendDatagramError::TooLarge,
                            ) => break,
                        }
                    }
                    while let Ok(bytes) = dgram_send_rx.try_recv() {
                        cm_send
                            .queued_bytes
                            .fetch_sub(bytes.len() as u64, Ordering::Relaxed);
                    }
                },
            );

            let cm_recv = Arc::clone(&cm);
            let recv_rx = Arc::clone(&dgram_recv_rx);
            let recv_closed = Arc::clone(&closed_flag);
            let recv_notify = Arc::clone(&lifecycle_notify);
            let (forwarder_done, forwarder_exited) = ForwarderDoneGuard::new();
            crate::panic_guard::spawn_quic_task_scoped(
                crate::panic_guard::PanicScope::Conn(conn.clone()),
                async move {
                    let _done = forwarder_done;
                    let source = &conn_dgram_recv;
                    let depth_probe = dgram_recv_tx.clone();
                    let depth_probe = &depth_probe;
                    run_client_datagram_forwarder(
                        move || async move {
                            source.receive_datagram().await.ok().map(|dgram| {
                                let depth = CLIENT_DATAGRAM_RECV_CAPACITY
                                    .saturating_sub(depth_probe.capacity());
                                client_recv_payload(dgram, depth)
                            })
                        },
                        dgram_recv_tx,
                        recv_rx,
                        cm_recv,
                        datagram_budget_bytes,
                        recv_closed,
                        recv_notify,
                    )
                    .await;
                },
            );

            spawn_client_stream_tasks(
                &conn,
                &cm,
                make_budget,
                max_streams_bidi,
                max_streams_uni,
                open_bi_rx,
                open_uni_rx,
                accept_bi_rx,
                accept_uni_rx,
                &ended_rx,
            );

            let (close_code, close_reason) = tokio::select! {
                close_err = conn_closed.closed() => {
                    let info = crate::resolve_close_info(&conn_closed, &close_err).await;
                    cm.log(crate::client_log::ClientLogEvent::SessionEnded {
                        reason: info.1.as_deref(),
                    });
                    info
                }
                _ = close_rx.changed() => {
                    let (code, reason) = close_rx.borrow().clone();
                    conn_closed.close_session(code, &reason);
                    (Some(code), Some(reason))
                }
            };
            cm.latch_transport_drops(&conn_closed);
            settle_client_receive_accounting_after_close(
                &dgram_recv_rx,
                &cm,
                &closed_flag,
                &lifecycle_notify,
                forwarder_exited,
                || {
                    finalize_client_terminal_state(
                        &id,
                        &closed_flag,
                        &lifecycle_notify,
                        close_code,
                        close_reason,
                        on_closed.as_ref(),
                    );
                },
            )
            .await;
            ended_tx.send_replace(true);
            transport.release();
            let _ = tokio::time::timeout(CONNECTION_GONE_WAIT, conn_closed.closed()).await;
            transport.gone.mark();
        });

        handle
    }
}

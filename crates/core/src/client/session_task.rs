//! Client session task bootstrap (datagram send/recv forwarders and close settle).

use super::session_streams::{StreamCaps, StreamRequests, spawn_client_stream_tasks};
use super::terminal::ClientTerminal;
use super::{
    AcceptBiReq, AcceptUniReq, CLIENT_DATAGRAM_RECV_CAPACITY, ClientMetrics, ClientSession,
    ClientSessionClosed, CloseSignal, ForwarderDoneGuard, OpenBiReq, OpenUniReq, SessionTransport,
    client_recv_payload, run_client_datagram_forwarder, run_client_datagram_sender,
};
use crate::client_stream::{BridgeRuntime, StreamBudget};
use crate::engine::{EngineRef, OpenHandles};
use crate::panic_guard::catch_task_panic;
use crate::server_metrics::ServerMetrics;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use tokio::sync::{Mutex as TokioMutex, mpsc, watch};

impl ClientSession {
    pub(crate) fn spawn_session_task(
        engine: &EngineRef,
        connected: super::ConnectedSession,
        on_closed: impl FnOnce(ClientSessionClosed) + Send + 'static,
        backpressure_timeout_ms: u64,
        limits: crate::limits::Limits,
        log_channel: Option<crate::client_log::ClientLogChannel>,
    ) -> Self {
        let super::ConnectedSession {
            id,
            peer_ip,
            peer_port,
            conn,
            endpoint,
            release_guard: _release_guard,
            zero_rtt,
        } = connected;
        let (dgram_send_tx, dgram_send_rx) = mpsc::channel::<Vec<u8>>(256);
        let (dgram_recv_tx, dgram_recv_rx) =
            mpsc::channel::<bytes::Bytes>(CLIENT_DATAGRAM_RECV_CAPACITY);
        let dgram_recv_rx = Arc::new(TokioMutex::new(dgram_recv_rx));
        let (open_bi_tx, open_bi_rx) = mpsc::channel::<OpenBiReq>(8);
        let (open_uni_tx, open_uni_rx) = mpsc::channel::<OpenUniReq>(8);
        let (accept_bi_tx, accept_bi_rx) = mpsc::channel::<AcceptBiReq>(8);
        let (accept_uni_tx, accept_uni_rx) = mpsc::channel::<AcceptUniReq>(8);
        let (close_tx, mut close_rx) = CloseSignal::channel();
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
            engine: Arc::clone(engine),
            id: id.clone(),
            peer_ip,
            peer_port,
            dgram_send_tx,
            dgram_recv_rx: Arc::clone(&dgram_recv_rx),
            datagram_budget_bytes,
            backpressure_timeout_ms,
            max_datagram_size: limits.max_datagram_size,
            stream_open_bi_tx: open_bi_tx,
            stream_open_uni_tx: open_uni_tx,
            stream_accept_bi_tx: accept_bi_tx,
            stream_accept_uni_tx: accept_uni_tx,
            close_tx: Arc::new(close_tx),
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

        let mut terminal = ClientTerminal {
            id,
            conn: conn.clone(),
            transport,
            ended: ended_tx,
            datagrams: Arc::clone(&dgram_recv_rx),
            metrics: Arc::clone(&cm),
            closed: Arc::clone(&closed_flag),
            lifecycle_notify: Arc::clone(&lifecycle_notify),
            close: None,
            on_closed: Some(on_closed),
        };
        let runtime = BridgeRuntime::Client {
            engine: Arc::clone(engine),
        };
        let open = OpenHandles::note_client(engine, &handle.id, &handle.close_tx);
        engine.client_runtime().spawn(async move {
            let _open = open;
            let _guard = _release_guard;
            // The only strong sender left once connect has returned: it goes
            // when this task ends, and with it the batcher and the JS callback.
            let _log_channel = log_channel;
            let session = async {
                let conn_dgram_recv = conn.clone();
                let conn_closed = conn.clone();

                crate::panic_guard::spawn_quic_task_scoped(
                    crate::panic_guard::PanicScope::Conn(conn.clone()),
                    run_client_datagram_sender(
                        conn.clone(),
                        dgram_send_rx,
                        Arc::clone(&cm),
                        ended_rx.clone(),
                    ),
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
                    runtime,
                    &conn,
                    &cm,
                    make_budget,
                    StreamCaps {
                        bidi: max_streams_bidi,
                        uni: max_streams_uni,
                    },
                    StreamRequests {
                        open_bi: open_bi_rx,
                        open_uni: open_uni_rx,
                        accept_bi: accept_bi_rx,
                        accept_uni: accept_uni_rx,
                    },
                    &ended_rx,
                );

                terminal.close = Some(tokio::select! {
                    // First, so that a close from here reports its own code
                    // also when the connection is already gone.
                    biased;
                    (code, reason) = close_rx.asked() => {
                        conn_closed.close_session(code, &reason);
                        (Some(code), Some(reason))
                    }
                    close_err = conn_closed.closed() => {
                        let info = crate::resolve_close_info(&conn_closed, &close_err).await;
                        cm.log(crate::client_log::ClientLogEvent::SessionEnded {
                            reason: info.1.as_deref(),
                        });
                        info
                    }
                });
                cm.latch_transport_drops(&conn_closed);
                terminal.settle(forwarder_exited).await;
            };
            if catch_task_panic("client session", session).await.is_none() {
                terminal.settle_after_panic().await;
            }
        });

        handle
    }
}

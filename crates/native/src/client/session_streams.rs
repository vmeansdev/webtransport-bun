//! Client background tasks for opening and accepting bidi/uni streams.

use super::{accept_admitted, AcceptBiReq, AcceptUniReq, ClientMetrics, OpenBiReq, OpenUniReq};
use crate::client_stream::{
    spawn_uni_send_bridge_on, ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle,
    StreamBudget,
};
use crate::error::{connection_error_message, stream_opening_error_message};
use crate::CLIENT_RUNTIME;
use std::sync::Arc;
use tokio::sync::mpsc;

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_client_stream_tasks<F>(
    conn: &wtransport::Connection,
    cm: &Arc<ClientMetrics>,
    make_budget: F,
    max_streams_bidi: u64,
    max_streams_uni: u64,
    open_bi_rx: mpsc::Receiver<OpenBiReq>,
    open_uni_rx: mpsc::Receiver<OpenUniReq>,
    accept_bi_rx: mpsc::Receiver<AcceptBiReq>,
    accept_uni_rx: mpsc::Receiver<AcceptUniReq>,
) where
    F: Fn() -> StreamBudget + Clone + Send + 'static,
{
    spawn_open_bi_task(conn, cm, make_budget.clone(), max_streams_bidi, open_bi_rx);
    spawn_open_uni_task(conn, cm, make_budget.clone(), max_streams_uni, open_uni_rx);
    spawn_accept_bi_task(
        conn,
        cm,
        make_budget.clone(),
        max_streams_bidi,
        accept_bi_rx,
    );
    spawn_accept_uni_task(conn, cm, make_budget, max_streams_uni, accept_uni_rx);
}

fn spawn_open_bi_task<F>(
    conn: &wtransport::Connection,
    cm: &Arc<ClientMetrics>,
    make_budget: F,
    max_streams_bidi: u64,
    mut open_bi_rx: mpsc::Receiver<OpenBiReq>,
) where
    F: Fn() -> StreamBudget + Send + 'static,
{
    let conn_bi = conn.clone();
    let cm_bi = Arc::clone(cm);
    crate::panic_guard::spawn_quic_task_scoped(
        crate::panic_guard::PanicScope::Conn(conn.clone()),
        async move {
            while let Some(resp_tx) = open_bi_rx.recv().await {
                if !cm_bi.try_admit_stream(true, max_streams_bidi) {
                    if resp_tx.send(Err("E_LIMIT_EXCEEDED".to_string())).is_err() {
                        crate::report_channel_failure("client open_bidi response");
                    }
                    continue;
                }
                let slot = crate::client_stream::StreamGuard::client(Arc::clone(&cm_bi), true);
                let r = match conn_bi.open_bi().await {
                    Ok(opening) => match opening.await {
                        Ok((send, recv)) => Ok(ClientBidiStreamHandle::new_deferred_with_budget(
                            recv,
                            send,
                            slot,
                            make_budget(),
                            crate::client_stream::BridgeRuntime::Client,
                        )
                        .pending_delivery()),
                        Err(e) => Err(stream_opening_error_message(&e)),
                    },
                    Err(e) => Err(connection_error_message(&e)),
                };
                if resp_tx.send(r).is_err() {
                    crate::report_channel_failure("client open_bidi response");
                }
            }
        },
    );
}

fn spawn_open_uni_task<F>(
    conn: &wtransport::Connection,
    cm: &Arc<ClientMetrics>,
    make_budget: F,
    max_streams_uni: u64,
    mut open_uni_rx: mpsc::Receiver<OpenUniReq>,
) where
    F: Fn() -> StreamBudget + Send + 'static,
{
    let conn_uni = conn.clone();
    let cm_uni = Arc::clone(cm);
    crate::panic_guard::spawn_quic_task_scoped(
        crate::panic_guard::PanicScope::Conn(conn.clone()),
        async move {
            while let Some(resp_tx) = open_uni_rx.recv().await {
                if !cm_uni.try_admit_stream(false, max_streams_uni) {
                    if resp_tx.send(Err("E_LIMIT_EXCEEDED".to_string())).is_err() {
                        crate::report_channel_failure("client open_uni response");
                    }
                    continue;
                }
                let mut guard =
                    crate::client_stream::StreamGuard::client(Arc::clone(&cm_uni), false);
                let r = match conn_uni.open_uni().await {
                    Ok(opening) => match opening.await {
                        Ok(send) => {
                            let slot_watch = guard.abandoned_watch();
                            let budget = make_budget();
                            let (write_tx, write_err_slot) = spawn_uni_send_bridge_on(
                                &CLIENT_RUNTIME,
                                send,
                                Some(guard),
                                Some(budget.clone()),
                            );
                            Ok(ClientUniSendHandle::new_with_budget_and_slot(
                                write_tx,
                                Some(budget),
                                write_err_slot,
                            )
                            .watching_slot(slot_watch))
                        }
                        Err(e) => Err(stream_opening_error_message(&e)),
                    },
                    Err(e) => Err(connection_error_message(&e)),
                };
                if resp_tx.send(r).is_err() {
                    crate::report_channel_failure("client open_uni response");
                }
            }
        },
    );
}

fn spawn_accept_bi_task<F>(
    conn: &wtransport::Connection,
    cm: &Arc<ClientMetrics>,
    make_budget: F,
    max_streams_bidi: u64,
    mut accept_bi_rx: mpsc::Receiver<AcceptBiReq>,
) where
    F: Fn() -> StreamBudget + Send + 'static,
{
    let conn_accept_bi = conn.clone();
    let cm_accept_bi = Arc::clone(cm);
    crate::panic_guard::spawn_quic_task_scoped(
        crate::panic_guard::PanicScope::Conn(conn.clone()),
        async move {
            while let Some(resp_tx) = accept_bi_rx.recv().await {
                let r = match accept_admitted(
                    || conn_accept_bi.accept_bi(),
                    |(send, _recv): &mut (wtransport::SendStream, wtransport::RecvStream)| {
                        let _ = send.reset(0u32);
                    },
                    &cm_accept_bi,
                    true,
                    max_streams_bidi,
                )
                .await
                {
                    Ok(((send, recv), guard)) => {
                        Ok(ClientBidiStreamHandle::new_deferred_with_budget(
                            recv,
                            send,
                            guard,
                            make_budget(),
                            crate::client_stream::BridgeRuntime::Client,
                        )
                        .pending_delivery())
                    }
                    Err(e) => Err(connection_error_message(&e)),
                };
                if resp_tx.send(r).is_err() {
                    crate::report_channel_failure("client accept_bidi response");
                }
            }
        },
    );
}

fn spawn_accept_uni_task<F>(
    conn: &wtransport::Connection,
    cm: &Arc<ClientMetrics>,
    make_budget: F,
    max_streams_uni: u64,
    mut accept_uni_rx: mpsc::Receiver<AcceptUniReq>,
) where
    F: Fn() -> StreamBudget + Send + 'static,
{
    let conn_accept_uni = conn.clone();
    let cm_accept_uni = Arc::clone(cm);
    crate::panic_guard::spawn_quic_task_scoped(
        crate::panic_guard::PanicScope::Conn(conn.clone()),
        async move {
            while let Some(resp_tx) = accept_uni_rx.recv().await {
                let r = match accept_admitted(
                    || conn_accept_uni.accept_uni(),
                    |_recv: &mut wtransport::RecvStream| {},
                    &cm_accept_uni,
                    false,
                    max_streams_uni,
                )
                .await
                {
                    Ok((recv, guard)) => Ok(ClientUniRecvHandle::new_deferred_with_budget(
                        recv,
                        guard,
                        make_budget(),
                        crate::client_stream::BridgeRuntime::Client,
                    )
                    .pending_delivery()),
                    Err(e) => Err(connection_error_message(&e)),
                };
                if resp_tx.send(r).is_err() {
                    crate::report_channel_failure("client accept_uni response");
                }
            }
        },
    );
}

//! Client background tasks for opening and accepting bidi/uni streams.

use super::{
    accept_admitted, until_ended, AcceptBiReq, AcceptUniReq, ClientMetrics, OpenBiReq, OpenUniReq,
};
use crate::client_stream::{
    spawn_uni_send_bridge_on, ClientBidiStreamHandle, ClientUniRecvHandle, ClientUniSendHandle,
    StreamBudget,
};
use crate::error::{connection_error_message, stream_opening_error_message};
use crate::CLIENT_RUNTIME;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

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
    ended: &watch::Receiver<bool>,
) where
    F: Fn() -> StreamBudget + Clone + Send + 'static,
{
    let budget = make_budget.clone();
    spawn_open_bi_task(
        conn,
        cm,
        budget,
        max_streams_bidi,
        open_bi_rx,
        ended.clone(),
    );
    let budget = make_budget.clone();
    spawn_open_uni_task(
        conn,
        cm,
        budget,
        max_streams_uni,
        open_uni_rx,
        ended.clone(),
    );
    let budget = make_budget.clone();
    spawn_accept_bi_task(
        conn,
        cm,
        budget,
        max_streams_bidi,
        accept_bi_rx,
        ended.clone(),
    );
    spawn_accept_uni_task(
        conn,
        cm,
        make_budget,
        max_streams_uni,
        accept_uni_rx,
        ended.clone(),
    );
}

fn spawn_open_bi_task<F>(
    conn: &wtransport::Connection,
    cm: &Arc<ClientMetrics>,
    make_budget: F,
    max_streams_bidi: u64,
    mut open_bi_rx: mpsc::Receiver<OpenBiReq>,
    mut ended: watch::Receiver<bool>,
) where
    F: Fn() -> StreamBudget + Send + 'static,
{
    let conn_bi = conn.clone();
    let cm_bi = Arc::clone(cm);
    crate::panic_guard::spawn_quic_task_scoped(
        crate::panic_guard::PanicScope::Conn(conn.clone()),
        async move {
            while let Some(resp_tx) = until_ended(&mut ended, open_bi_rx.recv()).await {
                if !cm_bi.try_admit_stream(true, max_streams_bidi) {
                    cm_bi.log(crate::client_log::ClientLogEvent::StreamLimit { bidi: true });
                    if resp_tx.send(Err("E_LIMIT_EXCEEDED".to_string())).is_err() {
                        crate::report_channel_failure("client open_bidi response");
                    }
                    continue;
                }
                let slot = crate::client_stream::StreamGuard::client(Arc::clone(&cm_bi), true);
                let r = match crate::client_stream::open_with_credit(conn_bi.open_bi()) {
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
                    Err(message) => Err(message),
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
    mut ended: watch::Receiver<bool>,
) where
    F: Fn() -> StreamBudget + Send + 'static,
{
    let conn_uni = conn.clone();
    let cm_uni = Arc::clone(cm);
    crate::panic_guard::spawn_quic_task_scoped(
        crate::panic_guard::PanicScope::Conn(conn.clone()),
        async move {
            while let Some(resp_tx) = until_ended(&mut ended, open_uni_rx.recv()).await {
                if !cm_uni.try_admit_stream(false, max_streams_uni) {
                    cm_uni.log(crate::client_log::ClientLogEvent::StreamLimit { bidi: false });
                    if resp_tx.send(Err("E_LIMIT_EXCEEDED".to_string())).is_err() {
                        crate::report_channel_failure("client open_uni response");
                    }
                    continue;
                }
                let mut guard =
                    crate::client_stream::StreamGuard::client(Arc::clone(&cm_uni), false);
                let r = match crate::client_stream::open_with_credit(conn_uni.open_uni()) {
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
                    Err(message) => Err(message),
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
    mut ended: watch::Receiver<bool>,
) where
    F: Fn() -> StreamBudget + Send + 'static,
{
    let conn_accept_bi = conn.clone();
    let cm_accept_bi = Arc::clone(cm);
    crate::panic_guard::spawn_quic_task_scoped(
        crate::panic_guard::PanicScope::Conn(conn.clone()),
        async move {
            while let Some(resp_tx) = until_ended(&mut ended, accept_bi_rx.recv()).await {
                let r = match accept_admitted(
                    || conn_accept_bi.accept_bi(),
                    crate::client_stream::refuse_peer_bidi,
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
    mut ended: watch::Receiver<bool>,
) where
    F: Fn() -> StreamBudget + Send + 'static,
{
    let conn_accept_uni = conn.clone();
    let cm_accept_uni = Arc::clone(cm);
    crate::panic_guard::spawn_quic_task_scoped(
        crate::panic_guard::PanicScope::Conn(conn.clone()),
        async move {
            while let Some(resp_tx) = until_ended(&mut ended, accept_uni_rx.recv()).await {
                let r = match accept_admitted(
                    || conn_accept_uni.accept_uni(),
                    |recv: wtransport::RecvStream| recv.stop(0),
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

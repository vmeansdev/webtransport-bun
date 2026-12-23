//! Client background tasks for opening and accepting bidi/uni streams.

use super::{
    AcceptBiReq, AcceptUniReq, ClientMetrics, OpenBiReq, OpenUniReq, accept_admitted, until_ended,
};
use crate::client_stream::{
    BidiStream, BridgeRuntime, StreamBudget, StreamKind, UniRecvStream, UniSendStream,
    spawn_uni_send_bridge_on,
};
use crate::error::{AcceptRefusal, WtCode, WtError, stream_opening_error};
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

/// The session handle's stream requests, one queue per kind.
pub(super) struct StreamRequests {
    pub(super) open_bi: mpsc::Receiver<OpenBiReq>,
    pub(super) open_uni: mpsc::Receiver<OpenUniReq>,
    pub(super) accept_bi: mpsc::Receiver<AcceptBiReq>,
    pub(super) accept_uni: mpsc::Receiver<AcceptUniReq>,
}

/// How many streams of each kind the session may have open.
pub(super) struct StreamCaps {
    pub(super) bidi: u64,
    pub(super) uni: u64,
}

pub(super) fn spawn_client_stream_tasks<F>(
    runtime: BridgeRuntime,
    conn: &wtransport::Connection,
    cm: &Arc<ClientMetrics>,
    make_budget: F,
    caps: StreamCaps,
    requests: StreamRequests,
    ended: &watch::Receiver<bool>,
) where
    F: Fn() -> StreamBudget + Clone + Send + 'static,
{
    let StreamRequests {
        open_bi: open_bi_rx,
        open_uni: open_uni_rx,
        accept_bi: accept_bi_rx,
        accept_uni: accept_uni_rx,
    } = requests;
    let budget = make_budget.clone();
    spawn_open_bi_task(
        runtime.clone(),
        conn,
        cm,
        budget,
        caps.bidi,
        open_bi_rx,
        ended.clone(),
    );
    let budget = make_budget.clone();
    spawn_open_uni_task(
        runtime.clone(),
        conn,
        cm,
        budget,
        caps.uni,
        open_uni_rx,
        ended.clone(),
    );
    let budget = make_budget.clone();
    spawn_accept_bi_task(
        runtime.clone(),
        conn,
        cm,
        budget,
        caps.bidi,
        accept_bi_rx,
        ended.clone(),
    );
    spawn_accept_uni_task(
        runtime.clone(),
        conn,
        cm,
        make_budget,
        caps.uni,
        accept_uni_rx,
        ended.clone(),
    );
}

fn spawn_open_bi_task<F>(
    runtime: BridgeRuntime,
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
                if !cm_bi.try_admit_stream(StreamKind::Bidi, max_streams_bidi) {
                    cm_bi.log(crate::client_log::ClientLogEvent::StreamLimit(
                        StreamKind::Bidi,
                    ));
                    if resp_tx
                        .send(Err(WtError::bare(WtCode::ELimitExceeded)))
                        .is_err()
                    {
                        crate::report_channel_failure("client open_bidi response");
                    }
                    continue;
                }
                let slot =
                    crate::client_stream::StreamGuard::client(Arc::clone(&cm_bi), StreamKind::Bidi);
                let r = match crate::client_stream::open_with_credit(conn_bi.open_bi()) {
                    Ok(opening) => match opening.await {
                        Ok((send, recv)) => Ok(BidiStream::new_deferred_with_budget(
                            recv,
                            send,
                            slot,
                            make_budget(),
                            runtime.clone(),
                        )
                        .pending_delivery()),
                        Err(e) => Err(stream_opening_error(&e)),
                    },
                    Err(refusal) => Err(refusal),
                };
                if resp_tx.send(r).is_err() {
                    crate::report_channel_failure("client open_bidi response");
                }
            }
        },
    );
}

fn spawn_open_uni_task<F>(
    runtime: BridgeRuntime,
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
                if !cm_uni.try_admit_stream(StreamKind::Uni, max_streams_uni) {
                    cm_uni.log(crate::client_log::ClientLogEvent::StreamLimit(
                        StreamKind::Uni,
                    ));
                    if resp_tx
                        .send(Err(WtError::bare(WtCode::ELimitExceeded)))
                        .is_err()
                    {
                        crate::report_channel_failure("client open_uni response");
                    }
                    continue;
                }
                let mut guard =
                    crate::client_stream::StreamGuard::client(Arc::clone(&cm_uni), StreamKind::Uni);
                let r = match crate::client_stream::open_with_credit(conn_uni.open_uni()) {
                    Ok(opening) => match opening.await {
                        Ok(send) => {
                            let slot_watch = guard.abandoned_watch();
                            let budget = make_budget();
                            let (write_tx, write_err_slot) = spawn_uni_send_bridge_on(
                                runtime.clone(),
                                send,
                                Some(guard),
                                Some(budget.clone()),
                            );
                            Ok(UniSendStream::new_with_budget_and_slot(
                                write_tx,
                                Some(budget),
                                write_err_slot,
                            )
                            .watching_slot(slot_watch))
                        }
                        Err(e) => Err(stream_opening_error(&e)),
                    },
                    Err(refusal) => Err(refusal),
                };
                if resp_tx.send(r).is_err() {
                    crate::report_channel_failure("client open_uni response");
                }
            }
        },
    );
}

fn spawn_accept_bi_task<F>(
    runtime: BridgeRuntime,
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
                    StreamKind::Bidi,
                    max_streams_bidi,
                )
                .await
                {
                    Ok(((send, recv), guard)) => Ok(BidiStream::new_deferred_with_budget(
                        recv,
                        send,
                        guard,
                        make_budget(),
                        runtime.clone(),
                    )
                    .pending_delivery()),
                    Err(e) => Err(AcceptRefusal::from_connection(&e)),
                };
                if resp_tx.send(r).is_err() {
                    crate::report_channel_failure("client accept_bidi response");
                }
            }
        },
    );
}

fn spawn_accept_uni_task<F>(
    runtime: BridgeRuntime,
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
                    StreamKind::Uni,
                    max_streams_uni,
                )
                .await
                {
                    Ok((recv, guard)) => Ok(UniRecvStream::new_deferred_with_budget(
                        recv,
                        guard,
                        make_budget(),
                        runtime.clone(),
                    )
                    .pending_delivery()),
                    Err(e) => Err(AcceptRefusal::from_connection(&e)),
                };
                if resp_tx.send(r).is_err() {
                    crate::report_channel_failure("client accept_uni response");
                }
            }
        },
    );
}

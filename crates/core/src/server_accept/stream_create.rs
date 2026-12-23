//! Server-side outbound bidi and uni stream creation loops.

use crate::error::{from_static_code, stream_opening_error};
use crate::runtime_events::report_channel_failure;
use crate::{client_stream, panic_guard, session_registry, spawn_tracked};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) fn spawn_create_bidi_loop(
    ctx: super::session_driver::SessionContext,
    stream_capacity_notify_create_bi: Option<Arc<tokio::sync::Notify>>,
    mut rx: tokio::sync::mpsc::Receiver<session_registry::CreateBiReq>,
) {
    let super::session_driver::SessionContext {
        engine,
        id,
        owner_server_id,
        conn: conn_create_bi,
        metrics: m_create_bi,
        session_metrics: sm_create_bi,
        limits: lim_create_bi,
        ..
    } = ctx;
    spawn_tracked::spawn_tracked(
        Arc::clone(&engine),
        m_create_bi.clone(),
        owner_server_id,
        spawn_tracked::TaskKind::Stream,
        panic_guard::PanicScope::Session {
            engine: Arc::clone(&engine),
            id,
        },
        async move {
            while let Some(session_registry::CreateRequest {
                reply: resp_tx,
                attempt,
            }) = rx.recv().await
            {
                if !m_create_bi.try_admit_stream_with_session(
                    &sm_create_bi.streams_bidi_active,
                    lim_create_bi.max_streams_global,
                    lim_create_bi.max_streams_per_session_bidi,
                ) {
                    if attempt == session_registry::OpenAttempt::First {
                        m_create_bi
                            .limit_exceeded_count
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    if resp_tx
                        .send(Err(from_static_code("E_LIMIT_EXCEEDED")))
                        .is_err()
                    {
                        report_channel_failure("create_bidi response");
                    }
                    continue;
                }
                let guard = client_stream::StreamGuard::server(
                    Arc::clone(&m_create_bi),
                    Arc::clone(&sm_create_bi),
                    client_stream::StreamKind::Bidi,
                    stream_capacity_notify_create_bi.clone(),
                );
                let r = match client_stream::open_with_credit(conn_create_bi.open_bi()) {
                    Ok(opening) => match opening.await {
                        Ok((send, recv)) => {
                            let stream_queued = Arc::new(AtomicU64::new(0));
                            let budget = client_stream::StreamBudget {
                                server_metrics: Arc::clone(&m_create_bi),
                                session_metrics: Arc::clone(&sm_create_bi),
                                stream_queued,
                                max_global: lim_create_bi.max_queued_bytes_global,
                                max_session: lim_create_bi.max_queued_bytes_per_session,
                                max_stream: lim_create_bi.max_queued_bytes_per_stream,
                                capacity_notify: client_stream::StreamBudget::new_notify(),
                                direction: client_stream::BudgetDirection::Receive,
                                backpressure_timeout_ms: lim_create_bi.backpressure_timeout_ms,
                                client_log: None,
                            };
                            Ok(client_stream::BidiStream::new_deferred_with_budget(
                                recv,
                                send,
                                guard,
                                budget,
                                client_stream::BridgeRuntime::Server {
                                    engine: Arc::clone(&engine),
                                    owner: owner_server_id,
                                },
                            )
                            .pending_delivery())
                        }
                        Err(e) => Err(stream_opening_error(&e)),
                    },
                    Err(refusal) => Err(refusal),
                };
                if resp_tx.send(r).is_err() {
                    report_channel_failure("create_bidi response");
                }
            }
        },
    );
}

pub(super) fn spawn_create_uni_loop(
    ctx: super::session_driver::SessionContext,
    stream_capacity_notify_create_uni: Option<Arc<tokio::sync::Notify>>,
    mut rx: tokio::sync::mpsc::Receiver<session_registry::CreateUniReq>,
) {
    let super::session_driver::SessionContext {
        engine,
        id,
        owner_server_id,
        conn: conn_create_uni,
        metrics: m_create_uni,
        session_metrics: sm_create_uni,
        limits: lim_create_uni,
        ..
    } = ctx;
    spawn_tracked::spawn_tracked(
        Arc::clone(&engine),
        m_create_uni.clone(),
        owner_server_id,
        spawn_tracked::TaskKind::Stream,
        panic_guard::PanicScope::Session {
            engine: Arc::clone(&engine),
            id,
        },
        async move {
            while let Some(session_registry::CreateRequest {
                reply: resp_tx,
                attempt,
            }) = rx.recv().await
            {
                if !m_create_uni.try_admit_stream_with_session(
                    &sm_create_uni.streams_uni_active,
                    lim_create_uni.max_streams_global,
                    lim_create_uni.max_streams_per_session_uni,
                ) {
                    if attempt == session_registry::OpenAttempt::First {
                        m_create_uni
                            .limit_exceeded_count
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    if resp_tx
                        .send(Err(from_static_code("E_LIMIT_EXCEEDED")))
                        .is_err()
                    {
                        report_channel_failure("create_uni response");
                    }
                    continue;
                }
                let mut guard = client_stream::StreamGuard::server(
                    Arc::clone(&m_create_uni),
                    Arc::clone(&sm_create_uni),
                    client_stream::StreamKind::Uni,
                    stream_capacity_notify_create_uni.clone(),
                );
                let result = match client_stream::open_with_credit(conn_create_uni.open_uni()) {
                    Ok(opening) => match opening.await {
                        Ok(send) => {
                            let stream_queued = Arc::new(AtomicU64::new(0));
                            let budget = client_stream::StreamBudget {
                                server_metrics: Arc::clone(&m_create_uni),
                                session_metrics: Arc::clone(&sm_create_uni),
                                stream_queued,
                                max_global: lim_create_uni.max_queued_bytes_global,
                                max_session: lim_create_uni.max_queued_bytes_per_session,
                                max_stream: lim_create_uni.max_queued_bytes_per_stream,
                                capacity_notify: client_stream::StreamBudget::new_notify(),
                                direction: client_stream::BudgetDirection::Receive,
                                backpressure_timeout_ms: lim_create_uni.backpressure_timeout_ms,
                                client_log: None,
                            };
                            let slot_watch = guard.abandoned_watch();
                            let (write_tx, write_err_slot) = client_stream::spawn_uni_send_bridge(
                                &engine,
                                owner_server_id,
                                send,
                                Some(guard),
                                Some(budget.clone()),
                            );
                            Ok(client_stream::UniSendStream::new_with_budget_and_slot(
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
                if resp_tx.send(result).is_err() {
                    report_channel_failure("create_uni response");
                }
            }
        },
    );
}

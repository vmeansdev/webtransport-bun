//! Server-side bidi/uni stream accept loops and bounded black-hole discard drains.

use crate::runtime_events::report_channel_closed;
use crate::{client_stream, panic_guard, rate_limit, session_registry, spawn_tracked};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// How many accepted streams may be black-hole drained at once, per session
/// and direction.
pub(crate) const DISCARD_DRAIN_CONCURRENCY: usize = 16;

/// Wall-clock bound for one black-hole drain once it holds a permit.
const DISCARD_DRAIN_STREAM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Run one black-hole drain under the concurrency bound and a per-stream
/// deadline. Kept separate from the accept loops so the permit and timeout
/// behaviour is testable without a live QUIC session.
pub(crate) async fn run_bounded_discard<F>(
    permits: Arc<tokio::sync::Semaphore>,
    discard: session_registry::StreamDiscardState,
    timeout: std::time::Duration,
    drain: F,
) where
    F: std::future::Future<Output = std::result::Result<(), crate::stream_fault::DiscardFault>>,
{
    let Ok(_permit) = permits.acquire().await else {
        return;
    };
    let deadline = tokio::time::Instant::now() + timeout;
    if let Ok(result) = tokio::time::timeout_at(deadline, drain).await {
        discard.record_direct(result);
    }
}

pub(super) fn spawn_bidi_accept_loop(
    ctx: super::session_driver::SessionContext,
    stream_capacity_notify_bidi: Option<Arc<tokio::sync::Notify>>,
    bidi_discard: session_registry::StreamDiscardState,
    bidi_accept_tx: tokio::sync::mpsc::Sender<Box<client_stream::BidiStream>>,
) {
    let super::session_driver::SessionContext {
        engine,
        id,
        owner_server_id,
        peer_addr,
        conn: conn_bidi,
        metrics: m_bidi,
        session_metrics: sm_bidi,
        limits: lim_bidi,
        rate_limits: rl_bidi,
    } = ctx;
    let peer_ip_bidi = peer_addr.ip();
    let discard_permits_bidi = Arc::new(tokio::sync::Semaphore::new(DISCARD_DRAIN_CONCURRENCY));
    let discard_id_bidi = id.clone();
    spawn_tracked::spawn_tracked(
        Arc::clone(&engine),
        m_bidi.clone(),
        owner_server_id,
        spawn_tracked::TaskKind::Stream,
        panic_guard::PanicScope::Session {
            engine: Arc::clone(&engine),
            id,
        },
        async move {
            loop {
                tokio::select! {
                    _ = conn_bidi.closed() => break,
                    res = conn_bidi.accept_bi() => {
                        let Ok((send, recv)) = res else { break };
                        if !rate_limit::try_acquire_stream_open(owner_server_id, peer_ip_bidi, rl_bidi.streams_per_sec, rl_bidi.streams_burst) {
                            m_bidi.rate_limited_count.fetch_add(1, Ordering::Relaxed);
                            client_stream::refuse_peer_bidi((send, recv));
                            continue;
                        }
                        if !m_bidi.try_admit_stream_with_session(&sm_bidi.streams_bidi_active, lim_bidi.max_streams_global, lim_bidi.max_streams_per_session_bidi) {
                            m_bidi.limit_exceeded_count.fetch_add(1, Ordering::Relaxed);
                            client_stream::refuse_peer_bidi((send, recv));
                            continue;
                        }
                        let guard = client_stream::StreamGuard::server(
                            Arc::clone(&m_bidi),
                            Arc::clone(&sm_bidi),
                            client_stream::StreamKind::Bidi,
                            stream_capacity_notify_bidi.clone(),
                        );
                        if bidi_discard.is_enabled() {
                            let discard = bidi_discard.clone();
                            let permits = Arc::clone(&discard_permits_bidi);
                            let conn = conn_bidi.clone();
                            spawn_tracked::spawn_tracked(
                                Arc::clone(&engine),
                                Arc::clone(&m_bidi),
                                owner_server_id,
                                spawn_tracked::TaskKind::Stream,
                                panic_guard::PanicScope::Session { engine: Arc::clone(&engine), id: discard_id_bidi.clone() },
                                async move {
                                    run_bounded_discard(
                                        permits,
                                        discard,
                                        DISCARD_DRAIN_STREAM_TIMEOUT,
                                        async {
                                            tokio::select! {
                                                result = client_stream::discard_recv_stream_zero_copy(recv) => result,
                                                _ = conn.closed() => Err(crate::stream_fault::StreamFault::Code(crate::stream_fault::E_SESSION_CLOSED).into()),
                                            }
                                        },
                                    )
                                    .await;
                                    drop(send);
                                    drop(guard);
                                },
                            );
                            continue;
                        }
                        let budget = client_stream::DeferredStreamBudgetConfig::new(
                            Arc::clone(&m_bidi),
                            Arc::clone(&sm_bidi),
                            lim_bidi.max_queued_bytes_global,
                            lim_bidi.max_queued_bytes_per_session,
                            lim_bidi.max_queued_bytes_per_stream,
                            lim_bidi.backpressure_timeout_ms,
                        );
                        let handle = client_stream::BidiStream::new_deferred(
                            recv,
                            send,
                            guard,
                            Some(budget),
                            client_stream::BridgeRuntime::Server {
                                engine: Arc::clone(&engine),
                                owner: owner_server_id,
                            },
                        );
                        let send_handle = bidi_accept_tx.send(Box::new(handle));
                        tokio::pin!(send_handle);
                        tokio::select! {
                            result = &mut send_handle => {
                                if result.is_err() {
                                    report_channel_closed("bidi accept");
                                    break;
                                }
                            }
                            _ = conn_bidi.closed() => break,
                        }
                    }
                }
            }
        },
    );
}

pub(super) fn spawn_uni_accept_loop(
    ctx: super::session_driver::SessionContext,
    stream_capacity_notify_uni: Option<Arc<tokio::sync::Notify>>,
    uni_discard: session_registry::StreamDiscardState,
    uni_accept_tx: tokio::sync::mpsc::Sender<Box<client_stream::UniRecvStream>>,
) {
    let super::session_driver::SessionContext {
        engine,
        id,
        owner_server_id,
        peer_addr,
        conn: conn_uni,
        metrics: m_uni,
        session_metrics: sm_uni,
        limits: lim_uni,
        rate_limits: rl_uni,
    } = ctx;
    let peer_ip_uni = peer_addr.ip();
    let discard_permits_uni = Arc::new(tokio::sync::Semaphore::new(DISCARD_DRAIN_CONCURRENCY));
    let discard_id_uni = id.clone();
    spawn_tracked::spawn_tracked(
        Arc::clone(&engine),
        m_uni.clone(),
        owner_server_id,
        spawn_tracked::TaskKind::Stream,
        panic_guard::PanicScope::Session {
            engine: Arc::clone(&engine),
            id,
        },
        async move {
            loop {
                tokio::select! {
                    _ = conn_uni.closed() => break,
                    res = conn_uni.accept_uni() => {
                        let Ok(recv) = res else { break };
                        if !rate_limit::try_acquire_stream_open(owner_server_id, peer_ip_uni, rl_uni.streams_per_sec, rl_uni.streams_burst) {
                            m_uni.rate_limited_count.fetch_add(1, Ordering::Relaxed);
                            recv.stop(0);
                            continue;
                        }
                        if !m_uni.try_admit_stream_with_session(&sm_uni.streams_uni_active, lim_uni.max_streams_global, lim_uni.max_streams_per_session_uni) {
                            m_uni.limit_exceeded_count.fetch_add(1, Ordering::Relaxed);
                            recv.stop(0);
                            continue;
                        }
                        let guard = client_stream::StreamGuard::server(
                            Arc::clone(&m_uni),
                            Arc::clone(&sm_uni),
                            client_stream::StreamKind::Uni,
                            stream_capacity_notify_uni.clone(),
                        );
                        if uni_discard.is_enabled() {
                            let discard = uni_discard.clone();
                            let permits = Arc::clone(&discard_permits_uni);
                            let conn = conn_uni.clone();
                            spawn_tracked::spawn_tracked(
                                Arc::clone(&engine),
                                Arc::clone(&m_uni),
                                owner_server_id,
                                spawn_tracked::TaskKind::Stream,
                                panic_guard::PanicScope::Session { engine: Arc::clone(&engine), id: discard_id_uni.clone() },
                                async move {
                                    run_bounded_discard(
                                        permits,
                                        discard,
                                        DISCARD_DRAIN_STREAM_TIMEOUT,
                                        async {
                                            tokio::select! {
                                                result = client_stream::discard_recv_stream_zero_copy(recv) => result,
                                                _ = conn.closed() => Err(crate::stream_fault::StreamFault::Code(crate::stream_fault::E_SESSION_CLOSED).into()),
                                            }
                                        },
                                    )
                                    .await;
                                    drop(guard);
                                },
                            );
                            continue;
                        }
                        let budget = client_stream::DeferredStreamBudgetConfig::new(
                            Arc::clone(&m_uni),
                            Arc::clone(&sm_uni),
                            lim_uni.max_queued_bytes_global,
                            lim_uni.max_queued_bytes_per_session,
                            lim_uni.max_queued_bytes_per_stream,
                            lim_uni.backpressure_timeout_ms,
                        );
                        let handle = client_stream::UniRecvStream::new_deferred(
                            recv,
                            guard,
                            Some(budget),
                            client_stream::BridgeRuntime::Server {
                                engine: Arc::clone(&engine),
                                owner: owner_server_id,
                            },
                        );
                        let send_handle = uni_accept_tx.send(Box::new(handle));
                        tokio::pin!(send_handle);
                        tokio::select! {
                            result = &mut send_handle => {
                                if result.is_err() {
                                    report_channel_closed("uni accept");
                                    break;
                                }
                            }
                            _ = conn_uni.closed() => break,
                        }
                    }
                }
            }
        },
    );
}

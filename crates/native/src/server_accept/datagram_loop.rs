//! Server-side datagram receive loop, reflector fast-path, and session close emission.

use super::session_end::SessionEnd;
use crate::close_info::{extract_close_info, resolve_close_info};
use crate::{
    datagram_reflector, panic_guard, rate_limit, server_metrics, session, session_registry,
    spawn_tracked,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn try_reflect_datagram(
    owner_server_id: u64,
    peer_addr: std::net::SocketAddr,
    conn_dgram: &wtransport::Connection,
    m_dgram: &Arc<server_metrics::ServerMetrics>,
    sm_dgram: &Arc<session_registry::SessionMetrics>,
    dgram: &[u8],
    received_at: std::time::Instant,
) -> bool {
    if !datagram_reflector::any_installed() {
        return false;
    }
    let Some(rule) = datagram_reflector::rule_for(owner_server_id) else {
        return false;
    };
    if !rule.matches(dgram) {
        return false;
    }
    m_dgram
        .datagram_reflect_hits
        .fetch_add(1, Ordering::Relaxed);
    let now_ns = datagram_reflector::monotonic_ns();
    let hold = received_at.elapsed();
    let reply = rule.apply(dgram, now_ns, hold.as_nanos().min(u64::MAX as u128) as u64);
    let send_conn = conn_dgram.clone();
    let send_m = Arc::clone(m_dgram);
    let send_sm = Arc::clone(sm_dgram);
    let queued = datagram_reflector::enqueue(Box::new(move || {
        datagram_reflector::mark_ring_bypass(peer_addr);
        let send_interval = datagram_reflector::send_call_interval();
        let send_result = send_conn.send_datagram(&reply);
        if let Some(interval) = send_interval {
            interval.finish();
        }
        match send_result {
            Ok(()) => {
                send_m.datagrams_out.fetch_add(1, Ordering::Relaxed);
                send_sm.datagrams_out.fetch_add(1, Ordering::Relaxed);
                send_m.datagram_reflect_sent.fetch_add(1, Ordering::Relaxed);
            }
            Err(error) => {
                datagram_reflector::cancel_ring_bypass(peer_addr);
                send_m.record_reflect_send_error(datagram_reflector::reason_for(&error));
            }
        }
    }));
    if queued.is_err() {
        m_dgram
            .datagram_reflect_queue_full
            .fetch_add(1, Ordering::Relaxed);
    }
    m_dgram.datagram_reflect_hold.observe(hold);
    true
}

pub(super) fn spawn_datagram_receive_loop(
    ctx: super::session_driver::SessionContext,
    dgram_tx: tokio::sync::mpsc::Sender<session_registry::DatagramSlot>,
    mut end: SessionEnd,
) {
    // The session's connection is `end.conn`; this loop never opens streams.
    let super::session_driver::SessionContext {
        engine,
        id,
        owner_server_id,
        peer_addr,
        metrics: m_dgram,
        session_metrics: sm_dgram,
        limits: lim_dgram,
        rate_limits: rl_dgram,
        ..
    } = ctx;
    let peer_ip_for_release = peer_addr.ip();
    spawn_tracked::spawn_tracked(
        Arc::clone(&engine),
        m_dgram.clone(),
        owner_server_id,
        spawn_tracked::TaskKind::Stream,
        panic_guard::PanicScope::Session {
            engine: Arc::clone(&engine),
            id: id.clone(),
        },
        async move {
            let conn_dgram = end.conn.clone();
            // This park is counted; a wake that brings no room continues it.
            let mut parked = false;
            // The injection models entry into this session's receive task.
            // A later wake on another established session must not consume it.
            panic_guard::panic_point(owner_server_id, "receive");
            loop {
                if server_metrics::ServerMetrics::session_queue_cannot_fit(
                    &sm_dgram.queued_bytes,
                    lim_dgram.max_queued_bytes_per_session,
                    lim_dgram.max_datagram_size as u64,
                ) {
                    // Only this session's releases make room, and each one
                    // wakes its `capacity_notify`, stream releases included.
                    let session_notified = sm_dgram.capacity_notify.notified();
                    tokio::pin!(session_notified);
                    session_notified.as_mut().enable();
                    if server_metrics::ServerMetrics::session_queue_cannot_fit(
                        &sm_dgram.queued_bytes,
                        lim_dgram.max_queued_bytes_per_session,
                        lim_dgram.max_datagram_size as u64,
                    ) {
                        if !parked {
                            parked = true;
                            m_dgram.record_datagram_skip_queue_full();
                        }
                        tokio::select! {
                            biased;
                            _ = session_notified => {}
                            close_err = conn_dgram.closed() => {
                                let (code, reason) = resolve_close_info(&conn_dgram, &close_err).await;
                                end.finish(code, reason, "session closed").await;
                                return;
                            }
                        }
                        continue;
                    }
                }
                parked = false;
                tokio::select! {
                    biased;
                    res = conn_dgram.receive_datagram() => {
                        let dgram = match res {
                            Ok(d) => d,
                            Err(close_err) => {
                                let (mut code, mut reason) = extract_close_info(&close_err);
                                if code.is_none() && reason.is_none() {
                                    let (code2, reason2) = extract_close_info(&conn_dgram.closed().await);
                                    code = code2;
                                    reason = reason2;
                                }
                                end.finish(code, reason, "session closed").await;
                                return;
                            }
                        };
                        let received_at = std::time::Instant::now();
                        m_dgram.datagrams_in.fetch_add(1, Ordering::Relaxed);
                        sm_dgram.datagrams_in.fetch_add(1, Ordering::Relaxed);
                        if !rate_limit::try_acquire_datagram_ingress(owner_server_id, peer_ip_for_release, rl_dgram.datagrams_per_sec, rl_dgram.datagrams_burst) {
                            m_dgram.record_datagram_drop(server_metrics::DatagramDropReason::RateLimited);
                            continue;
                        }
                        if dgram.len() > lim_dgram.max_datagram_size {
                            m_dgram.record_datagram_drop(server_metrics::DatagramDropReason::TooLarge);
                            continue;
                        }
                        if try_reflect_datagram(owner_server_id, peer_addr, &conn_dgram, &m_dgram, &sm_dgram, &dgram, received_at) {
                            continue;
                        }
                        let permit = match session::reserve_datagram_permit(&dgram_tx) {
                            session::DatagramPermit::Queued(permit) => permit,
                            session::DatagramPermit::Dropped => {
                                m_dgram.record_datagram_drop(server_metrics::DatagramDropReason::QueueSession);
                                continue;
                            }
                            session::DatagramPermit::Closed => break,
                        };
                        let sz = dgram.len() as u64;
                        match m_dgram.try_reserve_queued_bytes_with_session(
                            &sm_dgram.queued_bytes,
                            sz,
                            lim_dgram.max_queued_bytes_global,
                            lim_dgram.max_queued_bytes_per_session,
                        ) {
                            server_metrics::ReserveQueuedBytes::Ok => {}
                            server_metrics::ReserveQueuedBytes::Global => {
                                m_dgram.record_datagram_drop(server_metrics::DatagramDropReason::QueueGlobal);
                                continue;
                            }
                            server_metrics::ReserveQueuedBytes::Session => {
                                m_dgram.record_datagram_drop(server_metrics::DatagramDropReason::QueueSession);
                                continue;
                            }
                        }
                        let reservation = session_registry::DatagramReservation::new(
                            Arc::clone(&sm_dgram),
                            Arc::clone(&m_dgram),
                            sz,
                        );
                        permit.send(reservation.into_transport_slot(dgram));
                    }
                    close_err = conn_dgram.closed() => {
                        let (code, reason) = resolve_close_info(&conn_dgram, &close_err).await;
                        end.finish(code, reason, "session closed").await;
                        return;
                    }
                }
            }
            // Either peer can finish closing after the delivery receiver is
            // dropped. Resolve the same terminal reason as the other transport exits.
            let close_err = conn_dgram.closed().await;
            let (code, reason) = resolve_close_info(&conn_dgram, &close_err).await;
            end.finish(code, reason, "terminal session").await;
        },
    );
}

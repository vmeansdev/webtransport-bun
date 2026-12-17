//! Post-accept server session registration, 0-RTT gate, and loop launch.

use super::{datagram_loop, stream_accept, stream_create};
use crate::close_info::{SessionAccepted, SessionEvent};
use crate::runtime_events::{SESSION_ID_COUNTER, SESSION_ID_SEED};
use crate::{limits, panic_guard, rate_limit, server_metrics, session_registry};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Releases per-session lifecycle counters (registry entry, per-IP rate-limit
/// slot, and the `sessions_active` gauge) exactly once — on the normal teardown
/// path via `release()`, or on an unwind via `Drop`.
pub(crate) struct SessionCounters {
    pub(crate) id: Arc<str>,
    pub(crate) owner_server_id: u64,
    pub(crate) peer_ip: std::net::IpAddr,
    pub(crate) metrics: Arc<server_metrics::ServerMetrics>,
    pub(crate) released: bool,
}

impl SessionCounters {
    pub(crate) fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        session_registry::remove(&self.id);
        rate_limit::release_per_ip_session(self.owner_server_id, self.peer_ip);
        self.metrics.sessions_active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for SessionCounters {
    fn drop(&mut self) {
        self.release();
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn drive_accepted_session(
    connection: wtransport::Connection,
    owner_server_id: u64,
    peer_addr: std::net::SocketAddr,
    peer_ip: String,
    peer_port: u32,
    is_0rtt: bool,
    allow_early_session: bool,
    metrics: Arc<server_metrics::ServerMetrics>,
    limits: limits::Limits,
    rate_limits: rate_limit::RateLimits,
    stx: Option<tokio::sync::mpsc::Sender<SessionEvent>>,
    shutdown: tokio::sync::watch::Receiver<()>,
) {
    let peer_ip_addr = peer_addr.ip();
    let id: Arc<str> = format!(
        "sess-{:016x}",
        SESSION_ID_COUNTER.fetch_add(1, Ordering::Relaxed) ^ *SESSION_ID_SEED
    )
    .into();

    // Register session BEFORE emitting to JS so acceptBidiStream etc. find it.
    let (
        dgram_tx,
        bidi_accept_tx,
        uni_accept_tx,
        create_bi_rx,
        create_uni_rx,
        session_metrics,
        datagram_capacity_notify,
    ) = session_registry::insert(
        id.to_string(),
        owner_server_id,
        connection.clone(),
        metrics.clone(),
        limits.clone(),
        is_0rtt,
    );

    // Registered after `server.close()` swept the registry: close it as the
    // sweep would have. Checked after the insert, so a signal not seen yet
    // comes before a sweep that finds the entry.
    if shutdown.has_changed().unwrap_or(true) {
        session_registry::reap_session(
            &id,
            crate::SERVER_CLOSING_CLOSE_CODE,
            crate::SERVER_CLOSING_CLOSE_REASON.as_bytes(),
        );
    }

    let session_counters = SessionCounters {
        id: id.clone(),
        owner_server_id,
        peer_ip: peer_ip_addr,
        metrics: Arc::clone(&metrics),
        released: false,
    };

    if is_0rtt {
        let confirmed_flag = session_registry::zero_rtt_state(&id).map(|(_, flag)| flag);
        if allow_early_session {
            if let Some(flag) = confirmed_flag {
                let conn_confirm = connection.clone();
                panic_guard::spawn_quic_task_scoped(
                    panic_guard::PanicScope::Server(owner_server_id),
                    async move {
                        let _ = conn_confirm.handshake_confirmed().await;
                        flag.store(true, Ordering::Release);
                    },
                );
            }
        } else {
            let _ = connection.handshake_confirmed().await;
            if let Some(flag) = confirmed_flag {
                flag.store(true, Ordering::Release);
            }
        }
    }

    // The application may close the session as soon as Accepted is delivered.
    let stream_state = session_registry::stream_driver_state(&id);

    if let Some(ref tx) = stx {
        if tx
            .send(SessionEvent::Accepted(SessionAccepted {
                id: id.to_string(),
                peer_ip: peer_ip.clone(),
                peer_port,
            }))
            .await
            .is_err()
        {
            crate::runtime_events::report_stderr!(
                "webtransport-native: session accepted event dropped for id={} (listener gone)",
                id
            );
        }
    }

    if let Some((notify, bidi_discard, uni_discard)) = stream_state {
        let stream_capacity_notify = Some(notify);
        stream_accept::spawn_bidi_accept_loop(
            id.clone(),
            owner_server_id,
            peer_ip_addr,
            connection.clone(),
            Arc::clone(&metrics),
            Arc::clone(&session_metrics),
            limits.clone(),
            rate_limits.clone(),
            stream_capacity_notify.clone(),
            bidi_discard,
            bidi_accept_tx,
        );

        stream_accept::spawn_uni_accept_loop(
            id.clone(),
            owner_server_id,
            peer_ip_addr,
            connection.clone(),
            Arc::clone(&metrics),
            Arc::clone(&session_metrics),
            limits.clone(),
            rate_limits.clone(),
            stream_capacity_notify.clone(),
            uni_discard,
            uni_accept_tx,
        );

        stream_create::spawn_create_bidi_loop(
            id.clone(),
            owner_server_id,
            connection.clone(),
            Arc::clone(&metrics),
            Arc::clone(&session_metrics),
            limits.clone(),
            stream_capacity_notify.clone(),
            create_bi_rx,
        );

        stream_create::spawn_create_uni_loop(
            id.clone(),
            owner_server_id,
            connection.clone(),
            Arc::clone(&metrics),
            Arc::clone(&session_metrics),
            limits.clone(),
            stream_capacity_notify,
            create_uni_rx,
        );
    }

    // This task owns transport cleanup and the Closed event even if shutdown
    // claimed the session before its stream loops could start.
    datagram_loop::spawn_datagram_receive_loop(
        id,
        owner_server_id,
        peer_addr,
        connection,
        metrics,
        session_metrics,
        limits,
        rate_limits,
        dgram_tx,
        datagram_capacity_notify,
        session_counters,
        stx,
    );
}

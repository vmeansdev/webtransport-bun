//! Post-accept server session registration, 0-RTT gate, and loop launch.

use super::session_counters::SessionCounters;
use super::session_end::SessionEnd;
use super::{datagram_loop, stream_accept, stream_create};
use crate::close_info::{SessionAccepted, SessionEvent};
use crate::{limits, panic_guard, rate_limit, server_metrics, session_registry};
use std::sync::Arc;

/// An accepted connection's slots, peer, and whoever accepted it by hand.
pub(super) struct Admitted {
    pub(super) counters: SessionCounters,
    pub(super) peer_addr: std::net::SocketAddr,
    pub(super) peer_ip: String,
    pub(super) peer_port: u32,
    pub(super) arrival: session_registry::Arrival,
    pub(super) answer: Option<super::request::Answer>,
}

pub(super) async fn drive_accepted_session(
    connection: wtransport::Connection,
    admitted: Admitted,
    ctx: super::handshake::AcceptCtx,
) {
    let Admitted {
        counters: session_counters,
        peer_addr,
        peer_ip,
        peer_port,
        arrival,
        answer,
    } = admitted;
    let super::handshake::AcceptCtx {
        engine,
        owner_server_id,
        metrics,
        limits,
        rate_limits,
        session_tx: stx,
        early_data,
        shutdown,
        ..
    } = ctx;
    let id = Arc::clone(&session_counters.id);

    // Register session BEFORE emitting to JS so acceptBidiStream etc. find it.
    let session_registry::InsertedSession {
        dgram_tx,
        bidi_accept_tx,
        uni_accept_tx,
        create_bi_rx,
        create_uni_rx,
        session_metrics,
    } = engine.sessions.insert(
        id.to_string(),
        owner_server_id,
        connection.clone(),
        metrics.clone(),
        limits.clone(),
        arrival,
    );
    let mut end = SessionEnd::new(
        connection.clone(),
        owner_server_id,
        session_counters,
        Arc::clone(&session_metrics),
        stx,
        shutdown.clone(),
    );

    // Registered after `server.close()` swept the registry: close it as the
    // sweep would have. Checked after the insert, so a signal not seen yet
    // comes before a sweep that finds the entry.
    if shutdown.has_changed().unwrap_or(true) {
        engine.sessions.reap_session(
            &id,
            crate::SERVER_CLOSING_CLOSE_CODE,
            crate::SERVER_CLOSING_CLOSE_REASON.as_bytes(),
        );
    }

    if arrival == session_registry::Arrival::EarlyData {
        let zero_rtt = engine.sessions.zero_rtt_state(&id);
        if early_data.surfaces_early_session() {
            if let Some(zero_rtt) = zero_rtt {
                let conn_confirm = connection.clone();
                // Exception (A3): this watcher is untracked by gauges and
                // TrackedTasks. It awaits only `handshake_confirmed()`, which
                // resolves when the handshake confirms or the connection is
                // lost, and every close path closes the connection first, so
                // its lifetime is bounded by the connection; the socket wait in
                // close covers the residual clone, and PanicScope::Session
                // observes a panic. Counting it would change the visible
                // sessionTasksActive/streamTasksActive during early sessions.
                // Expires if it ever awaits anything but the connection.
                panic_guard::spawn_quic_task_scoped(
                    panic_guard::PanicScope::Session {
                        engine: Arc::clone(&engine),
                        id: id.clone(),
                    },
                    async move {
                        let _ = conn_confirm.handshake_confirmed().await;
                        zero_rtt.confirm();
                    },
                );
            }
        } else {
            let _ = connection.handshake_confirmed().await;
            if let Some(zero_rtt) = zero_rtt {
                zero_rtt.confirm();
            }
        }
    }

    // The application may close the session as soon as Accepted is delivered.
    let stream_state = engine.sessions.stream_driver_state(&id);

    let accepted = SessionAccepted {
        id: id.to_string(),
        peer_ip,
        peer_port,
    };
    if let Some(answer) = answer {
        let _ = answer.send(Ok(accepted.clone()));
    }
    if let Some(tx) = end.announce()
        && tx.send(SessionEvent::Accepted(accepted)).await.is_err()
    {
        crate::process::report!(
            "webtransport-native: session accepted event dropped for id={} (listener gone)",
            id
        );
    }

    let ctx = SessionContext {
        engine,
        id,
        owner_server_id,
        peer_addr,
        conn: connection,
        metrics,
        session_metrics,
        limits,
        rate_limits,
    };
    if let Some((notify, bidi_discard, uni_discard)) = stream_state {
        let stream_capacity_notify = Some(notify);
        stream_accept::spawn_bidi_accept_loop(
            ctx.clone(),
            stream_capacity_notify.clone(),
            bidi_discard,
            bidi_accept_tx,
        );
        stream_accept::spawn_uni_accept_loop(
            ctx.clone(),
            stream_capacity_notify.clone(),
            uni_discard,
            uni_accept_tx,
        );
        stream_create::spawn_create_bidi_loop(
            ctx.clone(),
            stream_capacity_notify.clone(),
            create_bi_rx,
        );
        stream_create::spawn_create_uni_loop(ctx.clone(), stream_capacity_notify, create_uni_rx);
    }

    panic_guard::panic_point(owner_server_id, "streams");

    // This task owns transport cleanup and the Closed event even if shutdown
    // claimed the session before its stream loops could start.
    datagram_loop::spawn_datagram_receive_loop(ctx, dgram_tx, end);
}

/// What every loop of one accepted session shares.
#[derive(Clone)]
pub(super) struct SessionContext {
    pub(super) engine: crate::engine::EngineRef,
    pub(super) id: Arc<str>,
    pub(super) owner_server_id: u64,
    pub(super) peer_addr: std::net::SocketAddr,
    pub(super) conn: wtransport::Connection,
    pub(super) metrics: Arc<server_metrics::ServerMetrics>,
    pub(super) session_metrics: Arc<session_registry::SessionMetrics>,
    pub(super) limits: limits::Limits,
    pub(super) rate_limits: rate_limit::RateLimits,
}

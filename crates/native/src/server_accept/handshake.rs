//! Server accept loop, handshake timeout/admission, rate limiting, and maxSessions gate.

use super::{session_counters, session_driver, HandshakeAdmission};
use crate::close_info::{
    LogEvent, SessionEvent, LIMIT_EXCEEDED_CLOSE_CODE, SERVER_CLOSING_CLOSE_CODE,
    SERVER_CLOSING_CLOSE_REASON,
};
use crate::runtime_events::{emit_log, log_observed};
use crate::{limits, panic_guard, rate_limit, server, server_metrics, spawn_tracked};
use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::watch;
use wtransport::{Endpoint, VarInt};

#[derive(Clone)]
pub(super) struct AcceptCtx {
    pub(super) owner_server_id: u64,
    pub(super) metrics: Arc<server_metrics::ServerMetrics>,
    pub(super) limits: limits::Limits,
    pub(super) rate_limits: rate_limit::RateLimits,
    pub(super) session_tx: Option<tokio::sync::mpsc::Sender<SessionEvent>>,
    pub(super) log_tx: Option<tokio::sync::mpsc::Sender<LogEvent>>,
    pub(super) debug_logs: bool,
    pub(super) allow_early_session: bool,
    /// Changes once `server.close()` began; see `drive_accepted_session`.
    pub(super) shutdown: watch::Receiver<()>,
}

impl AcceptCtx {
    fn log(&self, level: &str, msg: std::fmt::Arguments<'_>, peer: Option<(IpAddr, u32)>) {
        let peer = peer
            .filter(|_| log_observed(&self.log_tx))
            .map(|(ip, port)| (ip.to_string(), port));
        let (ip, port) = match &peer {
            Some((ip, port)) => (Some(ip.as_str()), Some(*port)),
            None => (None, None),
        };
        emit_log(&self.log_tx, !self.debug_logs, level, msg, None, ip, port);
    }
}

pub(super) fn spawn_accept_loop(
    server_ep: Endpoint<wtransport::endpoint::endpoint_side::Server>,
    mut shutdown_rx: watch::Receiver<()>,
    ctx: AcceptCtx,
) {
    let owner_server_id = ctx.owner_server_id;
    let metrics = Arc::clone(&ctx.metrics);
    spawn_tracked::spawn_tracked(
        metrics,
        owner_server_id,
        spawn_tracked::TaskKind::Accept,
        panic_guard::PanicScope::Server(owner_server_id),
        async move {
            loop {
                let incoming = server_ep.accept();
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        // `close_all_for_owner` closes every session still
                        // registered with 3993; the endpoint close below would
                        // overwrite the close of one the application ended
                        // just before, so let those get out first.
                        crate::session_registry::wait_for_owner_closes(owner_server_id).await;
                        server_ep.close(
                            VarInt::from_u32(SERVER_CLOSING_CLOSE_CODE),
                            SERVER_CLOSING_CLOSE_REASON.as_bytes(),
                        );
                        // Attempts that arrived after the loop stopped accepting
                        // would otherwise be dropped unanswered.
                        server_ep.refuse_queued().await;
                        break;
                    }
                    incoming_session = incoming => {
                        let handshake = server::HandshakeDeadline::start(ctx.limits.handshake_timeout_ms);
                        if !ctx.metrics.try_acquire_handshake(ctx.limits.max_handshakes_in_flight) {
                            incoming_session.refuse();
                            ctx.metrics.limit_exceeded_count.fetch_add(1, Ordering::Relaxed);
                            ctx.log("warn", format_args!("limit exceeded: maxHandshakesInFlight"), None);
                            continue;
                        }
                        let admission = HandshakeAdmission::new(Arc::clone(&ctx.metrics));
                        let task_ctx = ctx.clone();
                        spawn_tracked::spawn_tracked(
                            Arc::clone(&ctx.metrics),
                            ctx.owner_server_id,
                            spawn_tracked::TaskKind::Session,
                            // Dropping the task gives back its slots and closes its connection.
                            panic_guard::PanicScope::LogOnly,
                            async move {
                                handle_incoming_session(incoming_session, handshake, admission, task_ctx).await;
                            },
                        );
                    }
                }
            }
        },
    );
}

/// An error and its sources as `outer <- inner <- ...`, written only when a
/// log event is actually formatted.
struct ErrorChain<'a>(&'a dyn std::error::Error);

impl std::fmt::Display for ErrorChain<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)?;
        let mut src = self.0;
        while let Some(s) = src.source() {
            write!(f, " <- {s}")?;
            src = s;
        }
        Ok(())
    }
}

async fn handle_incoming_session(
    incoming_session: wtransport::endpoint::IncomingSession,
    handshake: server::HandshakeDeadline,
    handshake_admission: HandshakeAdmission,
    ctx: AcceptCtx,
) {
    let _handshake_admission = handshake_admission;
    let incoming_peer = incoming_session.remote_address();
    let (in_ip, in_port) = (incoming_peer.ip(), u32::from(incoming_peer.port()));
    let session_request = match handshake.bound(incoming_session).await {
        Ok(Ok(r)) => {
            ctx.log(
                "debug",
                format_args!("CONNECT received authority={:?}", r.authority()),
                None,
            );
            r
        }
        Err(server::HandshakeTimedOut) => {
            ctx.metrics
                .limit_exceeded_count
                .fetch_add(1, Ordering::Relaxed);
            ctx.log(
                "debug",
                format_args!(
                    "handshake timed out before CONNECT (handshakeTimeoutMs={})",
                    ctx.limits.handshake_timeout_ms
                ),
                Some((in_ip, in_port)),
            );
            return;
        }
        Ok(Err(e)) => {
            ctx.log(
                "warn",
                format_args!("handshake failed (incoming_session): {}", ErrorChain(&e)),
                Some((in_ip, in_port)),
            );
            return;
        }
    };

    let is_0rtt = session_request.is_0rtt();
    // Peer-chosen text that only log lines read; not copied when none is seen.
    let authority = if log_observed(&ctx.log_tx) {
        session_request.authority().to_owned()
    } else {
        String::new()
    };
    let peer_addr = session_request.remote_address();
    let peer_ip_addr = peer_addr.ip();
    let (peer_ip, peer_port) = (peer_ip_addr.to_string(), peer_addr.port() as u32);
    let rl = &ctx.rate_limits;

    if !rate_limit::try_acquire_handshake(
        ctx.owner_server_id,
        peer_ip_addr,
        rl.handshakes_per_sec,
        rl.handshakes_burst,
    ) {
        ctx.metrics
            .rate_limited_count
            .fetch_add(1, Ordering::Relaxed);
        ctx.log(
            "warn",
            format_args!("rate limited: handshake token bucket"),
            Some((peer_ip_addr, peer_port)),
        );
        let _ = handshake.bound(session_request.too_many_requests()).await;
        return;
    }
    if !rate_limit::try_acquire_per_ip_session_with_prefix(
        ctx.owner_server_id,
        peer_ip_addr,
        rl.handshakes_burst_per_ip,
        rl.handshakes_burst_per_prefix,
    ) {
        ctx.metrics
            .rate_limited_count
            .fetch_add(1, Ordering::Relaxed);
        ctx.log(
            "warn",
            format_args!("rate limited: per-IP handshake burst"),
            Some((peer_ip_addr, peer_port)),
        );
        let _ = handshake.bound(session_request.too_many_requests()).await;
        return;
    }
    let (mut counters, previous) = session_counters::SessionCounters::take(
        ctx.owner_server_id,
        peer_ip_addr,
        Arc::clone(&ctx.metrics),
    );
    if previous >= ctx.limits.max_sessions {
        ctx.metrics
            .session_cap_refusals
            .fetch_add(1, Ordering::Relaxed);
        counters.release();
        ctx.metrics
            .limit_exceeded_count
            .fetch_add(1, Ordering::Relaxed);
        ctx.log(
            "warn",
            format_args!("limit exceeded: maxSessions"),
            Some((peer_ip_addr, peer_port)),
        );
        // Refuse at the CONNECT, before any 200: a client must never
        // see its session established and then closed with 3992.
        session_request.close(
            VarInt::from_u32(LIMIT_EXCEEDED_CLOSE_CODE),
            b"E_LIMIT_EXCEEDED",
        );
        return;
    }
    ctx.metrics
        .session_high_water
        .fetch_max(previous + 1, Ordering::Relaxed);
    ctx.metrics
        .session_reservations
        .fetch_add(1, Ordering::Relaxed);
    panic_guard::panic_point(ctx.owner_server_id, "reserved");
    let accept_result = match handshake.bound(session_request.accept()).await {
        Ok(r) => r,
        Err(server::HandshakeTimedOut) => {
            counters.release();
            ctx.metrics
                .limit_exceeded_count
                .fetch_add(1, Ordering::Relaxed);
            ctx.log(
                "debug",
                format_args!("handshake timed out answering CONNECT authority={authority:?} (handshakeTimeoutMs={})", ctx.limits.handshake_timeout_ms),
                Some((in_ip, in_port)),
            );
            return;
        }
    };
    match accept_result {
        Ok(connection) => {
            ctx.metrics.handshake_histogram.observe(handshake.elapsed());
            ctx.log(
                "info",
                format_args!("session accepted peer={peer_ip}:{peer_port} authority={authority:?}"),
                Some((peer_ip_addr, peer_port)),
            );
            drop(_handshake_admission);
            session_driver::drive_accepted_session(
                connection, counters, peer_addr, peer_ip, peer_port, is_0rtt, ctx,
            )
            .await;
        }
        Err(e) => {
            counters.release();
            ctx.log(
                "error",
                format_args!(
                    "session accept failed authority={authority:?} error={}",
                    ErrorChain(&e)
                ),
                None,
            );
        }
    }
}

#[cfg(test)]
#[path = "handshake_tests.rs"]
mod tests;

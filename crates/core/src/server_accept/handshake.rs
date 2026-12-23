//! Server handshake timeout/admission, rate limiting, and maxSessions gate.

use super::request::{self, SessionRequest, Verdict};
use super::{HandshakeAdmission, session_counters, session_driver};
use crate::close_info::{
    LIMIT_EXCEEDED_CLOSE_CODE, LogEvent, SERVER_CLOSING_CLOSE_CODE, SERVER_CLOSING_CLOSE_REASON,
    SessionEvent,
};
use crate::runtime_events::{LogLevel, LogText, emit_log, renders_text};
use crate::{limits, panic_guard, rate_limit, server, server_metrics};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::watch;
use wtransport::VarInt;

#[derive(Clone)]
pub(super) struct AcceptCtx {
    pub(super) engine: crate::engine::EngineRef,
    pub(super) owner_server_id: u64,
    pub(super) metrics: Arc<server_metrics::ServerMetrics>,
    pub(super) limits: limits::Limits,
    pub(super) rate_limits: rate_limit::RateLimits,
    pub(super) session_tx: Option<tokio::sync::mpsc::Sender<SessionEvent>>,
    pub(super) request_tx: Option<tokio::sync::mpsc::Sender<SessionRequest>>,
    pub(super) log_tx: Option<tokio::sync::mpsc::Sender<LogEvent>>,
    pub(super) log_text: LogText,
    pub(super) early_data: crate::server_spawn::EarlyData,
    /// Changes once `server.close()` began; see `drive_accepted_session`.
    pub(super) shutdown: watch::Receiver<()>,
}

impl AcceptCtx {
    pub(super) fn log(
        &self,
        level: LogLevel,
        msg: std::fmt::Arguments<'_>,
        peer: Option<(IpAddr, u32)>,
    ) {
        let peer = peer
            .filter(|_| renders_text(&self.log_tx, self.log_text, level))
            .map(|(ip, port)| (ip.to_string(), port));
        let (ip, port) = match &peer {
            Some((ip, port)) => (Some(ip.as_str()), Some(*port)),
            None => (None, None),
        };
        emit_log(&self.log_tx, self.log_text, level, msg, None, ip, port);
    }

    /// Whether a line embedding the peer's `:authority` (debug, info and
    /// error lines) can be read by anyone; otherwise it is never copied.
    fn shows_authority(&self) -> bool {
        renders_text(&self.log_tx, self.log_text, LogLevel::Info)
            || renders_text(&self.log_tx, self.log_text, LogLevel::Error)
    }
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

pub(super) async fn handle_incoming_session(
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
                LogLevel::Debug,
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
                LogLevel::Debug,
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
                LogLevel::Warn,
                format_args!("handshake failed (incoming_session): {}", ErrorChain(&e)),
                Some((in_ip, in_port)),
            );
            return;
        }
    };

    let arrival = if session_request.is_0rtt() {
        crate::session_registry::Arrival::EarlyData
    } else {
        crate::session_registry::Arrival::Ordinary
    };
    // Peer-chosen text that only log lines read; not copied when none is seen.
    let authority = if ctx.shows_authority() {
        session_request.authority().to_owned()
    } else {
        String::new()
    };
    let peer_addr = session_request.remote_address();
    let peer_ip_addr = peer_addr.ip();
    let (peer_ip, peer_port) = (peer_ip_addr.to_string(), peer_addr.port() as u32);
    let rl = &ctx.rate_limits;

    if !ctx.engine.limiter.try_acquire_handshake(
        ctx.owner_server_id,
        peer_ip_addr,
        rl.handshakes_per_sec,
        rl.handshakes_burst,
    ) {
        ctx.metrics
            .rate_limited_count
            .fetch_add(1, Ordering::Relaxed);
        ctx.log(
            LogLevel::Warn,
            format_args!("rate limited: handshake token bucket"),
            Some((peer_ip_addr, peer_port)),
        );
        let _ = handshake.bound(session_request.too_many_requests()).await;
        return;
    }
    if !ctx.engine.limiter.try_acquire_per_ip_session_with_prefix(
        ctx.owner_server_id,
        peer_ip_addr,
        rl.handshakes_burst_per_ip,
        rl.handshakes_burst_per_prefix,
    ) {
        ctx.metrics
            .rate_limited_count
            .fetch_add(1, Ordering::Relaxed);
        ctx.log(
            LogLevel::Warn,
            format_args!("rate limited: per-IP handshake burst"),
            Some((peer_ip_addr, peer_port)),
        );
        let _ = handshake.bound(session_request.too_many_requests()).await;
        return;
    }
    let (mut counters, previous) = session_counters::SessionCounters::take(
        Arc::clone(&ctx.engine),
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
            LogLevel::Warn,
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
    let verdict = match &ctx.request_tx {
        Some(requests) => Some(request::decide(requests, &session_request, &handshake, &ctx).await),
        None => None,
    };
    let answer = match verdict {
        None => None,
        Some(Verdict::Accept(answer)) => Some(answer),
        Some(Verdict::Reject(refusal)) => {
            counters.release();
            ctx.log(
                LogLevel::Info,
                format_args!("CONNECT rejected by the application: {refusal:?}"),
                Some((peer_ip_addr, peer_port)),
            );
            let _ = handshake
                .bound(request::refuse(session_request, refusal))
                .await;
            return;
        }
        Some(Verdict::TimedOut) => {
            counters.release();
            ctx.metrics
                .limit_exceeded_count
                .fetch_add(1, Ordering::Relaxed);
            ctx.log(
                LogLevel::Warn,
                format_args!(
                    "CONNECT left undecided by the application (handshakeTimeoutMs={})",
                    ctx.limits.handshake_timeout_ms
                ),
                Some((peer_ip_addr, peer_port)),
            );
            return;
        }
        Some(Verdict::ServerClosing) => {
            session_request.close(
                VarInt::from_u32(SERVER_CLOSING_CLOSE_CODE),
                SERVER_CLOSING_CLOSE_REASON.as_bytes(),
            );
            return;
        }
    };
    let accept_result = match handshake.bound(session_request.accept()).await {
        Ok(r) => r,
        Err(server::HandshakeTimedOut) => {
            counters.release();
            ctx.metrics
                .limit_exceeded_count
                .fetch_add(1, Ordering::Relaxed);
            ctx.log(
                LogLevel::Debug,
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
                LogLevel::Info,
                format_args!("session accepted peer={peer_ip}:{peer_port} authority={authority:?}"),
                Some((peer_ip_addr, peer_port)),
            );
            drop(_handshake_admission);
            session_driver::drive_accepted_session(
                connection,
                session_driver::Admitted {
                    counters,
                    peer_addr,
                    peer_ip,
                    peer_port,
                    arrival,
                    answer,
                },
                ctx,
            )
            .await;
        }
        Err(e) => {
            counters.release();
            ctx.log(
                LogLevel::Error,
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

//! The server accept loop: admits each connection attempt into a tracked
//! handshake task until shutdown or the loss of the endpoint.

use super::HandshakeAdmission;
use super::handshake::{AcceptCtx, handle_incoming_session};
use crate::close_info::{SERVER_CLOSING_CLOSE_CODE, SERVER_CLOSING_CLOSE_REASON};
use crate::runtime_events::{LogLevel, report_stderr};
use crate::{panic_guard, server, spawn_tracked};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::watch;
use wtransport::{Endpoint, VarInt};

pub(super) fn spawn_accept_loop(
    server_ep: Endpoint<wtransport::endpoint::endpoint_side::Server>,
    shutdown_rx: watch::Receiver<()>,
    ctx: AcceptCtx,
) {
    spawn_tracked::spawn_tracked(
        Arc::clone(&ctx.engine),
        Arc::clone(&ctx.metrics),
        ctx.owner_server_id,
        spawn_tracked::TaskKind::Accept,
        panic_guard::PanicScope::Server {
            engine: Arc::clone(&ctx.engine),
            owner: ctx.owner_server_id,
        },
        accept_loop(server_ep, shutdown_rx, ctx),
    );
}

async fn accept_loop(
    server_ep: Endpoint<wtransport::endpoint::endpoint_side::Server>,
    mut shutdown_rx: watch::Receiver<()>,
    ctx: AcceptCtx,
) {
    let owner_server_id = ctx.owner_server_id;
    loop {
        let incoming = server_ep.try_accept();
        tokio::select! {
            _ = shutdown_rx.changed() => {
                // `close_all_for_owner` closes every session still
                // registered with 3993; the endpoint close below would
                // overwrite the close of one the application ended
                // just before, so let those get out first.
                ctx.engine.sessions.wait_for_owner_closes(owner_server_id).await;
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
                // Only this loop closes the endpoint, so `None` means quinn
                // lost its driver (a fatal socket error). Close the sessions
                // as a contained panic of this task would have.
                let Some(incoming_session) = incoming_session else {
                    report_stderr!(
                        "webtransport-native: QUIC endpoint driver lost; server {owner_server_id} stopped accepting"
                    );
                    ctx.engine.sessions.close_all_for_owner(owner_server_id, 0, b"panic teardown");
                    break;
                };
                let handshake = server::HandshakeDeadline::start(ctx.limits.handshake_timeout_ms);
                if !ctx.metrics.try_acquire_handshake(ctx.limits.max_handshakes_in_flight) {
                    incoming_session.refuse();
                    ctx.metrics.limit_exceeded_count.fetch_add(1, Ordering::Relaxed);
                    ctx.log(LogLevel::Warn, format_args!("limit exceeded: maxHandshakesInFlight"), None);
                    continue;
                }
                let admission = HandshakeAdmission::new(Arc::clone(&ctx.metrics));
                let task_ctx = ctx.clone();
                spawn_tracked::spawn_tracked(
                    Arc::clone(&ctx.engine),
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
}

#[cfg(test)]
#[path = "accept_loop_tests.rs"]
mod tests;

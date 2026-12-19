//! Post-accept server session registration, 0-RTT gate, and loop launch.

use super::session_counters::SessionCounters;
use super::{datagram_loop, stream_accept, stream_create};
use crate::close_info::{SessionAccepted, SessionEvent};
use crate::{limits, panic_guard, rate_limit, server_metrics, session_registry};
use std::sync::Arc;

/// Owns how one accepted session ends: its counters, its connection and the
/// single `Closed` event JavaScript waits for. [`finish`](Self::finish) is the
/// normal end. Dropped before that, it closes the connection; after a panic it
/// also sends the event, while an aborted task leaves that to the server's
/// `close()`, the only caller that aborts.
pub(super) struct SessionEnd {
    pub(super) conn: wtransport::Connection,
    /// The server, for a test's panic points.
    owner: u64,
    counters: SessionCounters,
    session_metrics: Arc<session_registry::SessionMetrics>,
    events: Option<tokio::sync::mpsc::Sender<SessionEvent>>,
    /// JavaScript was told about this session.
    announced: bool,
    state: EndState,
}

/// How far a session's end has gone. Settled without Finished is a task
/// aborted or panicking while it sent the `Closed` event.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EndState {
    Open,
    /// Counters folded and released.
    Settled,
    /// Settled, and the `Closed` event sent.
    Finished,
}

impl SessionEnd {
    fn settle(&mut self, code: Option<u32>) {
        self.settle_with(code, |conn| {
            Some(conn.quic_connection().stats().datagrams_dropped)
        });
    }

    /// Folds the connection's evictions, if `dropped` can read them, then
    /// records the close and releases the counters whatever it returned.
    fn settle_with(
        &mut self,
        code: Option<u32>,
        dropped: impl FnOnce(&wtransport::Connection) -> Option<u64>,
    ) {
        if self.state != EndState::Open {
            return;
        }
        self.state = EndState::Settled;
        let metrics = &self.counters.metrics;
        // The last read of this connection's evictions: the server total keeps
        // them once the session leaves the registry.
        if let Some(dropped) = dropped(&self.conn) {
            metrics.fold_transport_buffer_drops(
                &self.session_metrics.datagrams_evicted_counted,
                dropped,
            );
        }
        metrics.record_session_close(code);
        self.counters.release();
    }

    /// The end of a task that panicked. A panic inside quinn leaves the
    /// connection's mutex poisoned, so every later quinn call panics too, and a
    /// second panic escaping this drop while it unwinds would abort the
    /// process. Each quinn call is contained on its own: the counters are
    /// released even when the eviction count cannot be read.
    fn settle_after_panic(&mut self) {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let owner = self.owner;
        let conn = &self.conn;
        // A close that panics leaves nothing to undo.
        let _closed = catch_unwind(AssertUnwindSafe(|| {
            panic_guard::panic_point(owner, "teardown close");
            conn.close(wtransport::VarInt::from_u32(0), b"panic teardown");
        }));
        self.settle_with(None, |conn| {
            catch_unwind(AssertUnwindSafe(|| {
                panic_guard::panic_point(owner, "teardown stats");
                conn.quic_connection().stats().datagrams_dropped
            }))
            .ok()
        });
    }

    pub(super) async fn finish(&mut self, code: Option<u32>, reason: Option<String>, label: &str) {
        self.settle(code);
        if let Some(tx) = &self.events {
            let id = self.counters.id.to_string();
            if tx
                .send(SessionEvent::Closed { id, code, reason })
                .await
                .is_err()
            {
                crate::runtime_events::report_stderr!(
                    "webtransport-native: {} event dropped for id={} (listener gone)",
                    label,
                    self.counters.id
                );
            }
        }
        self.state = EndState::Finished;
    }
}

impl Drop for SessionEnd {
    fn drop(&mut self) {
        if self.state == EndState::Finished {
            return;
        }
        if !std::thread::panicking() {
            self.conn.close(
                wtransport::VarInt::from_u32(crate::SERVER_CLOSING_CLOSE_CODE),
                crate::SERVER_CLOSING_CLOSE_REASON.as_bytes(),
            );
            self.settle(None);
            return;
        }
        self.settle_after_panic();
        let Some(tx) = self.events.take().filter(|_| self.announced) else {
            return;
        };
        let event = SessionEvent::Closed {
            id: self.counters.id.to_string(),
            code: None,
            reason: None,
        };
        // A full channel is a slow listener, which still gets the event.
        if let Err(tokio::sync::mpsc::error::TrySendError::Full(event)) = tx.try_send(event)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                let _ = tx.send(event).await;
            });
        }
    }
}

pub(super) async fn drive_accepted_session(
    connection: wtransport::Connection,
    session_counters: SessionCounters,
    peer_addr: std::net::SocketAddr,
    peer_ip: String,
    peer_port: u32,
    arrival: session_registry::Arrival,
    ctx: super::handshake::AcceptCtx,
) {
    let super::handshake::AcceptCtx {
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
        datagram_capacity_notify,
    } = session_registry::insert(
        id.to_string(),
        owner_server_id,
        connection.clone(),
        metrics.clone(),
        limits.clone(),
        arrival,
    );
    let mut end = SessionEnd {
        conn: connection.clone(),
        owner: owner_server_id,
        counters: session_counters,
        session_metrics: Arc::clone(&session_metrics),
        events: stx,
        announced: false,
        state: EndState::Open,
    };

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

    if arrival == session_registry::Arrival::EarlyData {
        let zero_rtt = session_registry::zero_rtt_state(&id);
        if early_data.surfaces_early_session() {
            if let Some(zero_rtt) = zero_rtt {
                let conn_confirm = connection.clone();
                // Exception (A3): this watcher is untracked by gauges and
                // OWNER_ABORTS. It awaits only `handshake_confirmed()`, which
                // resolves when the handshake confirms or the connection is
                // lost, and every close path closes the connection first, so
                // its lifetime is bounded by the connection; the socket wait in
                // close covers the residual clone, and PanicScope::Session
                // observes a panic. Counting it would change the visible
                // sessionTasksActive/streamTasksActive during early sessions.
                // Expires if it ever awaits anything but the connection.
                panic_guard::spawn_quic_task_scoped(
                    panic_guard::PanicScope::Session(id.clone()),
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
    let stream_state = session_registry::stream_driver_state(&id);

    if let Some(tx) = &end.events {
        end.announced = true;
        if tx
            .send(SessionEvent::Accepted(SessionAccepted {
                id: id.to_string(),
                peer_ip,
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

    let ctx = SessionContext {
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
    datagram_loop::spawn_datagram_receive_loop(ctx, dgram_tx, datagram_capacity_notify, end);
}

/// What every loop of one accepted session shares.
#[derive(Clone)]
pub(super) struct SessionContext {
    pub(super) id: Arc<str>,
    pub(super) owner_server_id: u64,
    pub(super) peer_addr: std::net::SocketAddr,
    pub(super) conn: wtransport::Connection,
    pub(super) metrics: Arc<server_metrics::ServerMetrics>,
    pub(super) session_metrics: Arc<session_registry::SessionMetrics>,
    pub(super) limits: limits::Limits,
    pub(super) rate_limits: rate_limit::RateLimits,
}

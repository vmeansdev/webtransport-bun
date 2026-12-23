//! Server handshake deadline and graceful close-drain coordination.

use super::*;

/// The single `handshakeTimeoutMs` budget of one incoming connection.
///
/// Started when the endpoint hands the accept loop a new connection attempt
/// (its first Initial packet), so one deadline covers the QUIC and TLS
/// handshake, reading the CONNECT request and answering it. Each step that
/// runs under [`HandshakeDeadline::bound`] gets only what the earlier steps
/// left, and a peer that stalls anywhere gives its `maxHandshakesInFlight`
/// slot back when the budget runs out rather than at the idle timeout.
pub(crate) struct HandshakeDeadline {
    started: tokio::time::Instant,
    deadline: tokio::time::Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HandshakeTimedOut;

impl HandshakeDeadline {
    pub(crate) fn start(timeout_ms: u64) -> Self {
        let started = tokio::time::Instant::now();
        // tokio's own timeout() saturates the same way: a budget too large for
        // the clock means "effectively never", not a panic in the accept loop.
        let deadline = match started.checked_add(Duration::from_millis(timeout_ms)) {
            Some(deadline) => deadline,
            None => started + Duration::from_secs(365 * 24 * 60 * 60),
        };
        Self { started, deadline }
    }

    /// Runs one handshake step under the shared deadline. On expiry the step is
    /// dropped, which for an incoming session drops the connection with it.
    pub(crate) async fn bound<F: IntoFuture>(
        &self,
        step: F,
    ) -> std::result::Result<F::Output, HandshakeTimedOut> {
        tokio::time::timeout_at(self.deadline, step)
            .await
            .map_err(|_| HandshakeTimedOut)
    }

    pub(crate) fn at(&self) -> tokio::time::Instant {
        self.deadline
    }

    /// Time since the connection attempt arrived: the handshake latency once
    /// the CONNECT request has been accepted.
    pub(crate) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

#[derive(Clone, Copy)]
pub struct CloseDrainTiming {
    pub(crate) grace_period: Duration,
    pub(crate) abort_period: Duration,
    pub(crate) poll_interval: Duration,
    /// After a clean drain, how long close waits for the UDP socket at most.
    pub(crate) socket_release: Duration,
}

impl CloseDrainTiming {
    pub const fn production() -> Self {
        Self {
            grace_period: Duration::from_secs(5),
            abort_period: Duration::from_secs(5),
            poll_interval: Duration::from_millis(50),
            socket_release: Duration::from_secs(1),
        }
    }
}

/// How long the endpoint driver outlives a drain at most. Until its closing
/// period ends (three probe timeouts, about 3 s before a round trip was
/// measured), a closed connection answers a peer that missed the close, and
/// only a live driver can. So `close()` does not wait for this.
pub(crate) const ENDPOINT_LINGER: Duration = Duration::from_secs(5);

/// The witness sees the last owner of the socket let go, and the descriptor is
/// closed by what that owner does next, on its thread. quinn's socket type has
/// no hook for the moment after, so give it this long.
const DESCRIPTOR_CLOSE: Duration = Duration::from_millis(10);

pub const SOCKET_HELD_LOG: &str =
    "server close: the UDP socket was still held after the drain; close resolved without it";

/// Whether nothing this server owns can still run.
///
/// `pending_async_ops` is the N-API half of the answer and the reason this
/// predicate exists in this shape: tracked tokio tasks are abortable, but an
/// unsettled session operation's promise is not — it keeps the host event loop
/// referenced until it resolves. A close that ignored them could report a
/// clean shutdown and still leave the process alive with no sockets open.
///
/// Exception (A3): server stream bridges are not counted, so a clean close does
/// not wait for them; only a close that reaches its abort phase aborts them. Counting them would hold every close that has a parked,
/// unread stream until the grace period ends, a close-timing change the
/// maintainer declined (proposal-p4 4.32(ii), 2026-12-18); a bridge holds a
/// connection clone and ends when close closes that connection. Expires if
/// close must guarantee a bridge's last write reached the peer before it
/// resolves.
pub(crate) fn server_runtime_is_idle(
    session_tasks: u64,
    stream_tasks: u64,
    sessions_active: u64,
    tracked_tasks: usize,
    pending_async_ops: u64,
) -> bool {
    session_tasks == 0
        && stream_tasks == 0
        && sessions_active == 0
        && tracked_tasks == 0
        && pending_async_ops == 0
}

/// Waits for this server's tasks, sessions and N-API promises to finish,
/// aborting them after the grace period. After a drain that needed no abort it
/// also waits for the endpoint's UDP socket to close, so the port can be bound
/// again at once; that wait ends at the phase deadline or `socket_release`
/// after the drain went idle, whichever is first, and its expiry is not an
/// error. `log` hears, once, that it expired. Either way the endpoint driver
/// ends at most [`ENDPOINT_LINGER`] after the drain went idle or aborted.
pub(crate) async fn wait_for_server_drain(
    engine: &crate::engine::EngineState,
    metrics: &ServerMetrics,
    server_id: u64,
    timing: CloseDrainTiming,
    log: &Option<tokio::sync::mpsc::Sender<crate::LogEvent>>,
) -> Option<String> {
    let mut aborted_tasks = 0usize;
    let mut abort_attempted = false;
    let mut phase_deadline = tokio::time::Instant::now() + timing.grace_period;
    loop {
        let session_tasks = metrics.session_tasks_active.load(Ordering::Relaxed);
        let stream_tasks = metrics.stream_tasks_active.load(Ordering::Relaxed);
        let accept_tasks = metrics.accept_tasks_active.load(Ordering::Relaxed);
        let sessions_active = metrics.sessions_active.load(Ordering::SeqCst);
        let tracked_tasks = engine.tasks.server_task_count(server_id);
        let pending_async_ops = engine.async_ops.owner_pending(server_id);
        if accept_tasks == 0
            && server_runtime_is_idle(
                session_tasks,
                stream_tasks,
                sessions_active,
                tracked_tasks,
                pending_async_ops,
            )
        {
            engine.async_ops.forget_owner(server_id);
            if !abort_attempted {
                wait_for_socket_release(metrics, timing, phase_deadline, log).await;
            }
            return None;
        }

        let now = tokio::time::Instant::now();
        if now >= phase_deadline {
            if !abort_attempted {
                aborted_tasks = engine.tasks.abort_server_tasks(server_id);
                engine.sessions.close_all_for_owner(
                    server_id,
                    crate::SERVER_CLOSING_CLOSE_CODE,
                    crate::SERVER_CLOSING_CLOSE_REASON.as_bytes(),
                );
                // After the sessions close, so a bridge's reset adds nothing
                // to what the peer already sees.
                engine.bridges.abort_owner(server_id);
                // This close does not wait for the socket, and the peers still
                // get their closes before the driver goes.
                metrics
                    .endpoint_cut
                    .arm(tokio::time::Instant::now() + ENDPOINT_LINGER);
                abort_attempted = true;
                phase_deadline = now + timing.abort_period;
            } else {
                // Name what is still in flight. An `asyncOps` remainder here is
                // the retained-reference signature: the process will stay alive
                // until those promises settle, and this string is the only
                // evidence of which lane held them.
                return Some(format!(
                    "E_BACKPRESSURE_TIMEOUT: server close abort timed out sessionsActive={} sessionTasksActive={} streamTasksActive={} acceptTasksActive={} trackedTasksActive={} abortedTasks={} asyncOpsPending={} asyncOps=[{}]",
                    sessions_active,
                    session_tasks,
                    stream_tasks,
                    accept_tasks,
                    tracked_tasks,
                    aborted_tasks,
                    pending_async_ops,
                    engine.async_ops.owner_breakdown(server_id),
                ));
            }
        }
        tokio::time::sleep(timing.poll_interval).await;
    }
}

async fn wait_for_socket_release(
    metrics: &ServerMetrics,
    timing: CloseDrainTiming,
    phase_deadline: tokio::time::Instant,
    log: &Option<tokio::sync::mpsc::Sender<crate::LogEvent>>,
) {
    // Outlasts this wait and the phase: a peer that missed its close is told
    // again after close() returned.
    metrics
        .endpoint_cut
        .arm(tokio::time::Instant::now() + ENDPOINT_LINGER);
    let limit = phase_deadline.min(tokio::time::Instant::now() + timing.socket_release);
    while !metrics.udp_socket.released() {
        if tokio::time::Instant::now() >= limit {
            // The text names no peer, so it is never redacted.
            crate::emit_log(
                log,
                crate::LogText::Verbatim,
                crate::LogLevel::Debug,
                format_args!("{SOCKET_HELD_LOG}"),
                None,
                None,
                None,
            );
            return;
        }
        tokio::time::sleep(timing.poll_interval).await;
    }
    if metrics.udp_socket.was_bound() {
        tokio::time::sleep(DESCRIPTOR_CLOSE).await;
    }
}

#[cfg(test)]
#[path = "socket_release_tests.rs"]
mod socket_release_tests;

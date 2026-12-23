//! One session of either side, for a caller that treats a client's and a
//! server's alike.

mod datagrams;
mod reading;
mod sink;
mod streams;

pub use datagrams::ReceivedDatagram;
pub use sink::StreamSink;
pub use streams::Stream;

use crate::client::{ClientConfig, ClientSession};
use crate::client_log::ClientLogChannel;
use crate::close_info::SessionAccepted;
use crate::engine::EngineRef;
use crate::error::{WtCode, WtError, WtResult};
use crate::metrics::{QuicConnectionStats, SessionMetricsSnapshot};
use crate::session_registry::{Arrival, ClosedWith, SessionMetrics, ZeroRtt, ZeroRttState};
use crate::{SessionRequest, session};
use std::future::Future;
use std::sync::Arc;

/// Owns one session. Dropping it closes the session with code 0, whatever is
/// still pending on it; the futures its methods return do not keep it open.
pub struct Session {
    side: Side,
    metrics: Arc<SessionMetrics>,
}

enum Side {
    Client(Box<ClientSession>),
    Server(ServerSide),
}

struct ServerSide {
    engine: EngineRef,
    id: Arc<str>,
    peer_ip: String,
    peer_port: u32,
    zero_rtt: ZeroRttState,
}

impl ServerSide {
    /// What a future looks the session up with, without keeping it open.
    fn key(&self) -> (EngineRef, Arc<str>) {
        (Arc::clone(&self.engine), Arc::clone(&self.id))
    }

    fn conn(&self) -> Option<wtransport::Connection> {
        self.engine
            .sessions
            .get(&self.id)
            .map(|handles| handles.conn)
    }
}

/// What a call took from its side before it returned, for its future.
enum Begun<C, S> {
    Client(C),
    Server(S),
}

/// A connect on its own task, which goes with it.
struct Connecting(tokio::task::JoinHandle<WtResult<Session>>);

impl Drop for Connecting {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn lost(task: tokio::task::JoinError) -> WtError {
    WtError::new(WtCode::ESessionClosed, task.to_string())
}

impl Session {
    /// Connects on the engine's client runtime, so any runtime may poll the
    /// future. Dropping it cancels the connect.
    pub fn connect(
        engine: &EngineRef,
        url: String,
        config: ClientConfig,
        log: Option<ClientLogChannel>,
    ) -> impl Future<Output = WtResult<Self>> + Send + 'static + use<> {
        let engine = Arc::clone(engine);
        async move {
            engine.start_client_runtime()?;
            let runtime = engine.client_runtime().clone();
            let mut connecting = Connecting(runtime.spawn(async move {
                let limits = config.limits.clone();
                let config = Ok(&config);
                ClientSession::connect(&engine, &url, config, limits, log, |_| {})
                    .await
                    .map(Self::client)
            }));
            (&mut connecting.0).await.map_err(lost)?
        }
    }

    /// Accepts a request, decided as soon as this returns. A session whose
    /// future is dropped before it is taken closes.
    pub fn accept(
        engine: &EngineRef,
        request: SessionRequest,
    ) -> impl Future<Output = WtResult<Self>> + Send + 'static + use<> {
        let accepted = request.accept();
        let owner = Arc::clone(engine);
        // Not aborted with the future: the session it may still produce would
        // then have no owner to close it.
        let task = engine.server_runtime().spawn(async move {
            let accepted = accepted.await?;
            Self::server(&owner, accepted)
                .ok_or_else(|| WtError::exact(session::SendRefusal::SessionClosed.code()))
        });
        async move { task.await.map_err(lost)? }
    }

    pub fn client(session: ClientSession) -> Self {
        Self {
            metrics: session.stream_budget(),
            side: Side::Client(Box::new(session)),
        }
    }

    /// Takes over a session the server accepted; `None` once it is gone.
    pub fn server(engine: &EngineRef, accepted: SessionAccepted) -> Option<Self> {
        let SessionAccepted {
            id,
            peer_ip,
            peer_port,
        } = accepted;
        let metrics = engine.sessions.get_session_metrics(&id)?;
        let zero_rtt = engine
            .sessions
            .zero_rtt_state(&id)
            .unwrap_or_else(|| ZeroRttState::new(Arrival::Ordinary));
        Some(Self {
            metrics,
            side: Side::Server(ServerSide {
                engine: Arc::clone(engine),
                id: id.into(),
                peer_ip,
                peer_port,
                zero_rtt,
            }),
        })
    }

    pub fn id(&self) -> &str {
        match &self.side {
            Side::Client(session) => &session.id,
            Side::Server(session) => &session.id,
        }
    }

    pub fn peer(&self) -> (&str, u32) {
        match &self.side {
            Side::Client(session) => (&session.peer_ip, session.peer_port),
            Side::Server(session) => (&session.peer_ip, session.peer_port),
        }
    }

    /// `Early` while what arrives may be a replay.
    pub fn zero_rtt(&self) -> ZeroRtt {
        match &self.side {
            Side::Client(session) if !session.has_0rtt() => ZeroRtt::Off,
            Side::Client(session) if session.accepted_0rtt() => ZeroRtt::Confirmed,
            Side::Client(session) if session.handshake_confirmed() => ZeroRtt::Refused,
            Side::Client(_) => ZeroRtt::Early,
            Side::Server(session) => session.zero_rtt.get(),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.metrics.lifecycle.is_closed()
    }

    /// Ends the session, telling the peer why. The first close is the one
    /// that counts.
    pub fn close(&self, code: u32, reason: &str) {
        match &self.side {
            Side::Client(session) => session.close(code, reason.to_owned()),
            Side::Server(session) => {
                session
                    .engine
                    .sessions
                    .close_session(&session.id, code, reason)
            }
        }
    }

    /// Resolves once the session has closed, with what it closed with.
    pub fn closed(&self) -> impl Future<Output = ClosedWith> + Send + 'static + use<> {
        let metrics = Arc::clone(&self.metrics);
        async move { metrics.lifecycle.closed_with().await }
    }

    /// Tells the peer the session goes away soon; it stays usable.
    pub fn drain(&self) {
        match &self.side {
            Side::Client(session) => session.drain(),
            Side::Server(session) => session.engine.sessions.drain_session(&session.id),
        }
    }

    /// Tells the peer to open no more sessions on this connection. Only a
    /// server can; on a client it does nothing and returns false.
    pub fn go_away(&self) -> bool {
        match &self.side {
            Side::Client(_) => false,
            Side::Server(session) => {
                session.engine.sessions.send_goaway(&session.id);
                true
            }
        }
    }

    /// Resolves once the peer asked to drain, or the session is over.
    pub fn draining(&self) -> impl Future<Output = ()> + Send + 'static + use<> {
        let conn = match &self.side {
            Side::Client(session) => session.transport.conn(),
            Side::Server(session) => session.conn(),
        };
        let metrics = Arc::clone(&self.metrics);
        async move {
            let Some(conn) = conn else { return };
            tokio::select! {
                _ = conn.draining() => {}
                _ = metrics.lifecycle.closed_with() => {}
            }
        }
    }

    /// Largest payload a datagram may have now, 0 once the session is over.
    pub fn max_datagram_size(&self) -> usize {
        if self.is_closed() {
            return 0;
        }
        match &self.side {
            Side::Client(session) => session.max_datagram_size() as usize,
            Side::Server(session) => {
                let limits = session.engine.sessions.get_limits(&session.id);
                let path = session.conn().and_then(|conn| conn.max_datagram_size());
                limits
                    .map_or(0, |limits| limits.max_datagram_size)
                    .min(path.unwrap_or(0))
            }
        }
    }

    pub fn metrics_snapshot(&self) -> SessionMetricsSnapshot {
        match &self.side {
            Side::Client(session) => session.metrics_snapshot(),
            Side::Server(own) => session::session_metrics_for_handle(
                &own.engine.sessions,
                Some(&self.metrics),
                &own.id,
            ),
        }
    }

    /// `None` once the session is over.
    pub fn connection_stats(&self) -> Option<QuicConnectionStats> {
        match &self.side {
            Side::Client(session) => session.connection_stats(),
            Side::Server(session) => session
                .conn()
                .map(|conn| crate::metrics::quic_stats_from_conn(&conn)),
        }
    }
}

impl Drop for Session {
    /// A client session closes with its last sender. The registry holds a
    /// server's, so letting go of that one has to say so.
    fn drop(&mut self) {
        if let Side::Server(session) = &self.side {
            session.engine.sessions.close_session(&session.id, 0, "");
        }
    }
}

#[cfg(test)]
#[path = "session_handle_tests.rs"]
mod tests;

//! A listening server and the requests of its clients.

use crate::config::TlsChange;
use crate::engine::OpsRuntime;
use crate::error::{Result, WebTransportError};
use crate::operation::{Gift, Operation};
use crate::returned::Returned;
use crate::session::Session;
use crate::stats::ServerStats;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::mpsc;
use webtransport_core::datagram_mirror::{DATAGRAM_MIRROR_MAX, MirrorFailure};
use webtransport_core::engine::EngineRef;
use webtransport_core::prometheus::prometheus_text;
use webtransport_core::server::{Server as Core, ServerEvents};
use webtransport_core::server_config::ServerConfig;
use webtransport_core::session_handle::Session as CoreSession;
use webtransport_core::{LogEvent, Refusal, RequestInfo, SessionRequest};

/// Requests that wait for the application, next to those it holds; more wait
/// in their handshake.
const REQUESTS: usize = 64;

fn missed(failure: MirrorFailure) -> WebTransportError {
    let reason = String::new();
    match failure {
        MirrorFailure::SessionClosed => WebTransportError::SessionClosed { reason },
        MirrorFailure::QueueFull => WebTransportError::QueueFull { reason },
        MirrorFailure::WouldBlock => WebTransportError::WouldBlock,
        MirrorFailure::TooManyTargets => WebTransportError::LimitExceeded { reason },
    }
}

/// Closes when nothing refers to it any more.
#[derive(uniffi::Object)]
pub struct Server {
    core: Arc<Core>,
    engine: EngineRef,
    ops: Arc<OpsRuntime>,
    port: u16,
    requests: Arc<tokio::sync::Mutex<mpsc::Receiver<SessionRequest>>>,
    returned: Arc<Returned<Arc<Request>>>,
}

impl Server {
    pub(crate) fn start(
        engine: EngineRef,
        ops: Arc<OpsRuntime>,
        config: ServerConfig,
        log: Option<mpsc::Sender<LogEvent>>,
    ) -> Result<Arc<Self>> {
        let (sender, requests) = mpsc::channel(REQUESTS);
        let events = ServerEvents {
            sessions: None,
            requests: Some(sender),
            log,
        };
        let (core, port) = Core::start(&engine, config, events)?;
        Ok(Arc::new(Self {
            core,
            engine,
            ops,
            port,
            requests: Arc::new(tokio::sync::Mutex::new(requests)),
            returned: Arc::default(),
        }))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Begins at the call and goes on without its future.
        drop(self.core.close());
    }
}

#[uniffi::export]
impl Server {
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Waits for a client's request for a session. The end once the server is
    /// closed. Requests nobody takes are refused when their handshake
    /// deadline passes.
    pub fn accept(&self) -> Arc<Operation> {
        let requests = Arc::clone(&self.requests);
        let (engine, ops) = (Arc::clone(&self.engine), Arc::clone(&self.ops));
        let (returned, back) = (Arc::clone(&self.returned), Arc::clone(&self.returned));
        let work = async move {
            let next = async {
                let request = requests.lock().await.recv().await?;
                Some(Request::new(engine, ops, request))
            };
            Ok(Gift::Request(returned.or(next).await))
        };
        Operation::returning(self.ops.handle(), work, move |gift| {
            if let Gift::Request(Some(request)) = gift {
                back.give(request);
            }
        })
    }

    /// Changes the certificates of the handshakes that follow.
    pub fn update_tls(&self, change: TlsChange) -> Result<()> {
        Ok(self.core.update_tls(change.into_core()?)?)
    }

    /// Sends one datagram to many sessions of this server without waiting for
    /// any of them. Gives the errors of those it did not reach, by their place
    /// in `sessions`.
    pub fn mirror_datagram(
        &self,
        sessions: Vec<Arc<Session>>,
        data: &[u8],
    ) -> Result<HashMap<u32, WebTransportError>> {
        if sessions.len() > DATAGRAM_MIRROR_MAX as usize {
            return Err(WebTransportError::invalid("more than 10000 sessions"));
        }
        let ids: Vec<&str> = sessions.iter().map(|session| session.core.id()).collect();
        let outcome = self.core.mirror_datagram(&ids, data);
        let failures = outcome.failures().map(|(place, failure)| {
            let place = place.try_into().unwrap_or(u32::MAX);
            (place, missed(failure))
        });
        Ok(failures.collect())
    }

    pub fn stats(&self) -> Result<ServerStats> {
        Ok(self.core.metrics_snapshot()?.into())
    }

    /// The server's metrics as Prometheus text. Each name starts with
    /// `prefix`.
    pub fn prometheus(&self, prefix: &str, labels: HashMap<String, String>) -> Result<String> {
        let mut labels: Vec<_> = labels.into_iter().collect();
        labels.sort_unstable();
        Ok(prometheus_text(
            &self.core.metrics_snapshot()?,
            prefix,
            &labels,
        ))
    }

    /// Stops listening, closes every session with code 3993 and waits for
    /// them. Every call waits for the same close.
    pub fn close(&self) -> Arc<Operation> {
        let closing = self.core.close();
        Operation::new(self.ops.handle(), async move {
            Ok(closing.await.map(|()| Gift::Nothing)?)
        })
    }
}

/// What a client asked for.
#[derive(Debug, Clone, uniffi::Record)]
pub struct RequestDetails {
    pub path: String,
    pub authority: String,
    /// The page's origin, if the client sent one.
    pub origin: Option<String>,
    pub headers: Vec<Header>,
    pub peer_ip: String,
    pub peer_port: u16,
    /// It came as 0-RTT data that may be a replay.
    pub early_data: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Header {
    pub name: String,
    pub value: String,
}

impl From<&RequestInfo> for RequestDetails {
    fn from(from: &RequestInfo) -> Self {
        let header = |(name, value): &(String, String)| Header {
            name: name.clone(),
            value: value.clone(),
        };
        Self {
            path: from.path.clone(),
            authority: from.authority.clone(),
            origin: from.origin.clone(),
            headers: from.headers.iter().map(header).collect(),
            peer_ip: from.peer.ip().to_string(),
            peer_port: from.peer.port(),
            early_data: from.early_data,
        }
    }
}

/// How a request is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Rejection {
    /// HTTP 403.
    Forbidden,
    /// HTTP 404.
    NotFound,
    /// HTTP 429.
    TooManyRequests,
}

/// A request that is not decided yet. It holds a handshake slot, and is
/// refused with 403 when nothing refers to it any more.
#[derive(uniffi::Object)]
pub struct Request {
    engine: EngineRef,
    ops: Arc<OpsRuntime>,
    details: RequestDetails,
    request: Mutex<Option<SessionRequest>>,
}

impl Request {
    fn new(engine: EngineRef, ops: Arc<OpsRuntime>, request: SessionRequest) -> Arc<Self> {
        Arc::new(Self {
            engine,
            ops,
            details: request.info().into(),
            request: Mutex::new(Some(request)),
        })
    }

    fn take(&self) -> Result<SessionRequest> {
        let decided = || WebTransportError::invalid("the request is already decided");
        self.request.lock().take().ok_or_else(decided)
    }
}

#[uniffi::export]
impl Request {
    pub fn details(&self) -> RequestDetails {
        self.details.clone()
    }

    /// Accepts the request, as soon as this returns, and gives a session.
    pub fn accept(&self) -> Result<Arc<Operation>> {
        let accepting = CoreSession::accept(&self.engine, self.take()?);
        let ops = Arc::clone(&self.ops);
        Ok(Operation::new(self.ops.handle(), async move {
            Ok(Gift::Session(Session::new(accepting.await?, ops)))
        }))
    }

    pub fn reject(&self, rejection: Rejection) -> Result<()> {
        self.take()?.reject(match rejection {
            Rejection::Forbidden => Refusal::Forbidden,
            Rejection::NotFound => Refusal::NotFound,
            Rejection::TooManyRequests => Refusal::TooManyRequests,
        });
        Ok(())
    }
}

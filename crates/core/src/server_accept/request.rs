//! A CONNECT the application decides on, before there is a session.

use super::handshake::AcceptCtx;
use crate::close_info::SessionAccepted;
use crate::error::{WtCode, WtError, WtResult};
use crate::server::HandshakeDeadline;
use std::net::SocketAddr;
use tokio::sync::oneshot;

/// What the peer asked for. Everything but `peer` is text the peer chose.
#[derive(Clone, Debug)]
pub struct RequestInfo {
    pub authority: String,
    pub path: String,
    pub origin: Option<String>,
    /// The other header fields by name, without the `:` pseudo-headers.
    pub headers: Vec<(String, String)>,
    pub peer: SocketAddr,
    /// It came as 0-RTT data the handshake has not confirmed yet, so it may be
    /// a replay. Only a server that surfaces early sessions sees one.
    pub early_data: bool,
}

/// The status a refused CONNECT is answered with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// 403
    Forbidden,
    /// 404
    NotFound,
    /// 429
    TooManyRequests,
}

pub(super) type Answer = oneshot::Sender<WtResult<SessionAccepted>>;

#[derive(Debug)]
enum Decision {
    Accept(Answer),
    Reject(Refusal),
}

/// One undecided CONNECT, past the rate limits and session caps. It holds its
/// `maxHandshakesInFlight` slot until it is decided, and its connection is
/// dropped when `handshakeTimeoutMs` runs out first. Dropping it refuses it
/// with 403.
#[derive(Debug)]
pub struct SessionRequest {
    info: RequestInfo,
    decision: oneshot::Sender<Decision>,
}

impl SessionRequest {
    pub fn info(&self) -> &RequestInfo {
        &self.info
    }

    /// Accepts it; decided as soon as this returns. The future only waits for
    /// the outcome: the session, or why there is none (its peer left, its time
    /// ran out, or its server closed). Dropping the future changes nothing.
    pub fn accept(
        self,
    ) -> impl Future<Output = WtResult<SessionAccepted>> + Send + 'static + use<> {
        let (answer, outcome) = oneshot::channel();
        // Failing drops `answer`, which the future reports.
        let _ = self.decision.send(Decision::Accept(answer));
        async move {
            outcome.await.unwrap_or_else(|_| {
                Err(WtError::new(
                    WtCode::ESessionClosed,
                    "the request ended before it was accepted".to_owned(),
                ))
            })
        }
    }

    pub fn reject(self, refusal: Refusal) {
        let _ = self.decision.send(Decision::Reject(refusal));
    }
}

pub(super) enum Verdict {
    Accept(Answer),
    Reject(Refusal),
    TimedOut,
    ServerClosing,
}

/// Hands the request to the application and waits for its decision.
pub(super) async fn decide(
    requests: &tokio::sync::mpsc::Sender<SessionRequest>,
    request: &wtransport::endpoint::SessionRequest,
    handshake: &HandshakeDeadline,
    ctx: &AcceptCtx,
) -> Verdict {
    let mut shutdown = ctx.shutdown.clone();
    let decided = handshake.bound(async {
        if request.is_0rtt() && !ctx.early_data.surfaces_early_session() {
            request.handshake_confirmed().await;
        }
        let (decision, decided) = oneshot::channel();
        let info = describe(request, ctx.early_data.surfaces_early_session());
        let _ = requests.send(SessionRequest { info, decision }).await;
        decided
            .await
            .unwrap_or(Decision::Reject(Refusal::Forbidden))
    });
    tokio::select! {
        biased;
        _ = shutdown.changed() => Verdict::ServerClosing,
        decision = decided => match decision {
            Ok(Decision::Accept(answer)) => Verdict::Accept(answer),
            Ok(Decision::Reject(refusal)) => Verdict::Reject(refusal),
            Err(crate::server::HandshakeTimedOut) => Verdict::TimedOut,
        },
    }
}

fn describe(request: &wtransport::endpoint::SessionRequest, early: bool) -> RequestInfo {
    let mut headers: Vec<_> = request
        .headers()
        .iter()
        .filter(|(name, _)| !name.starts_with(':'))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    headers.sort_unstable();
    RequestInfo {
        authority: request.authority().to_owned(),
        path: request.path().to_owned(),
        origin: request.origin().map(str::to_owned),
        headers,
        peer: request.remote_address(),
        early_data: early && request.is_0rtt(),
    }
}

pub(super) async fn refuse(request: wtransport::endpoint::SessionRequest, refusal: Refusal) {
    match refusal {
        Refusal::Forbidden => request.forbidden().await,
        Refusal::NotFound => request.not_found().await,
        Refusal::TooManyRequests => request.too_many_requests().await,
    }
}

#[cfg(test)]
#[path = "request_tests.rs"]
mod tests;

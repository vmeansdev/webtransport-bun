//! A session of a client or of a server.

use crate::datagram::Datagrams;
use crate::engine::OpsRuntime;
use crate::operation::{Gift, Operation};
use crate::returned::Returned;
use crate::stream::Stream;
use std::sync::Arc;
use tokio::runtime::Handle;
use webtransport_core::session_handle::Session as Core;
use webtransport_core::session_registry::ZeroRtt;

/// How a session was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ZeroRttState {
    /// By an ordinary handshake.
    Off,
    /// The handshake is not confirmed: what arrives may be a replay.
    Early,
    /// By 0-RTT, and the handshake is confirmed.
    Confirmed,
    /// The client offered 0-RTT and the server did not take it.
    Refused,
}

/// What a session closed with. No code for a connection that was lost.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Closed {
    pub code: Option<u32>,
    pub reason: String,
}

/// Closes with code 0 when nothing refers to it any more.
#[derive(uniffi::Object)]
pub struct Session {
    pub(crate) core: Core,
    ops: Arc<OpsRuntime>,
    pub(crate) datagrams: Arc<Returned<Datagrams>>,
    pub(crate) bidi: Arc<Returned<Arc<Stream>>>,
    pub(crate) uni: Arc<Returned<Arc<Stream>>>,
}

impl Session {
    pub(crate) fn new(core: Core, ops: Arc<OpsRuntime>) -> Arc<Self> {
        Arc::new(Self {
            core,
            ops,
            datagrams: Arc::default(),
            bidi: Arc::default(),
            uni: Arc::default(),
        })
    }

    pub(crate) fn runtime(&self) -> &Handle {
        self.ops.handle()
    }

    pub(crate) fn ops(&self) -> &Arc<OpsRuntime> {
        &self.ops
    }
}

#[uniffi::export]
impl Session {
    /// The id log records name the session by.
    pub fn id(&self) -> String {
        self.core.id().to_owned()
    }

    pub fn peer_ip(&self) -> String {
        self.core.peer().0.to_owned()
    }

    pub fn peer_port(&self) -> u32 {
        self.core.peer().1
    }

    pub fn zero_rtt(&self) -> ZeroRttState {
        match self.core.zero_rtt() {
            ZeroRtt::Off => ZeroRttState::Off,
            ZeroRtt::Early => ZeroRttState::Early,
            ZeroRtt::Confirmed => ZeroRttState::Confirmed,
            ZeroRtt::Refused => ZeroRttState::Refused,
        }
    }

    /// The largest datagram that can be sent now; 0 once it is closed.
    pub fn max_datagram_size(&self) -> u32 {
        self.core.max_datagram_size().try_into().unwrap_or(u32::MAX)
    }

    pub fn is_closed(&self) -> bool {
        self.core.is_closed()
    }

    /// Ends the session, telling the peer why. Only the first close counts.
    pub fn close(&self, code: u32, reason: &str) -> crate::error::Result<()> {
        if reason.len() > 1024 {
            return Err(crate::error::WebTransportError::invalid(
                "a close reason has up to 1024 bytes",
            ));
        }
        let _entered = self.runtime().enter();
        self.core.close(code, reason);
        Ok(())
    }

    /// Waits for the session to close, whoever closes it.
    pub fn closed(&self) -> Arc<Operation> {
        let closed = self.core.closed();
        Operation::new(self.runtime(), async move {
            let with = closed.await;
            Ok(Gift::Closed(Closed {
                code: with.code,
                reason: with.reason.unwrap_or_default(),
            }))
        })
    }

    /// Tells the peer the session goes away soon; it stays usable.
    pub fn drain(&self) {
        let _entered = self.runtime().enter();
        self.core.drain();
    }

    /// Waits for the peer to say so, or for the end of the session.
    pub fn draining(&self) -> Arc<Operation> {
        let draining = self.core.draining();
        Operation::new(self.runtime(), async move {
            draining.await;
            Ok(Gift::Nothing)
        })
    }

    /// Tells the client to open no more sessions on this connection. Does
    /// nothing, and returns false, on a client.
    pub fn go_away(&self) -> bool {
        let _entered = self.runtime().enter();
        self.core.go_away()
    }
}

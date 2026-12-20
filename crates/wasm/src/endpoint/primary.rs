//! The primary WebTransport session of a connection: who opened its CONNECT
//! stream and where it is in its lifecycle.

use super::*;

/// Who opened a primary CONNECT stream: this endpoint (client) or the peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConnectOrigin {
    SelfOpened,
    PeerOpened,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PrimaryConnect {
    pub(super) stream: StreamId,
    pub(super) origin: ConnectOrigin,
}

/// The primary WebTransport session of a connection. Its CONNECT stream id is
/// the session id for datagrams and streams.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Primary {
    /// No CONNECT stream yet.
    #[default]
    Unopened,
    /// Client CONNECT sent, awaiting its 2xx.
    Pending(PrimaryConnect),
    Live(PrimaryConnect),
    /// Closed, refused or torn down, so Closed is emitted exactly once for the
    /// connection teardown path. `established` records whether the handshake
    /// had produced a session first: a connection that never carried one is
    /// on the handshake deadline, one that did is on the idle grace period.
    Closed {
        connect: Option<PrimaryConnect>,
        established: bool,
    },
}

impl Primary {
    pub(super) fn connect(self) -> Option<PrimaryConnect> {
        match self {
            Self::Unopened => None,
            Self::Pending(connect) | Self::Live(connect) => Some(connect),
            Self::Closed { connect, .. } => connect,
        }
    }

    pub(super) fn stream(self) -> Option<StreamId> {
        self.connect().map(|connect| connect.stream)
    }

    pub(super) fn is_self_opened(self) -> bool {
        self.connect()
            .is_some_and(|connect| connect.origin == ConnectOrigin::SelfOpened)
    }

    /// The live primary's stream, if any.
    pub(super) fn live_stream(self) -> Option<StreamId> {
        match self {
            Self::Live(connect) => Some(connect.stream),
            Self::Unopened | Self::Pending(_) | Self::Closed { .. } => None,
        }
    }

    /// A session has been established on this connection at some point.
    pub(super) fn established(self) -> bool {
        match self {
            Self::Live(_) => true,
            Self::Closed { established, .. } => established,
            Self::Unopened | Self::Pending(_) => false,
        }
    }

    pub(super) fn is_closed(self) -> bool {
        matches!(self, Self::Closed { .. })
    }

    /// Still on the way to its first session: nothing established or closed.
    pub(super) fn awaiting_establish(self) -> bool {
        matches!(self, Self::Unopened | Self::Pending(_))
    }

    /// Record the client's own CONNECT stream.
    pub(super) fn open(&mut self, stream: StreamId) {
        let connect = PrimaryConnect {
            stream,
            origin: ConnectOrigin::SelfOpened,
        };
        *self = match *self {
            Self::Unopened | Self::Pending(_) => Self::Pending(connect),
            Self::Live(_) => Self::Live(connect),
            Self::Closed { established, .. } => Self::Closed {
                connect: Some(connect),
                established,
            },
        };
    }

    /// The client's CONNECT got its 2xx.
    pub(super) fn establish(&mut self) {
        *self = match *self {
            Self::Pending(connect) => Self::Live(connect),
            Self::Closed { connect, .. } => Self::Closed {
                connect,
                established: true,
            },
            other @ (Self::Unopened | Self::Live(_)) => other,
        };
    }

    /// A peer's CONNECT accepted as the primary session.
    pub(super) fn accept(&mut self, stream: StreamId) {
        *self = Self::Live(PrimaryConnect {
            stream,
            origin: ConnectOrigin::PeerOpened,
        });
    }

    pub(super) fn close(&mut self) {
        *self = match *self {
            Self::Unopened => Self::Closed {
                connect: None,
                established: false,
            },
            Self::Pending(connect) => Self::Closed {
                connect: Some(connect),
                established: false,
            },
            Self::Live(connect) => Self::Closed {
                connect: Some(connect),
                established: true,
            },
            closed @ Self::Closed { .. } => closed,
        };
    }
}

#[cfg(test)]
impl Primary {
    /// A live primary whose CONNECT the peer opened.
    pub(super) fn live_accepted(stream: StreamId) -> Self {
        Self::Live(PrimaryConnect {
            stream,
            origin: ConnectOrigin::PeerOpened,
        })
    }

    /// A live primary on a CONNECT this endpoint opened.
    pub(super) fn live_opened(stream: StreamId) -> Self {
        Self::Live(PrimaryConnect {
            stream,
            origin: ConnectOrigin::SelfOpened,
        })
    }

    /// A client CONNECT of our own still awaiting its 2xx.
    pub(super) fn pending_opened(stream: StreamId) -> Self {
        Self::Pending(PrimaryConnect {
            stream,
            origin: ConnectOrigin::SelfOpened,
        })
    }
}

#[cfg(test)]
#[path = "primary_tests.rs"]
mod tests;

//! A peer-accepted stream and the role its first bytes gave it.

use super::*;

/// A peer-accepted stream being classified and read.
pub(super) struct InStream {
    /// First varint on the stream: H3 stream/frame type. None until decoded.
    pub(super) kind: Option<u64>,
    pub(super) is_bidi: bool,
    /// What the stream carries, once its kind and header say so.
    pub(super) role: InRole,
    pub(super) buf: FrameBuf,
}

/// The per-role state of a peer stream. A request stream and a WebTransport
/// stream are told apart by their kind, so neither carries the other's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InRole {
    /// Nothing role-specific seen yet: an untyped stream, a WebTransport
    /// stream whose session id is still unread, or a control/QPACK stream.
    Unrouted,
    /// A server request/CONNECT stream.
    Request {
        /// Passed admission (cap and rate limit).
        admitted: bool,
        /// Its HEADERS were decoded, including declined requests.
        headers_seen: bool,
    },
    /// A WebTransport stream: its session id, and its handle once registered.
    Wt { session: u64, handle: Option<u32> },
}

impl InStream {
    pub(super) fn new(kind: Option<u64>, is_bidi: bool, buf: FrameBuf) -> Self {
        Self {
            kind,
            is_bidi,
            role: InRole::Unrouted,
            buf,
        }
    }

    pub(super) fn stream_kind(&self) -> StreamKind {
        StreamKind::from_bidi(self.is_bidi)
    }

    /// The WebTransport session id, once read.
    pub(super) fn wt_session_id(&self) -> Option<u64> {
        match self.role {
            InRole::Wt { session, .. } => Some(session),
            _ => None,
        }
    }

    /// The WebTransport stream handle, once registered.
    pub(super) fn handle(&self) -> Option<u32> {
        match self.role {
            InRole::Wt { handle, .. } => handle,
            _ => None,
        }
    }

    pub(super) fn connect_admitted(&self) -> bool {
        matches!(self.role, InRole::Request { admitted: true, .. })
    }

    pub(super) fn request_headers_seen(&self) -> bool {
        matches!(
            self.role,
            InRole::Request {
                headers_seen: true,
                ..
            }
        )
    }

    pub(super) fn set_wt_session(&mut self, session: u64) {
        debug_assert_eq!(self.role, InRole::Unrouted, "a stream routed twice");
        self.role = InRole::Wt {
            session,
            handle: None,
        };
    }

    pub(super) fn set_handle(&mut self, handle: u32) {
        if let InRole::Wt { handle: slot, .. } = &mut self.role {
            *slot = Some(handle);
        } else {
            debug_assert!(false, "a handle for a stream with no session");
        }
    }

    pub(super) fn admit_connect(&mut self) {
        let headers_seen = self.request_headers_seen();
        self.set_request(true, headers_seen);
    }

    pub(super) fn note_request_headers(&mut self) {
        let admitted = self.connect_admitted();
        self.set_request(admitted, true);
    }

    fn set_request(&mut self, admitted: bool, headers_seen: bool) {
        debug_assert!(
            !matches!(self.role, InRole::Wt { .. }),
            "a WebTransport stream as a request"
        );
        self.role = InRole::Request {
            admitted,
            headers_seen,
        };
    }
}

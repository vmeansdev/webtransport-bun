//! Events surfaced from the bridge to JS, plus a compact wire form for poll_event.
//!
//! Wire version 4 (see `PRODUCTION_BUILD.json` `eventWireVersion`): session_id on
//! session-scoped events, `SessionClosed` tag 9 carrying the peer's close reason,
//! `SessionDraining` tag 10, and `StreamFinished` tag 11. Hosts should treat a
//! mismatch as a build/packaging error (no runtime negotiation this round).
use crate::varint;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WtEvent {
    /// A QUIC connection completed its TLS handshake.
    Connected { conn: u32 },
    /// A WebTransport session is established (CONNECT 200 exchanged).
    SessionEstablished { conn: u32, session_id: u64 },
    /// A WebTransport datagram arrived for the session.
    Datagram {
        conn: u32,
        session_id: u64,
        data: Vec<u8>,
    },
    /// The QUIC connection closed (primary CONNECT teardown path).
    ConnectionClosed {
        conn: u32,
        code: u32,
        /// The local engine's explanation of why it closed the connection
        /// (an `E_*` diagnostic); empty for a peer-initiated or clean close.
        detail: String,
    },
    /// A peer opened a WebTransport stream.
    StreamOpened {
        conn: u32,
        session_id: u64,
        stream: u32,
        bidi: bool,
    },
    /// Data (and/or FIN) arrived on a WebTransport stream.
    StreamData {
        conn: u32,
        stream: u32,
        fin: bool,
        data: Vec<u8>,
    },
    /// A WebTransport stream was reset by the peer.
    StreamReset { conn: u32, stream: u32, code: u32 },
    /// The peer sent STOP_SENDING for our send half of a stream: further
    /// writes will fail. The recv half (if any) is unaffected.
    StreamStopped { conn: u32, stream: u32, code: u32 },
    /// The peer acknowledged every byte and the FIN of our send half: the
    /// stream's `finish` is complete. Not raised for a send half that was
    /// reset or stopped first, nor for one whose session ended first.
    StreamFinished { conn: u32, stream: u32 },
    /// A WebTransport session closed; the QUIC connection stays up. `reason` is
    /// the peer's `WT_CLOSE_SESSION` reason (empty when it sent none, or when
    /// the session ended without a capsule). `detail` is the local engine's
    /// explanation when it ended the session itself (an `E_*` diagnostic);
    /// empty when the peer closed it or the local app did.
    SessionClosed {
        conn: u32,
        session_id: u64,
        code: u32,
        reason: String,
        detail: String,
    },
    /// The peer sent `WT_DRAIN_SESSION`: it intends to close this session soon,
    /// so no new streams or datagrams should be started. Existing transfers
    /// continue until the session actually closes.
    SessionDraining { conn: u32, session_id: u64 },
}

pub mod tag {
    pub const CONNECTED: u8 = 1;
    pub const SESSION_ESTABLISHED: u8 = 2;
    pub const DATAGRAM: u8 = 3;
    /// Connection-scoped close (formerly `CLOSED`).
    pub const CLOSED: u8 = 4;
    pub const STREAM_OPENED: u8 = 5;
    pub const STREAM_DATA: u8 = 6;
    pub const STREAM_RESET: u8 = 7;
    pub const STREAM_STOPPED: u8 = 8;
    pub const SESSION_CLOSED: u8 = 9;
    pub const SESSION_DRAINING: u8 = 10;
    pub const STREAM_FINISHED: u8 = 11;
}

fn varint_width(value: u64) -> usize {
    if value < 0x40 {
        1
    } else if value < 0x4000 {
        2
    } else if value < 0x4000_0000 {
        4
    } else {
        8
    }
}

fn encoded_capacity_hint(event: &WtEvent, host_token: Option<u32>) -> usize {
    let mut capacity = 1usize.saturating_add(varint_width(event.conn() as u64));
    let mut add = |additional: usize| {
        capacity = capacity.saturating_add(additional);
    };

    match event {
        WtEvent::Connected { .. } => {}
        WtEvent::SessionEstablished { session_id, .. } => add(varint_width(*session_id)),
        WtEvent::Datagram {
            session_id, data, ..
        } => {
            add(varint_width(*session_id));
            add(varint_width(data.len() as u64));
            add(data.len());
            add(varint_width(host_token.unwrap_or(0) as u64));
        }
        WtEvent::ConnectionClosed { code, detail, .. } => {
            add(varint_width(*code as u64));
            add(varint_width(detail.len() as u64));
            add(detail.len());
        }
        WtEvent::StreamOpened {
            session_id, stream, ..
        } => {
            add(varint_width(*session_id));
            add(varint_width(*stream as u64));
            add(1); // bidi flag
        }
        WtEvent::StreamData { stream, data, .. } => {
            add(varint_width(*stream as u64));
            add(1); // FIN flag
            add(varint_width(data.len() as u64));
            add(data.len());
            add(varint_width(host_token.unwrap_or(0) as u64));
        }
        WtEvent::StreamReset { stream, code, .. } | WtEvent::StreamStopped { stream, code, .. } => {
            add(varint_width(*stream as u64));
            add(varint_width(*code as u64));
        }
        WtEvent::SessionClosed {
            session_id,
            code,
            reason,
            detail,
            ..
        } => {
            add(varint_width(*session_id));
            add(varint_width(*code as u64));
            add(varint_width(reason.len() as u64));
            add(reason.len());
            add(varint_width(detail.len() as u64));
            add(detail.len());
        }
        WtEvent::SessionDraining { session_id, .. } => add(varint_width(*session_id)),
        WtEvent::StreamFinished { stream, .. } => add(varint_width(*stream as u64)),
    }
    capacity
}

impl WtEvent {
    /// Connection id this event belongs to.
    pub fn conn(&self) -> u32 {
        match self {
            WtEvent::Connected { conn }
            | WtEvent::SessionEstablished { conn, .. }
            | WtEvent::Datagram { conn, .. }
            | WtEvent::ConnectionClosed { conn, .. }
            | WtEvent::StreamOpened { conn, .. }
            | WtEvent::StreamData { conn, .. }
            | WtEvent::StreamReset { conn, .. }
            | WtEvent::StreamStopped { conn, .. }
            | WtEvent::StreamFinished { conn, .. }
            | WtEvent::SessionClosed { conn, .. }
            | WtEvent::SessionDraining { conn, .. } => *conn,
        }
    }

    /// A session or connection close. The engine queues one past the event
    /// item cap: dropping it would leave JS waiting on a `closed` that never
    /// settles. Closes need no cap of their own: they are emitted as sessions
    /// and connections end, and the limits bound how many exist.
    pub(crate) fn is_close(&self) -> bool {
        matches!(
            self,
            WtEvent::SessionClosed { .. } | WtEvent::ConnectionClosed { .. }
        )
    }

    /// Serialize as: tag(1) || conn varint || [event-specific fields].
    pub fn encode(&self) -> Vec<u8> {
        self.encode_with_host_token(None)
    }

    /// Payload-bearing events can append a host-reservation token so JS can
    /// release Rust-side queue ownership exactly once after delivery.
    pub fn encode_with_host_token(&self, host_token: Option<u32>) -> Vec<u8> {
        let mut out = Vec::with_capacity(encoded_capacity_hint(self, host_token));
        match self {
            WtEvent::Connected { conn } => {
                out.push(tag::CONNECTED);
                varint::encode(*conn as u64, &mut out);
            }
            WtEvent::SessionEstablished { conn, session_id } => {
                out.push(tag::SESSION_ESTABLISHED);
                varint::encode(*conn as u64, &mut out);
                varint::encode(*session_id, &mut out);
            }
            WtEvent::Datagram {
                conn,
                session_id,
                data,
            } => {
                out.push(tag::DATAGRAM);
                varint::encode(*conn as u64, &mut out);
                varint::encode(*session_id, &mut out);
                varint::encode(data.len() as u64, &mut out);
                out.extend_from_slice(data);
                varint::encode(host_token.unwrap_or(0) as u64, &mut out);
            }
            WtEvent::ConnectionClosed { conn, code, detail } => {
                out.push(tag::CLOSED);
                varint::encode(*conn as u64, &mut out);
                varint::encode(*code as u64, &mut out);
                varint::encode(detail.len() as u64, &mut out);
                out.extend_from_slice(detail.as_bytes());
            }
            WtEvent::StreamOpened {
                conn,
                session_id,
                stream,
                bidi,
            } => {
                out.push(tag::STREAM_OPENED);
                varint::encode(*conn as u64, &mut out);
                varint::encode(*session_id, &mut out);
                varint::encode(*stream as u64, &mut out);
                out.push(if *bidi { 1 } else { 0 });
            }
            WtEvent::StreamData {
                conn,
                stream,
                fin,
                data,
            } => {
                out.push(tag::STREAM_DATA);
                varint::encode(*conn as u64, &mut out);
                varint::encode(*stream as u64, &mut out);
                out.push(if *fin { 1 } else { 0 });
                varint::encode(data.len() as u64, &mut out);
                out.extend_from_slice(data);
                varint::encode(host_token.unwrap_or(0) as u64, &mut out);
            }
            WtEvent::StreamReset { conn, stream, code } => {
                out.push(tag::STREAM_RESET);
                varint::encode(*conn as u64, &mut out);
                varint::encode(*stream as u64, &mut out);
                varint::encode(*code as u64, &mut out);
            }
            WtEvent::StreamStopped { conn, stream, code } => {
                out.push(tag::STREAM_STOPPED);
                varint::encode(*conn as u64, &mut out);
                varint::encode(*stream as u64, &mut out);
                varint::encode(*code as u64, &mut out);
            }
            WtEvent::SessionClosed {
                conn,
                session_id,
                code,
                reason,
                detail,
            } => {
                out.push(tag::SESSION_CLOSED);
                varint::encode(*conn as u64, &mut out);
                varint::encode(*session_id, &mut out);
                varint::encode(*code as u64, &mut out);
                varint::encode(reason.len() as u64, &mut out);
                out.extend_from_slice(reason.as_bytes());
                varint::encode(detail.len() as u64, &mut out);
                out.extend_from_slice(detail.as_bytes());
            }
            WtEvent::SessionDraining { conn, session_id } => {
                out.push(tag::SESSION_DRAINING);
                varint::encode(*conn as u64, &mut out);
                varint::encode(*session_id, &mut out);
            }
            WtEvent::StreamFinished { conn, stream } => {
                out.push(tag::STREAM_FINISHED);
                varint::encode(*conn as u64, &mut out);
                varint::encode(*stream as u64, &mut out);
            }
        }
        out
    }
}

#[cfg(test)]
#[path = "event_tests.rs"]
mod tests;

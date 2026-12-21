//! Peer stream, connection-error, CONNECT status, and frame-header classifiers.

use super::*;

pub(super) fn clear_qpack_header_blocked(
    sessions: &mut HashMap<ConnectionHandle, Session>,
    h: ConnectionHandle,
    stream_id: StreamId,
) {
    if let Some(s) = sessions.get_mut(&h) {
        s.qpack_blocked_streams.remove(&stream_id);
    }
}

/// Whether a quinn read chunk carried application bytes.
pub(super) fn chunk_carries_payload(byte_len: usize) -> bool {
    byte_len != 0
}

/// How many pending host events a read of this classified stream may enqueue.
pub(super) fn required_slots_for_in_stream(
    kind: Option<u64>,
    is_bidi: bool,
    has_handle: bool,
) -> usize {
    match kind {
        Some(h3::stream_type::CONTROL)
        | Some(h3::stream_type::QPACK_ENCODER)
        | Some(h3::stream_type::QPACK_DECODER) => 0,
        Some(h3::frame::HEADERS) if is_bidi => 0,
        Some(h3::stream_type::WT_UNI) | Some(h3::frame::WT_BIDI) if has_handle => 1,
        Some(h3::stream_type::WT_UNI) | Some(h3::frame::WT_BIDI) => 2,
        Some(_) => 0,
        None => 2,
    }
}

/// Close code reported for a QUIC idle timeout, with the bare reason
/// `E_SESSION_IDLE_TIMEOUT`: the same pair the native engine reports.
pub(super) const IDLE_TIMEOUT_CLOSE_CODE: u32 = 3990;

/// Close code for a session refused over `maxSessions`, with reason
/// `E_LIMIT_EXCEEDED`: the pair the native server sends.
pub(super) const LIMIT_EXCEEDED_CLOSE_CODE: u32 = 3992;

/// What a lost connection reports: an optional last error, the close code,
/// and the close reason its sessions see.
pub(super) type ConnectionLost = (Option<String>, u32, String);

/// Map a quinn connection-loss reason to what the Closed event reports. The
/// reason is the peer's own for an application close, as on native, and the
/// error otherwise. `None` means the Closed event was already emitted by a
/// local close.
pub(super) fn connection_lost_signal(
    reason: &quinn_proto::ConnectionError,
) -> Option<ConnectionLost> {
    let with_detail = |(error, code): (Option<String>, u32)| {
        let detail = error.clone().unwrap_or_default();
        (error, code, detail)
    };
    match reason {
        quinn_proto::ConnectionError::LocallyClosed => None,
        quinn_proto::ConnectionError::ApplicationClosed(app) => {
            let code = u64::from(app.error_code).try_into().unwrap_or(u32::MAX);
            if code == LIMIT_EXCEEDED_CLOSE_CODE {
                return Some(with_detail((
                    Some(format!(
                        "E_LIMIT_EXCEEDED: server refused the session (code {code})"
                    )),
                    code,
                )));
            }
            Some((
                None,
                code,
                String::from_utf8_lossy(&app.reason).into_owned(),
            ))
        }
        // A server at an admission cap (native: maxHandshakesInFlight; wasm:
        // handshake rate or maxHandshakesInFlight) refuses the connection.
        // Covered end-to-end only, like the TLS arm below.
        quinn_proto::ConnectionError::ConnectionClosed(close)
            if close.error_code == quinn_proto::TransportErrorCode::CONNECTION_REFUSED =>
        {
            Some(with_detail((
                Some(
                    "E_LIMIT_EXCEEDED: server refused the connection (admission limit; retry with backoff)"
                        .to_string(),
                ),
                0,
            )))
        }
        quinn_proto::ConnectionError::TimedOut => Some(with_detail((
            Some("E_SESSION_IDLE_TIMEOUT".to_string()),
            IDLE_TIMEOUT_CLOSE_CODE,
        ))),
        // A rejected certificate arrives as a QUIC CRYPTO_ERROR carrying the
        // TLS alert. Without this it is indistinguishable from any other
        // transport loss: close code 0 and no diagnostic, which is exactly how
        // a bad `caPem`/pin set fails.
        _ => Some(with_detail((tls_alert_error(reason), 0))),
    }
}

/// QUIC wraps a TLS alert as CRYPTO_ERROR, i.e. `0x100 + alert` (RFC 9001 §4.8).
pub(super) fn tls_alert_error(reason: &quinn_proto::ConnectionError) -> Option<String> {
    const CRYPTO_ERROR: std::ops::Range<u64> = 0x100..0x200;
    let code = match reason {
        quinn_proto::ConnectionError::TransportError(error) => u64::from(error.code),
        // Covered end-to-end only (the peer rejecting our cert): quinn's
        // `frame::ConnectionClose` is not publicly constructible, so this arm
        // cannot be reached from a unit test.
        quinn_proto::ConnectionError::ConnectionClosed(close) => u64::from(close.error_code),
        _ => return None,
    };
    if !CRYPTO_ERROR.contains(&code) {
        return None;
    }
    Some(format!(
        "E_TLS: handshake failed with TLS alert {}",
        code - CRYPTO_ERROR.start
    ))
}

/// Classify the first H3/WT stream-type varint for peer-accepted streams.
pub(super) fn classify_peer_stream_kind(kind: u64, is_bidi: bool) -> PeerStreamClass {
    match kind {
        h3::stream_type::CONTROL => PeerStreamClass::Control,
        h3::frame::HEADERS if is_bidi => PeerStreamClass::ServerConnect,
        h3::stream_type::QPACK_ENCODER => PeerStreamClass::QpackEncoder,
        h3::stream_type::QPACK_DECODER => PeerStreamClass::QpackDecoder,
        h3::stream_type::WT_UNI | h3::frame::WT_BIDI => PeerStreamClass::WebTransport,
        _ => PeerStreamClass::Ignore,
    }
}

/// Count server request streams that are admitted but not yet latched as WT sessions.
pub(super) fn count_unlatched_connect_streams(session: &Session) -> usize {
    session
        .in_streams
        .iter()
        .filter(|(id, st)| {
            st.connect_admitted()
                && st.is_bidi
                && st.kind == Some(h3::frame::HEADERS)
                && !session.is_wt_connect(**id)
        })
        .count()
}

pub(super) fn classify_connect_status(status: Option<u16>) -> ConnectStatusKind {
    match status {
        Some(200..=299) => ConnectStatusKind::Success,
        Some(100..=199) => ConnectStatusKind::Interim,
        _ => ConnectStatusKind::Failure,
    }
}

/// Why a CONNECT that was answered with a failure status failed. A 429 is a
/// server's handshake rate limit (native and wasm servers both send it), which
/// a native client reports as `E_RATE_LIMITED` too.
pub(super) fn connect_rejected_detail(status: Option<u16>) -> String {
    match status {
        Some(429) => {
            "E_RATE_LIMITED: server rejected WebTransport session request (status 429)".to_string()
        }
        Some(status) => {
            format!("E_SESSION_CLOSED: WebTransport CONNECT rejected with status {status}")
        }
        None => "E_SESSION_CLOSED: WebTransport CONNECT response had no valid status".to_string(),
    }
}

pub(super) fn headers_are_webtransport_connect(headers: &[h3::HeaderField]) -> bool {
    headers
        .iter()
        .any(|(k, v)| k == ":method" && v == "CONNECT")
        && headers
            .iter()
            .any(|(k, v)| k == ":protocol" && v == "webtransport")
}
/// Stream-half completion bits for `WtEndpoint::half_done`.
pub(super) const HALF_RECV: u8 = 1;
pub(super) const HALF_SEND: u8 = 2;
/// Set on a peer stream that was counted against its session's stream credit;
/// its credit is given back when both halves are done.
pub(super) const STREAM_COUNTED: u8 = 4;
/// Set on a send half the peer stopped with `WT_SESSION_GONE`: its session is
/// ending, so the half is kept until it does and a write reports that.
pub(super) const SEND_SESSION_GONE: u8 = 8;
/// Client keep-alive ping cadence — well under the idle timeout so a healthy
/// client session never idles out on its own timer.
pub(super) const KEEP_ALIVE_INTERVAL_MS: u64 = 3_000;

/// Maximum size of a single buffered H3 control/CONNECT/HEADERS frame. A peer
/// advertising a larger frame length is closed with H3_EXCESSIVE_LOAD rather
/// than allowed to force unbounded per-connection buffering (memory-exhaustion
/// DoS). Also keeps the `flen as usize` cast safe on wasm32 (32-bit usize): the
/// length is checked against this cap (well below u32::MAX) before the cast.
pub(super) const MAX_H3_FRAME_SIZE: u64 = 1 << 20; // 1 MiB
/// Bound non-application protocol parsing work per read batch.
pub(super) const PROTOCOL_READ_CHUNK: usize = 64 * 1024;
/// Starting capacity for a read batch's scratch buffer. Sized to absorb the
/// usual multi-chunk read without regrowing, while staying far below the read
/// limits so a large budget cannot turn into a large speculative allocation.
pub(super) const PROTOCOL_READ_BUF_CAP: usize = 4 * 1024;
pub(super) const DATA_READ_BUF_CAP: usize = 16 * 1024;
/// Prevent one busy connection from monopolizing a host pump.
pub(super) const MAX_READ_BATCHES_PER_PUMP: usize = 64;
/// Prevent one capacity change from waking every blocked connection at once.
pub(super) const MAX_WAITERS_WOKEN_PER_CAPACITY_CHANGE: usize = 64;
/// H3_FRAME_UNEXPECTED and H3_FRAME_ERROR (RFC 9114 §8.1).
pub(super) const H3_FRAME_UNEXPECTED: u32 = 0x0105;
pub(super) const H3_FRAME_ERROR: u32 = 0x0106;
/// H3_EXCESSIVE_LOAD (RFC 9114 §8.1).
pub(super) const H3_EXCESSIVE_LOAD: u32 = 0x0107;

/// H3_INTERNAL_ERROR (RFC 9114 §8.1): used when the endpoint itself can no
/// longer service a connection (e.g. host reservation token space exhausted)
/// and fails closed instead of silently dropping payloads.
pub(super) const H3_INTERNAL_ERROR: u32 = 0x0102;
/// H3_MESSAGE_ERROR (RFC 9114 §8.1): a malformed capsule on a CONNECT stream.
pub(super) const H3_MESSAGE_ERROR: u32 = 0x010e;
/// QPACK_DECOMPRESSION_FAILED (RFC 9204 §7.4).
pub(super) const QPACK_DECOMPRESSION_FAILED: u32 = 0x0200;
/// QPACK_ENCODER_STREAM_ERROR (RFC 9204 §7.4).
pub(super) const QPACK_ENCODER_STREAM_ERROR: u32 = 0x0201;
/// QPACK_DECODER_STREAM_ERROR (RFC 9204 §7.4).
pub(super) const QPACK_DECODER_STREAM_ERROR: u32 = 0x0202;
pub(super) const MAX_PENDING_EVENTS: usize = 65_536;

/// RFC 9114 §§4.1, 4.4 and 7.2. Unknown extensions remain skippable.
/// WT_STREAM is only valid as the opening signal of a new bidi stream
/// (draft-ietf-webtrans-http3 §4.3), never as a framed capsule.
#[derive(Clone, Copy)]
pub(super) enum ConnectPhase {
    Request,
    Response,
    Tunnel,
    Other,
}

impl ConnectPhase {
    pub(super) fn forbids(self, kind: u64) -> bool {
        match kind {
            h3::frame::DATA => matches!(self, Self::Request | Self::Response),
            h3::frame::HEADERS => matches!(self, Self::Tunnel),
            // PUSH_PROMISE is server-to-client only, outside a tunnel.
            0x05 => matches!(self, Self::Request | Self::Tunnel),
            // Reserved HTTP/2 types, control-only frames and WT_STREAM.
            0x02..=0x04 | 0x06..=0x09 | 0x0d | h3::frame::WT_BIDI => true,
            _ => false,
        }
    }
}

pub(super) fn decode_connect_header(buf: &[u8], phase: ConnectPhase) -> FrameHdr {
    let Some((ftype, n1)) = crate::varint::decode(buf) else {
        return FrameHdr::Incomplete;
    };
    if phase.forbids(ftype) {
        return FrameHdr::Unexpected;
    }
    let Some((flen, n2)) = crate::varint::decode(&buf[n1..]) else {
        return FrameHdr::Incomplete;
    };
    if flen > MAX_H3_FRAME_SIZE {
        return FrameHdr::TooLarge;
    }
    let header = n1 + n2;
    // Safe cast: flen <= MAX_H3_FRAME_SIZE, far below usize::MAX even on wasm32.
    let total = header + flen as usize;
    if buf.len() < total {
        return FrameHdr::Incomplete;
    }
    FrameHdr::Ready {
        header,
        total,
        ftype,
    }
}

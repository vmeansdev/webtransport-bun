//! H3 QPACK header encoding, section acks, and blocked-CONNECT retries.

use super::*;

impl Session {
    pub(super) fn encode_connect_request(&mut self, stream_id: StreamId) -> h3::EncodedHeaders {
        self.qpack_encoder_send
            .and_then(|_| {
                h3::encode_connect_request_with(
                    &mut self.qpack_encoder,
                    u64::from(stream_id),
                    &self.authority,
                    "/",
                )
                .ok()
            })
            .unwrap_or_else(|| h3::EncodedHeaders {
                headers_frame: h3::encode_connect_request(&self.authority, "/"),
                encoder_stream: Vec::new(),
                ric: 0,
            })
    }
}

impl WtEndpoint {
    pub(super) fn write_encoded_headers(
        &mut self,
        h: ConnectionHandle,
        stream_id: StreamId,
        encoded: h3::EncodedHeaders,
    ) {
        if !encoded.encoder_stream.is_empty() {
            if let Some(enc_sid) = self.sessions.get(&h).and_then(|s| s.qpack_encoder_send) {
                self.write_protocol(h, enc_sid, &encoded.encoder_stream, false);
            }
        }
        self.write_protocol(h, stream_id, &encoded.headers_frame, false);
    }

    pub(super) fn write_status_headers(
        &mut self,
        h: ConnectionHandle,
        sid: StreamId,
        status: &str,
    ) {
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        let response = s
            .qpack_encoder_send
            .and_then(|_| {
                h3::encode_status_response_with(&mut s.qpack_encoder, u64::from(sid), status).ok()
            })
            .unwrap_or_else(|| h3::EncodedHeaders {
                headers_frame: h3::encode_status_response(status),
                encoder_stream: Vec::new(),
                ric: 0,
            });
        self.write_encoded_headers(h, sid, response);
    }

    /// Abandon our decoder's side of an HTTP request stream. The peer may
    /// already have sent dynamic references even if no HEADERS arrived here.
    /// Our outbound references live until its decoder sends an ACK or cancel.
    pub(super) fn cancel_qpack_read(&mut self, h: ConnectionHandle, sid: StreamId) {
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        s.qpack_blocked_streams.remove(&sid);
        if s.qpack_decoder.max_table_capacity() > 0 {
            if let Some(decoder) = s.qpack_decoder_send {
                self.write_protocol(
                    h,
                    decoder,
                    &h3::encode_stream_cancellation(u64::from(sid)),
                    false,
                );
            }
        }
    }

    pub(super) fn qpack_read_blocked(&self, h: ConnectionHandle, sid: StreamId) -> bool {
        self.sessions
            .get(&h)
            .is_some_and(|s| s.qpack_blocked_streams.contains(&sid))
    }

    pub(super) fn emit_qpack_section_ack(
        &mut self,
        h: ConnectionHandle,
        stream_id: StreamId,
        ric: u64,
    ) {
        if ric == 0 {
            return;
        }
        let Some(decoder_send) = self.sessions.get(&h).and_then(|s| s.qpack_decoder_send) else {
            return;
        };
        let bytes = h3::encode_section_acknowledgement(u64::from(stream_id));
        self.write_protocol(h, decoder_send, &bytes, false);
    }

    /// Shared QPACK field-section error handling + section ACK for CONNECT parsers.
    pub(super) fn finish_connect_header_decode(
        &mut self,
        h: ConnectionHandle,
        stream_id: Option<StreamId>,
        decode_result: Result<(Vec<h3::HeaderField>, u64), h3::QpackError>,
    ) -> Option<Vec<h3::HeaderField>> {
        match decode_result {
            Err(h3::QpackError::Blocked) => {
                if let Err(reason) = note_qpack_header_blocked(&mut self.sessions, h, stream_id) {
                    self.close_conn_protocol_error(h, QPACK_DECOMPRESSION_FAILED, reason);
                }
                None
            }
            Err(h3::QpackError::Invalid) => {
                self.close_conn_protocol_error(
                    h,
                    QPACK_DECOMPRESSION_FAILED,
                    b"QPACK decompression failed",
                );
                None
            }
            Err(h3::QpackError::TooLarge) => {
                self.close_conn_protocol_error(h, H3_EXCESSIVE_LOAD, b"H3 field section too large");
                None
            }
            Ok((headers, ric)) => {
                if let Some(sid) = stream_id {
                    clear_qpack_header_blocked(&mut self.sessions, h, sid);
                    self.emit_qpack_section_ack(h, sid, ric);
                }
                Some(headers)
            }
        }
    }

    /// After encoder-stream inserts, retry request/CONNECT streams that may
    /// have been waiting on Required Insert Count.
    pub(super) fn retry_blocked_connects(&mut self, h: ConnectionHandle) {
        let ids: Vec<StreamId> = self
            .sessions
            .get(&h)
            .map(|s| {
                s.in_streams
                    .iter()
                    .filter(|(_, st)| st.kind == Some(h3::frame::HEADERS) && st.is_bidi)
                    .map(|(id, _)| *id)
                    .collect()
            })
            .unwrap_or_default();
        for id in ids {
            self.parse_server_connect(h, id);
        }
        if self
            .sessions
            .get(&h)
            .map(|s| s.primary.is_self_opened() && !s.connect_rx.is_empty())
            .unwrap_or(false)
        {
            self.parse_client_connect(h);
        }
        let pending_ids: Vec<StreamId> = self
            .sessions
            .get(&h)
            .map(|s| s.pending_client_connects.keys().copied().collect())
            .unwrap_or_default();
        for id in pending_ids {
            self.parse_pending_client_connect(h, id);
        }
    }
}

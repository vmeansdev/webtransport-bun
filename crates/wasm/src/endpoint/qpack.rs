//! H3 QPACK header encoding, section acks, and blocked-CONNECT retries.

use super::*;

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
        if encoded.ric > 0 {
            if let Some(s) = self.sessions.get_mut(&h) {
                s.pending_section_ric
                    .insert(u64::from(stream_id), encoded.ric);
            }
        }
    }

    pub(super) fn encode_status_for_session(
        &mut self,
        h: ConnectionHandle,
        status: &str,
    ) -> h3::EncodedHeaders {
        self.sessions
            .get_mut(&h)
            .and_then(|s| h3::encode_status_response_with(&mut s.qpack_encoder, status).ok())
            .unwrap_or_else(|| h3::EncodedHeaders {
                headers_frame: h3::encode_status_response(status),
                encoder_stream: Vec::new(),
                ric: 0,
            })
    }

    pub(super) fn encode_connect_ok_for_session(
        &mut self,
        h: ConnectionHandle,
    ) -> h3::EncodedHeaders {
        self.sessions
            .get_mut(&h)
            .and_then(|s| h3::encode_connect_response_ok_with(&mut s.qpack_encoder).ok())
            .unwrap_or_else(|| h3::EncodedHeaders {
                headers_frame: h3::encode_connect_response_ok(),
                encoder_stream: Vec::new(),
                ric: 0,
            })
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
            .map(|s| s.connect_self_opened && !s.connect_rx.is_empty())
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

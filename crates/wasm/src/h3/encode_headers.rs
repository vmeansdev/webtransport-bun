//! QPACK field-section encoding and static/literal HTTP/3 header builders.

use super::*;

/// Result of building an outbound HEADERS frame that may include encoder-stream inserts.
pub struct EncodedHeaders {
    pub headers_frame: Vec<u8>,
    pub encoder_stream: Vec<u8>,
    /// Required Insert Count for this section (0 when literal-only).
    pub ric: u64,
}

/// Where one field of an outgoing section comes from.
pub(super) enum FieldSource {
    Dynamic(u64),
    Literal,
}

/// Encode `fields` as one HEADERS frame, indexing them into the dynamic table
/// where the peer's SETTINGS and acknowledgements allow it. `literal_frame` is
/// the plain HEADERS frame used while the table is unusable (capacity 0).
///
/// An entry the peer has not acknowledged (index above the Known Received Count)
/// is referenced, or inserted for this section, only while the peer's blocked
/// streams budget has room (RFC 9204 §2.1.2); otherwise the field goes out as a
/// literal. On `Err` the encoder is left unchanged.
pub(super) fn encode_section_with(
    encoder: &mut QpackEncoder,
    stream_id: u64,
    fields: &[(&str, &str)],
    literal_frame: impl FnOnce() -> Vec<u8>,
) -> Result<EncodedHeaders, QpackError> {
    if encoder.table.max_capacity() == 0 || !encoder.may_track_section(stream_id) {
        return Ok(EncodedHeaders {
            headers_frame: literal_frame(),
            encoder_stream: Vec::new(),
            ric: 0,
        });
    }
    // Encode against a clone so a mid-flight Err cannot leave unreplicated
    // inserts in the live encoder (literal fallback would desync the peer).
    let mut scratch = encoder.clone();
    let mut encoder_stream = Vec::new();
    if scratch.table.capacity() == 0 {
        encoder_stream.extend(scratch.set_capacity_instruction(scratch.table.max_capacity())?);
    }
    let may_block = scratch.may_block_another_stream();
    let mut sources = Vec::with_capacity(fields.len());
    for (name, value) in fields {
        let source = match scratch.find_absolute(name, value) {
            Some(abs) if abs <= scratch.known_received_count || may_block => {
                FieldSource::Dynamic(abs)
            }
            Some(_) => FieldSource::Literal,
            None if may_block => {
                encoder_stream.extend(scratch.insert_literal_instruction(name, value)?);
                FieldSource::Dynamic(scratch.table.insert_count())
            }
            None => FieldSource::Literal,
        };
        sources.push(source);
    }
    // A later insert may have evicted an entry an earlier field points at.
    let mut ric = 0;
    let mut first = u64::MAX;
    for source in &sources {
        if let FieldSource::Dynamic(abs) = source {
            if scratch.table.get_absolute(*abs).is_none() {
                return Err(QpackError::Invalid);
            }
            ric = ric.max(*abs);
            first = first.min(*abs);
        }
    }
    let base = if ric == 0 {
        0
    } else {
        scratch.table.insert_count()
    };
    let mut out = Vec::new();
    encode_field_section_prefix(ric, base, scratch.peer_max_capacity, &mut out)
        .ok_or(QpackError::Invalid)?;
    for ((name, value), source) in fields.iter().zip(&sources) {
        match source {
            FieldSource::Dynamic(abs) => scratch
                .encode_dynamic_indexed(*abs, base, &mut out)
                .ok_or(QpackError::Invalid)?,
            FieldSource::Literal => qpack_literal(name, value, &mut out),
        }
    }
    if ric > 0 {
        scratch
            .pending_sections
            .insert(stream_id, encoder::SectionReferences { first, ric });
    }
    *encoder = scratch;
    Ok(EncodedHeaders {
        headers_frame: frame_wrap(frame::HEADERS, &out),
        encoder_stream,
        ric,
    })
}

/// Build CONNECT request HEADERS, using the dynamic table when the peer allows.
pub fn encode_connect_request_with(
    encoder: &mut QpackEncoder,
    stream_id: u64,
    authority: &str,
    path: &str,
) -> Result<EncodedHeaders, QpackError> {
    encode_section_with(
        encoder,
        stream_id,
        &[
            (":method", "CONNECT"),
            (":protocol", "webtransport"),
            (":scheme", "https"),
            (":authority", authority),
            (":path", path),
        ],
        || encode_connect_request(authority, path),
    )
}

/// Build a `:status` response, using the dynamic table when the peer allows.
pub fn encode_status_response_with(
    encoder: &mut QpackEncoder,
    stream_id: u64,
    status: &str,
) -> Result<EncodedHeaders, QpackError> {
    encode_section_with(encoder, stream_id, &[(":status", status)], || {
        encode_status_response(status)
    })
}

pub fn encode_connect_response_ok_with(
    encoder: &mut QpackEncoder,
    stream_id: u64,
) -> Result<EncodedHeaders, QpackError> {
    encode_status_response_with(encoder, stream_id, "200")
}

/// Encode Required Insert Count + Base prefix for a field section (RFC 9204 §4.5.1).
pub(crate) fn encode_field_section_prefix(
    ric: u64,
    base: u64,
    max_capacity: usize,
    out: &mut Vec<u8>,
) -> Option<()> {
    let encoded_ric = encode_required_insert_count(ric, max_capacity)?;
    qpack_int(0x00, 8, encoded_ric, out);
    if base >= ric {
        let delta = base - ric;
        qpack_int(0x00, 7, delta, out); // S=0
    } else {
        let delta = ric - base - 1;
        qpack_int(0x80, 7, delta, out); // S=1
    }
    Some(())
}

pub(super) fn encode_required_insert_count(ric: u64, max_capacity: usize) -> Option<u64> {
    if ric == 0 {
        return Some(0);
    }
    let max_entries = (max_capacity / 32) as u64;
    if max_entries == 0 {
        return None;
    }
    Some((ric % (2 * max_entries)) + 1)
}

/// Decode an encoded Required Insert Count (RFC 9204 §4.5.1.1).
///
/// `max_capacity` is the decoder's own advertised table capacity. A result
/// above `total_inserts` is a legitimate reference to an insert that has not
/// arrived yet; the caller treats it as blocked.
pub(super) fn decode_required_insert_count(
    encoded: u64,
    max_capacity: usize,
    total_inserts: u64,
) -> Result<u64, QpackError> {
    if encoded == 0 {
        return Ok(0);
    }
    let max_entries = (max_capacity / 32) as u64;
    let full_range = max_entries.checked_mul(2).ok_or(QpackError::Invalid)?;
    if encoded > full_range {
        return Err(QpackError::Invalid);
    }
    let max_value = total_inserts
        .checked_add(max_entries)
        .ok_or(QpackError::Invalid)?;
    let max_wrapped = (max_value / full_range) * full_range;
    let mut ric = max_wrapped
        .checked_add(encoded)
        .ok_or(QpackError::Invalid)?
        - 1;
    if ric > max_value {
        if ric <= full_range {
            return Err(QpackError::Invalid);
        }
        ric -= full_range;
    }
    if ric == 0 {
        return Err(QpackError::Invalid);
    }
    Ok(ric)
}

/// QPACK integer with an N-bit prefix (RFC 9204 §4.1.1 / RFC 7541 §5.1).
pub(super) fn qpack_int(prefix: u8, n: u8, value: u64, out: &mut Vec<u8>) {
    let max = (1u64 << n) - 1;
    if value < max {
        out.push(prefix | value as u8);
    } else {
        out.push(prefix | max as u8);
        let mut v = value - max;
        while v >= 128 {
            out.push((v as u8 & 0x7f) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
}

/// Literal Field Line With Literal Name, no Huffman (RFC 9204 §4.5.6).
pub(super) fn qpack_literal(name: &str, value: &str, out: &mut Vec<u8>) {
    // 0010 N(=0) then 3-bit name-length prefix -> pattern 0x20
    qpack_int(0x20, 3, name.len() as u64, out);
    out.extend_from_slice(name.as_bytes());
    qpack_int(0x00, 7, value.len() as u64, out); // value: 1-bit Huffman flag (0) + 7-bit len
    out.extend_from_slice(value.as_bytes());
}

/// Build a HEADERS frame for the WebTransport Extended CONNECT request.
pub fn encode_connect_request(authority: &str, path: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    fields.push(0x00); // Required Insert Count = 0
    fields.push(0x00); // S bit + Delta Base = 0
    qpack_literal(":method", "CONNECT", &mut fields);
    qpack_literal(":protocol", "webtransport", &mut fields);
    qpack_literal(":scheme", "https", &mut fields);
    qpack_literal(":authority", authority, &mut fields);
    qpack_literal(":path", path, &mut fields);
    frame_wrap(frame::HEADERS, &fields)
}

/// Build a plain HTTP/3 GET request HEADERS frame (no `:protocol`). Used in
/// tests to exercise the non-CONNECT request rejection path.
pub fn encode_get_request(authority: &str, path: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    fields.push(0x00);
    fields.push(0x00);
    qpack_literal(":method", "GET", &mut fields);
    qpack_literal(":scheme", "https", &mut fields);
    qpack_literal(":authority", authority, &mut fields);
    qpack_literal(":path", path, &mut fields);
    frame_wrap(frame::HEADERS, &fields)
}

/// Build a HEADERS frame for the CONNECT 200 response.
pub fn encode_connect_response_ok() -> Vec<u8> {
    encode_status_response("200")
}

/// Build a HEADERS frame carrying a single `:status`. Used to reject a
/// non-CONNECT request stream (e.g. `404`) instead of leaving it to hang.
pub fn encode_status_response(status: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    fields.push(0x00);
    fields.push(0x00);
    qpack_literal(":status", status, &mut fields);
    frame_wrap(frame::HEADERS, &fields)
}

/// Wrap a payload as a typed, length-prefixed HTTP/3 frame.
pub fn frame_wrap(frame_type: u64, payload: &[u8]) -> Vec<u8> {
    let len = payload.len() as u64;
    let mut out =
        Vec::with_capacity(varint::width(frame_type) + varint::width(len) + payload.len());
    varint::encode(frame_type, &mut out);
    varint::encode(len, &mut out);
    out.extend_from_slice(payload);
    out
}

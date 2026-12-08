//! QPACK encoder and decoder unidirectional stream parsers and emitters.

use super::*;

/// Upper bound on a QPACK name or value literal in an encoder-stream
/// instruction. Matches the 1 MiB cap the endpoint applies to its encoder-stream
/// receive buffer, so a longer literal can never complete and is rejected up
/// front instead of waiting for bytes that will never be buffered.
pub(super) const MAX_QPACK_STRING_LEN: u64 = 1 << 20;

/// Apply complete encoder-stream instructions (RFC 9204 §4.3). Returns the
/// number of bytes consumed; trailing partial instructions are left unconsumed.
///
/// An instruction is only decoded once all of its length-prefixed parts are
/// buffered, so a partial one costs a length check per packet, not a re-decode.
/// Bytes that can never form a valid instruction (overlong integers, invalid
/// Huffman or UTF-8) are an error rather than a wait for more input.
pub fn feed_encoder_stream(decoder: &mut QpackDecoder, data: &[u8]) -> Result<usize, QpackError> {
    let mut offset = 0usize;
    while offset < data.len() {
        let Some(consumed) = apply_encoder_instruction(decoder, &data[offset..])? else {
            break;
        };
        offset = offset.checked_add(consumed).ok_or(QpackError::Invalid)?;
    }
    Ok(offset)
}

/// Apply the instruction at the start of `buf`. `Ok(None)` means more bytes
/// could still complete it.
pub(super) fn apply_encoder_instruction(
    decoder: &mut QpackDecoder,
    buf: &[u8],
) -> Result<Option<usize>, QpackError> {
    let first = buf[0];
    if first & 0x80 != 0 {
        // Insert With Name Reference: 1 T index(6+) + value.
        let static_table = first & 0x40 != 0;
        let Some((idx, n)) = qpack_int_parse(buf, 6)? else {
            return Ok(None);
        };
        let name = if static_table {
            qpack_static(idx).ok_or(QpackError::Invalid)?.0.to_string()
        } else {
            let abs = decoder
                .table
                .insert_count()
                .checked_sub(idx)
                .ok_or(QpackError::Invalid)?;
            decoder
                .table
                .get_absolute(abs)
                .ok_or(QpackError::Invalid)?
                .0
                .to_string()
        };
        let Some((huffman, start, end)) = qpack_string_span(&buf[n..], MAX_QPACK_STRING_LEN)?
        else {
            return Ok(None);
        };
        let value =
            decode_qpack_bytes(&buf[n + start..n + end], huffman).ok_or(QpackError::Invalid)?;
        decoder.table.insert(name, value)?;
        Ok(Some(n + end))
    } else if first & 0x40 != 0 {
        // Insert With Literal Name: 01 H nameLen(5+) name value.
        let huffman = first & 0x20 != 0;
        let Some((nlen, n1)) = qpack_int_parse(buf, 5)? else {
            return Ok(None);
        };
        if nlen > MAX_QPACK_STRING_LEN {
            return Err(QpackError::Invalid);
        }
        let name_end = n1
            .checked_add(usize::try_from(nlen).map_err(|_| QpackError::Invalid)?)
            .ok_or(QpackError::Invalid)?;
        if buf.len() < name_end {
            return Ok(None);
        }
        let Some((value_huffman, start, end)) =
            qpack_string_span(&buf[name_end..], MAX_QPACK_STRING_LEN)?
        else {
            return Ok(None);
        };
        let name = decode_qpack_bytes(&buf[n1..name_end], huffman).ok_or(QpackError::Invalid)?;
        let value = decode_qpack_bytes(&buf[name_end + start..name_end + end], value_huffman)
            .ok_or(QpackError::Invalid)?;
        decoder.table.insert(name, value)?;
        Ok(Some(name_end + end))
    } else if first & 0x20 != 0 {
        // Set Dynamic Table Capacity: 001 capacity(5+).
        let Some((cap, n)) = qpack_int_parse(buf, 5)? else {
            return Ok(None);
        };
        let cap_us = usize::try_from(cap).map_err(|_| QpackError::Invalid)?;
        decoder.table.set_capacity(cap_us)?;
        Ok(Some(n))
    } else {
        // Duplicate: 000 index(5+).
        let Some((idx, n)) = qpack_int_parse(buf, 5)? else {
            return Ok(None);
        };
        let abs = decoder
            .table
            .insert_count()
            .checked_sub(idx)
            .ok_or(QpackError::Invalid)?;
        let (name, value) = decoder
            .table
            .get_absolute(abs)
            .ok_or(QpackError::Invalid)
            .map(|(n, v)| (n.to_string(), v.to_string()))?;
        decoder.table.insert(name, value)?;
        Ok(Some(n))
    }
}

/// Encode a Section Acknowledgement decoder instruction (RFC 9204 §4.4.1).
/// `stream_id` is the request stream id whose field section was fully processed.
pub fn encode_section_acknowledgement(stream_id: u64) -> Vec<u8> {
    let mut out = Vec::new();
    qpack_int(0x80, 7, stream_id, &mut out);
    out
}

/// Encode an Insert Count Increment decoder instruction (RFC 9204 §4.4.3).
pub fn encode_insert_count_increment(delta: u64) -> Vec<u8> {
    let mut out = Vec::new();
    qpack_int(0x00, 6, delta, &mut out);
    out
}

/// Parse peer decoder-stream instructions (acks / cancellations / ICI).
/// Returns bytes consumed, ICI delta sum, and section-ack stream ids.
pub fn feed_decoder_stream(
    data: &[u8],
) -> Result<
    (
        usize,
        u64,      /* ici delta */
        Vec<u64>, /* section ack sids */
    ),
    QpackError,
> {
    let mut offset = 0usize;
    let mut ici_total = 0u64;
    let mut section_acks = Vec::new();
    while offset < data.len() {
        let buf = &data[offset..];
        let first = buf[0];
        let consumed = if first & 0x80 != 0 {
            // Section Acknowledgement: 1 stream_id(7+)
            let Some((sid, n)) = qpack_int_parse(buf, 7)? else {
                break;
            };
            section_acks.push(sid);
            n
        } else if first & 0x40 != 0 {
            // Stream Cancellation: 01 stream_id(6+)
            let Some((_sid, n)) = qpack_int_parse(buf, 6)? else {
                break;
            };
            n
        } else {
            // Insert Count Increment: 00 delta(6+). RFC 9204 §4.4.3: a zero
            // increment is a decoder stream error.
            let Some((delta, n)) = qpack_int_parse(buf, 6)? else {
                break;
            };
            if delta == 0 {
                return Err(QpackError::Invalid);
            }
            ici_total = ici_total.checked_add(delta).ok_or(QpackError::Invalid)?;
            n
        };
        offset += consumed;
    }
    Ok((offset, ici_total, section_acks))
}

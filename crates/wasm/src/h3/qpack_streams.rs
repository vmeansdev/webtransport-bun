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
        // Resolve the reference before waiting for the value, so a bad index
        // fails at once, but copy the name only once the value is complete:
        // a partial delivery must not copy it again on every packet.
        let name = referenced_name(&decoder.table, static_table, idx)?;
        let Some((huffman, start, end)) = qpack_string_span(&buf[n..], MAX_QPACK_STRING_LEN)?
        else {
            return Ok(None);
        };
        let value =
            decode_qpack_bytes(&buf[n + start..n + end], huffman).ok_or(QpackError::Invalid)?;
        let name = name.to_owned();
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
        // Exception (P1, proposal-p4 4.67): the table stores owned strings and a
        // duplicate is a new entry, so the copy is inherent. One copy is bounded
        // by the dynamic table capacity this engine advertises (0 unless dynamic
        // QPACK is on) and arrives on a flow-controlled encoder stream. Expires
        // if WASM enables dynamic QPACK by default or a decoder profile shows
        // duplicate copies.
        let (name, value) = decoder
            .table
            .get_absolute(abs)
            .ok_or(QpackError::Invalid)
            .map(|(n, v)| (n.to_string(), v.to_string()))?;
        decoder.table.insert(name, value)?;
        Ok(Some(n))
    }
}

/// The name an Insert With Name Reference points at: static entry `idx`, or
/// the dynamic entry `idx` places before the insert count.
fn referenced_name(table: &DynamicTable, static_table: bool, idx: u64) -> Result<&str, QpackError> {
    let entry = if static_table {
        qpack_static(idx)
    } else {
        let abs = table
            .insert_count()
            .checked_sub(idx)
            .ok_or(QpackError::Invalid)?;
        table.get_absolute(abs)
    };
    entry.map(|(name, _)| name).ok_or(QpackError::Invalid)
}

/// Encode a Section Acknowledgement decoder instruction (RFC 9204 §4.4.1).
/// `stream_id` is the request stream id whose field section was fully processed.
pub fn encode_section_acknowledgement(stream_id: u64) -> Vec<u8> {
    let mut out = Vec::new();
    qpack_int(0x80, 7, stream_id, &mut out);
    out
}

/// Notify the peer that no further field sections will be decoded on this stream.
pub fn encode_stream_cancellation(stream_id: u64) -> Vec<u8> {
    let mut out = Vec::new();
    qpack_int(0x40, 6, stream_id, &mut out);
    out
}

/// Encode an Insert Count Increment decoder instruction (RFC 9204 §4.4.3).
pub fn encode_insert_count_increment(delta: u64) -> Vec<u8> {
    let mut out = Vec::new();
    qpack_int(0x00, 6, delta, &mut out);
    out
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecoderInstruction {
    SectionAcknowledgement(u64),
    StreamCancellation(u64),
    InsertCountIncrement(u64),
}

/// Apply complete instructions in wire order. An acknowledgment can change the
/// base for the next increment. A partial trailing instruction stays buffered.
pub fn feed_decoder_stream(
    data: &[u8],
    mut apply: impl FnMut(DecoderInstruction) -> Result<(), QpackError>,
) -> Result<usize, QpackError> {
    let mut offset = 0;
    while let Some(&first) = data.get(offset) {
        let prefix = if first & 0x80 != 0 { 7 } else { 6 };
        let Some((value, consumed)) = qpack_int_parse(&data[offset..], prefix)? else {
            break;
        };
        let instruction = if first & 0x80 != 0 {
            DecoderInstruction::SectionAcknowledgement(value)
        } else if first & 0x40 != 0 {
            DecoderInstruction::StreamCancellation(value)
        } else if value != 0 {
            DecoderInstruction::InsertCountIncrement(value)
        } else {
            return Err(QpackError::Invalid);
        };
        apply(instruction)?;
        offset += consumed;
    }
    Ok(offset)
}

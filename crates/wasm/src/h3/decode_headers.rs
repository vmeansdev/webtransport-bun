//! QPACK field-section decoding, Huffman/string parsing, and varint decoding.

use super::*;

/// Decode a QPACK field section into (name, value) pairs without a dynamic
/// table (RIC must be 0; dynamic refs fail). Prefer [`decode_field_section`]
/// when a [`QpackDecoder`] is available.
pub fn decode_literal_headers(buf: &[u8]) -> Option<Vec<HeaderField>> {
    let decoder = QpackDecoder::disabled();
    decode_field_section(buf, &decoder)
        .ok()
        .map(|(headers, _)| headers)
}

/// Resolve a relative dynamic reference. A section may not reference an entry
/// beyond its Required Insert Count (RFC 9204 §4.5.1), so a larger absolute
/// index is malformed even when the table happens to hold it.
pub(super) fn dynamic_relative(
    decoder: &QpackDecoder,
    relative: u64,
    base: u64,
    ric: u64,
) -> Result<(&str, &str), QpackError> {
    let abs = base.checked_sub(relative).ok_or(QpackError::Invalid)?;
    if abs > ric {
        return Err(QpackError::Invalid);
    }
    decoder.table.get_absolute(abs).ok_or(QpackError::Invalid)
}

/// Resolve a post-base dynamic reference, bounded like [`dynamic_relative`].
pub(super) fn dynamic_post_base(
    decoder: &QpackDecoder,
    post: u64,
    base: u64,
    ric: u64,
) -> Result<(&str, &str), QpackError> {
    let abs = base
        .checked_add(post)
        .and_then(|a| a.checked_add(1))
        .ok_or(QpackError::Invalid)?;
    if abs > ric {
        return Err(QpackError::Invalid);
    }
    decoder.table.get_absolute(abs).ok_or(QpackError::Invalid)
}

/// Running size and count of the fields decoded so far in one section.
pub(super) struct SectionBudget {
    pub(super) size: usize,
    pub(super) fields: usize,
}

impl SectionBudget {
    pub(super) fn new() -> Self {
        Self { size: 0, fields: 0 }
    }

    /// Account for one more field before it is copied out of the table or wire.
    pub(super) fn charge(&mut self, name_len: usize, value_len: usize) -> Result<(), QpackError> {
        self.fields += 1;
        self.size = self
            .size
            .saturating_add(name_len)
            .saturating_add(value_len)
            .saturating_add(32);
        if self.fields > MAX_FIELD_COUNT || self.size > MAX_FIELD_SECTION_SIZE {
            return Err(QpackError::TooLarge);
        }
        Ok(())
    }
}

/// Decode a QPACK field section against decoder dynamic-table state.
///
/// Supports static/dynamic Indexed Field Lines, Literal With Name Reference
/// (static or dynamic), Literal With Literal Name, and Post-Base forms.
/// Returns [`QpackError::Blocked`] when Required Insert Count exceeds known
/// inserts (caller may wait for encoder-stream data), or [`QpackError::Invalid`]
/// for OOB / malformed / abuse, or [`QpackError::TooLarge`] once the decoded
/// fields exceed [`MAX_FIELD_SECTION_SIZE`] / [`MAX_FIELD_COUNT`] (decoding stops
/// there, so a tiny section cannot expand into a huge allocation).
/// On success returns `(headers, required_insert_count)`.
pub fn decode_field_section(
    buf: &[u8],
    decoder: &QpackDecoder,
) -> Result<(Vec<HeaderField>, u64), QpackError> {
    let mut out = Vec::new();
    let ric = decode_field_section_into(buf, decoder, &mut out)?;
    Ok((out, ric))
}

pub(super) fn decode_field_section_into(
    mut buf: &[u8],
    decoder: &QpackDecoder,
    out: &mut Vec<HeaderField>,
) -> Result<u64, QpackError> {
    if buf.len() < 2 {
        return Err(QpackError::Invalid);
    }
    let (encoded_ric, n_ric) = qpack_int_decode(buf, 8).ok_or(QpackError::Invalid)?;
    buf = buf.get(n_ric..).ok_or(QpackError::Invalid)?;
    let ric = decode_required_insert_count(
        encoded_ric,
        decoder.table.max_capacity(),
        decoder.table.insert_count(),
    )?;
    if ric > decoder.table.insert_count() {
        return Err(QpackError::Blocked);
    }
    if buf.is_empty() {
        return Err(QpackError::Invalid);
    }
    let s_bit = buf[0] & 0x80 != 0;
    let (delta_base, n_base) = qpack_int_decode(buf, 7).ok_or(QpackError::Invalid)?;
    buf = buf.get(n_base..).ok_or(QpackError::Invalid)?;
    let base = if !s_bit {
        ric.checked_add(delta_base).ok_or(QpackError::Invalid)?
    } else {
        ric.checked_sub(delta_base)
            .ok_or(QpackError::Invalid)?
            .checked_sub(1)
            .ok_or(QpackError::Invalid)?
    };

    let mut budget = SectionBudget::new();
    while !buf.is_empty() {
        let first = *buf.first().ok_or(QpackError::Invalid)?;
        if first & 0x80 != 0 {
            // Indexed Field Line: 1 T index(6).
            let static_table = first & 0x40 != 0;
            let (idx, n) = qpack_int_decode(buf, 6).ok_or(QpackError::Invalid)?;
            buf = buf.get(n..).ok_or(QpackError::Invalid)?;
            let (name, value) = if static_table {
                let (n, v) = qpack_static(idx).ok_or(QpackError::Invalid)?;
                budget.charge(n.len(), v.len())?;
                (Cow::Borrowed(n), Cow::Borrowed(v))
            } else {
                let (n, v) = dynamic_relative(decoder, idx, base, ric)?;
                budget.charge(n.len(), v.len())?;
                (Cow::Owned(n.to_string()), Cow::Owned(v.to_string()))
            };
            out.push((name, value));
        } else if first & 0x40 != 0 {
            // Literal Field Line With Name Reference: 01 N T index(4).
            let static_table = first & 0x10 != 0;
            let (idx, n) = qpack_int_decode(buf, 4).ok_or(QpackError::Invalid)?;
            buf = buf.get(n..).ok_or(QpackError::Invalid)?;
            let name = if static_table {
                Cow::Borrowed(qpack_static(idx).ok_or(QpackError::Invalid)?.0)
            } else {
                Cow::Owned(dynamic_relative(decoder, idx, base, ric)?.0.to_string())
            };
            let value: Cow<'static, str> =
                Cow::Owned(read_qpack_string(&mut buf).ok_or(QpackError::Invalid)?);
            budget.charge(name.len(), value.len())?;
            out.push((name, value));
        } else if first & 0x20 != 0 {
            // Literal Field Line With Literal Name: 001 N H nameLen(3).
            let huffman = first & 0x08 != 0;
            let (nlen, n1) = qpack_int_decode(buf, 3).ok_or(QpackError::Invalid)?;
            buf = buf.get(n1..).ok_or(QpackError::Invalid)?;
            let nlen_us = usize::try_from(nlen).map_err(|_| QpackError::Invalid)?;
            let raw = buf.get(..nlen_us).ok_or(QpackError::Invalid)?;
            buf = buf.get(nlen_us..).ok_or(QpackError::Invalid)?;
            let name: Cow<'static, str> =
                Cow::Owned(decode_qpack_bytes(raw, huffman).ok_or(QpackError::Invalid)?);
            let value: Cow<'static, str> =
                Cow::Owned(read_qpack_string(&mut buf).ok_or(QpackError::Invalid)?);
            budget.charge(name.len(), value.len())?;
            out.push((name, value));
        } else if first & 0x10 != 0 {
            // Indexed Field Line With Post-Base Index: 0001 index(4).
            let (idx, n) = qpack_int_decode(buf, 4).ok_or(QpackError::Invalid)?;
            buf = buf.get(n..).ok_or(QpackError::Invalid)?;
            let (n, v) = dynamic_post_base(decoder, idx, base, ric)?;
            budget.charge(n.len(), v.len())?;
            let (name, value) = (Cow::Owned(n.to_string()), Cow::Owned(v.to_string()));
            out.push((name, value));
        } else {
            // Literal Field Line With Post-Base Name Reference: 0000 N index(3).
            let (idx, n) = qpack_int_decode(buf, 3).ok_or(QpackError::Invalid)?;
            buf = buf.get(n..).ok_or(QpackError::Invalid)?;
            let name: Cow<'static, str> =
                Cow::Owned(dynamic_post_base(decoder, idx, base, ric)?.0.to_string());
            let value: Cow<'static, str> =
                Cow::Owned(read_qpack_string(&mut buf).ok_or(QpackError::Invalid)?);
            budget.charge(name.len(), value.len())?;
            out.push((name, value));
        }
    }
    Ok(ric)
}

/// Locate a string literal at the start of `buf` (1-bit Huffman flag, 7-bit
/// length prefix, bytes) without decoding it. Returns `(huffman, start, end)`
/// of the payload, `Ok(None)` while more bytes could complete it, and an error
/// for an overflowing length or one above `max_len`.
pub(super) fn qpack_string_span(
    buf: &[u8],
    max_len: u64,
) -> Result<Option<(bool, usize, usize)>, QpackError> {
    let Some(&first) = buf.first() else {
        return Ok(None);
    };
    let Some((len, start)) = qpack_int_parse(buf, 7)? else {
        return Ok(None);
    };
    if len > max_len {
        return Err(QpackError::Invalid);
    }
    let end = start
        .checked_add(usize::try_from(len).map_err(|_| QpackError::Invalid)?)
        .ok_or(QpackError::Invalid)?;
    if buf.len() < end {
        return Ok(None);
    }
    Ok(Some((first & 0x80 != 0, start, end)))
}

/// Read a complete QPACK string literal from a field section and advance past
/// it. Decodes HPACK Huffman when the flag is set.
pub(super) fn read_qpack_string(buf: &mut &[u8]) -> Option<String> {
    let (huffman, start, end) = qpack_string_span(buf, u64::MAX).ok()??;
    let raw = &buf[start..end];
    *buf = &buf[end..];
    decode_qpack_bytes(raw, huffman)
}

#[cfg(test)]
thread_local! {
    /// Huffman decodes performed on this thread, to prove a partial instruction is not re-decoded.
    pub(super) static HUFFMAN_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Decode QPACK string bytes, applying HPACK Huffman decoding when `huffman` is set.
pub(super) fn decode_qpack_bytes(raw: &[u8], huffman: bool) -> Option<String> {
    if huffman {
        #[cfg(test)]
        HUFFMAN_DECODES.with(|c| c.set(c.get() + 1));
        let mut out = Vec::new();
        httlib_huffman::decode(raw, &mut out, httlib_huffman::DecoderSpeed::ThreeBits).ok()?;
        String::from_utf8(out).ok()
    } else {
        std::str::from_utf8(raw).ok().map(|s| s.to_string())
    }
}

/// Decode an N-bit-prefix integer (RFC 7541 §5.1). `Ok(None)` means the
/// continuation bytes seen so far are all valid but the integer is not
/// finished; an integer that cannot fit in a u64 is an error at the byte that
/// proves it, so it can never be mistaken for one still arriving.
pub(super) fn qpack_int_parse(buf: &[u8], n: u8) -> Result<Option<(u64, usize)>, QpackError> {
    let max = (1u64 << n) - 1;
    let Some(&b0) = buf.first() else {
        return Ok(None);
    };
    let first = u64::from(b0) & max;
    if first < max {
        return Ok(Some((first, 1)));
    }
    let mut value = max;
    let mut shift = 0u32;
    let mut i = 1usize;
    loop {
        let Some(&b) = buf.get(i) else {
            return Ok(None);
        };
        let low = u64::from(b & 0x7f);
        // The tenth byte sits at shift 63, where only one bit is left.
        if shift == 63 && low > 1 {
            return Err(QpackError::Invalid);
        }
        value = value.checked_add(low << shift).ok_or(QpackError::Invalid)?;
        i += 1;
        if b & 0x80 == 0 {
            return Ok(Some((value, i)));
        }
        shift += 7;
        if shift > 63 {
            return Err(QpackError::Invalid);
        }
    }
}

/// [`qpack_int_parse`] for complete input: incomplete and invalid both give `None`.
pub(super) fn qpack_int_decode(buf: &[u8], n: u8) -> Option<(u64, usize)> {
    qpack_int_parse(buf, n).ok().flatten()
}

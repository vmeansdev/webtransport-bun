//! QUIC/HTTP3 variable-length integers (RFC 9000 §16).

pub fn encode(value: u64, out: &mut Vec<u8>) {
    if value < 0x40 {
        out.push(value as u8);
    } else if value < 0x4000 {
        out.extend_from_slice(&((value as u16) | 0x4000).to_be_bytes());
    } else if value < 0x4000_0000 {
        out.extend_from_slice(&((value as u32) | 0x8000_0000).to_be_bytes());
    } else {
        out.extend_from_slice(&(value | 0xC000_0000_0000_0000).to_be_bytes());
    }
}

/// Encoded width of `value`, matching what `encode` would push.
pub fn width(value: u64) -> usize {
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

/// Returns (value, bytes_consumed) or None if `buf` is too short.
pub fn decode(buf: &[u8]) -> Option<(u64, usize)> {
    let first = *buf.first()?;
    let len = 1usize << (first >> 6);
    if buf.len() < len {
        return None;
    }
    let mut v = (first & 0x3f) as u64;
    for &b in &buf[1..len] {
        v = (v << 8) | b as u64;
    }
    Some((v, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_boundaries() {
        for &n in &[
            0u64,
            0x3f,
            0x40,
            0x3fff,
            0x4000,
            0x3fff_ffff,
            0x4000_0000,
            u64::MAX >> 2,
        ] {
            let mut buf = Vec::new();
            encode(n, &mut buf);
            let (got, used) = decode(&buf).unwrap();
            assert_eq!(got, n, "value {n:#x}");
            assert_eq!(used, buf.len(), "len for {n:#x}");
        }
    }

    #[test]
    fn width_matches_encode() {
        for &n in &[
            0u64,
            0x3f,
            0x40,
            0x3fff,
            0x4000,
            0x3fff_ffff,
            0x4000_0000,
            u64::MAX >> 2,
        ] {
            let mut buf = Vec::new();
            encode(n, &mut buf);
            assert_eq!(width(n), buf.len(), "width for {n:#x}");
        }
    }

    #[test]
    fn decode_short_returns_none() {
        assert!(decode(&[0x80]).is_none()); // claims 4 bytes, only 1 present
    }
}

#[test]
fn general_varints_consume_exactly_the_advertised_bytes() {
    // RFC 9000 section 16 examples, plus both sides of each width change.
    let vectors: &[(u64, &[u8])] = &[
        (37, &[0x25]),
        (63, &[0x3f]),
        (64, &[0x40, 0x40]),
        (15293, &[0x7b, 0xbd]),
        (16383, &[0x7f, 0xff]),
        (16384, &[0x80, 0, 0x40, 0]),
        (494878333, &[0x9d, 0x7f, 0x3e, 0x7d]),
        ((1 << 30) - 1, &[0xbf, 255, 255, 255]),
        (1 << 30, &[0xc0, 0, 0, 0, 0x40, 0, 0, 0]),
        (
            151288809941952652,
            &[0xc2, 0x19, 0x7c, 0x5e, 0xff, 0x14, 0xe8, 0x8c],
        ),
        ((1 << 62) - 1, &[255; 8]),
    ];
    for &(n, bytes) in vectors {
        let mut encoded = Vec::new();
        encode(n, &mut encoded);
        assert_eq!(encoded, bytes);
        assert_eq!(width(n), bytes.len());
    }
    let extended: &[(u64, &[u8])] = &[
        (37, &[0x40, 37]),
        (0, &[0x40, 0]),
        (0, &[0x80, 0, 0, 0]),
        (0, &[0xc0, 0, 0, 0, 0, 0, 0, 0]),
    ];
    for &(n, bytes) in vectors.iter().chain(extended) {
        for end in 0..bytes.len() {
            assert_eq!(decode(&bytes[..end]), None);
        }
        assert_eq!(decode(bytes), Some((n, bytes.len())));
        let mut framed = bytes.to_vec();
        framed.push(42);
        assert_eq!(decode(&framed), Some((n, bytes.len())));
    }
}

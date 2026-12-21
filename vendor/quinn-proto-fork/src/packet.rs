use std::{cmp::Ordering, io, ops::Range, str};

use bytes::{Buf, BufMut, Bytes, BytesMut};
use thiserror::Error;

use crate::{
    coding::{self, BufExt, BufMutExt},
    crypto, ConnectionId,
};

/// Decodes a QUIC packet's invariant header
///
/// Due to packet number encryption, it is impossible to fully decode a header
/// (which includes a variable-length packet number) without crypto context.
/// The crypto context (represented by the `Crypto` type in Quinn) is usually
/// part of the `Connection`, or can be derived from the destination CID for
/// Initial packets.
///
/// To cope with this, we decode the invariant header (which should be stable
/// across QUIC versions), which gives us the destination CID and allows us
/// to inspect the version and packet type (which depends on the version).
/// This information allows us to fully decode and decrypt the packet.
#[cfg_attr(test, derive(Clone))]
#[derive(Debug)]
pub struct PartialDecode {
    plain_header: RoutedHeader,
    buf: io::Cursor<BytesMut>,
}

// Each connection reserves a block of event slots. Keep the common short
// header inline and pay for extended fields only on long packets.
#[derive(Clone, Debug)]
enum RoutedHeader {
    Short { spin: bool, dst_cid: ConnectionId },
    Extended(Box<ProtectedHeader>),
}

impl From<ProtectedHeader> for RoutedHeader {
    fn from(header: ProtectedHeader) -> Self {
        match header {
            ProtectedHeader::Short { spin, dst_cid } => Self::Short { spin, dst_cid },
            header => Self::Extended(Box::new(header)),
        }
    }
}

impl RoutedHeader {
    fn extended(&self) -> Option<&ProtectedHeader> {
        match self {
            Self::Short { .. } => None,
            Self::Extended(header) => Some(header),
        }
    }
}

#[allow(clippy::len_without_is_empty)]
impl PartialDecode {
    /// Begin decoding a QUIC packet from `bytes`, returning any trailing data not part of that packet
    pub fn new(
        bytes: BytesMut,
        cid_parser: &(impl ConnectionIdParser + ?Sized),
        supported_versions: &[u32],
        grease_quic_bit: bool,
    ) -> Result<(Self, Option<BytesMut>), PacketDecodeError> {
        let mut buf = io::Cursor::new(bytes);
        let plain_header =
            ProtectedHeader::decode(&mut buf, cid_parser, supported_versions, grease_quic_bit)?;
        // Keep wire lengths wide until bounded by the actual buffer, including on wasm32.
        let dgram_len = buf.get_ref().len() as u64;
        let packet_len = plain_header
            .payload_len()
            .map(|len| buf.position() + len)
            .unwrap_or(dgram_len);
        let rest = match dgram_len.cmp(&packet_len) {
            Ordering::Equal => None,
            Ordering::Less => {
                return Err(PacketDecodeError::InvalidHeader(
                    "packet too short to contain payload length",
                ));
            }
            Ordering::Greater => Some(buf.get_mut().split_off(packet_len as usize)),
        };
        // No extended allocation for rejected packet lengths.
        Ok((
            Self {
                plain_header: RoutedHeader::from(plain_header),
                buf,
            },
            rest,
        ))
    }

    /// The underlying partially-decoded packet data
    pub(crate) fn data(&self) -> &[u8] {
        self.buf.get_ref()
    }

    pub(crate) fn initial_header(&self) -> Option<&ProtectedInitialHeader> {
        self.plain_header.extended()?.as_initial()
    }

    pub(crate) fn has_long_header(&self) -> bool {
        self.plain_header.extended().is_some()
    }

    pub(crate) fn is_initial(&self) -> bool {
        self.space() == Some(SpaceId::Initial)
    }

    pub(crate) fn space(&self) -> Option<SpaceId> {
        use ProtectedHeader::*;
        let Some(header) = self.plain_header.extended() else {
            return Some(SpaceId::Data);
        };
        match header {
            Initial { .. } => Some(SpaceId::Initial),
            Long {
                ty: LongType::Handshake,
                ..
            } => Some(SpaceId::Handshake),
            Long {
                ty: LongType::ZeroRtt,
                ..
            } => Some(SpaceId::Data),
            Short { .. } => Some(SpaceId::Data),
            _ => None,
        }
    }

    pub(crate) fn is_0rtt(&self) -> bool {
        match self.plain_header.extended() {
            Some(ProtectedHeader::Long { ty, .. }) => *ty == LongType::ZeroRtt,
            _ => false,
        }
    }

    /// The destination connection ID of the packet
    pub fn dst_cid(&self) -> &ConnectionId {
        match &self.plain_header {
            RoutedHeader::Short { dst_cid, .. } => dst_cid,
            RoutedHeader::Extended(header) => header.dst_cid(),
        }
    }

    /// Length of QUIC packet being decoded
    #[allow(unreachable_pub)] // fuzzing only
    pub fn len(&self) -> usize {
        self.buf.get_ref().len()
    }

    pub(crate) fn finish(
        self,
        header_crypto: Option<&dyn crypto::HeaderKey>,
    ) -> Result<Packet, PacketDecodeError> {
        use ProtectedHeader::*;
        let Self {
            plain_header,
            mut buf,
        } = self;

        let plain_header = match plain_header {
            RoutedHeader::Short { spin, dst_cid } => Short { spin, dst_cid },
            RoutedHeader::Extended(header) => *header,
        };
        if let Initial(ProtectedInitialHeader {
            dst_cid,
            src_cid,
            token_pos,
            version,
            ..
        }) = plain_header
        {
            let number = Self::decrypt_header(&mut buf, header_crypto.unwrap())?;
            let header_len = buf.position() as usize;
            let mut bytes = buf.into_inner();

            let header_data = bytes.split_to(header_len).freeze();
            let token = header_data.slice(token_pos.start..token_pos.end);
            return Ok(Packet {
                header: Header::Initial(InitialHeader {
                    dst_cid,
                    src_cid,
                    token,
                    number,
                    version,
                }),
                header_data,
                payload: bytes,
            });
        }

        let header = match plain_header {
            Long {
                ty,
                dst_cid,
                src_cid,
                version,
                ..
            } => Header::Long {
                ty,
                dst_cid,
                src_cid,
                number: Self::decrypt_header(&mut buf, header_crypto.unwrap())?,
                version,
            },
            Retry {
                dst_cid,
                src_cid,
                version,
            } => Header::Retry {
                dst_cid,
                src_cid,
                version,
            },
            Short { spin, dst_cid, .. } => {
                let number = Self::decrypt_header(&mut buf, header_crypto.unwrap())?;
                let key_phase = buf.get_ref()[0] & KEY_PHASE_BIT != 0;
                Header::Short {
                    spin,
                    key_phase,
                    dst_cid,
                    number,
                }
            }
            VersionNegotiate {
                random,
                dst_cid,
                src_cid,
            } => Header::VersionNegotiate {
                random,
                dst_cid,
                src_cid,
            },
            Initial { .. } => unreachable!(),
        };

        let header_len = buf.position() as usize;
        let mut bytes = buf.into_inner();
        Ok(Packet {
            header,
            header_data: bytes.split_to(header_len).freeze(),
            payload: bytes,
        })
    }

    fn decrypt_header(
        buf: &mut io::Cursor<BytesMut>,
        header_crypto: &dyn crypto::HeaderKey,
    ) -> Result<PacketNumber, PacketDecodeError> {
        let packet_length = buf.get_ref().len();
        let pn_offset = buf.position() as usize;
        if packet_length < pn_offset + 4 + header_crypto.sample_size() {
            return Err(PacketDecodeError::InvalidHeader(
                "packet too short to extract header protection sample",
            ));
        }

        header_crypto.decrypt(pn_offset, buf.get_mut());

        let len = PacketNumber::decode_len(buf.get_ref()[0]);
        PacketNumber::decode(len, buf)
    }
}

pub(crate) struct Packet {
    pub(crate) header: Header,
    pub(crate) header_data: Bytes,
    pub(crate) payload: BytesMut,
}

impl Packet {
    pub(crate) fn reserved_bits_valid(&self) -> bool {
        let mask = match self.header {
            Header::Short { .. } => SHORT_RESERVED_BITS,
            _ => LONG_RESERVED_BITS,
        };
        self.header_data[0] & mask == 0
    }
}

pub(crate) struct InitialPacket {
    pub(crate) header: InitialHeader,
    pub(crate) header_data: Bytes,
    pub(crate) payload: BytesMut,
}

impl From<InitialPacket> for Packet {
    fn from(x: InitialPacket) -> Self {
        Self {
            header: Header::Initial(x.header),
            header_data: x.header_data,
            payload: x.payload,
        }
    }
}

#[cfg_attr(test, derive(Clone))]
#[derive(Debug)]
pub(crate) enum Header {
    Initial(InitialHeader),
    Long {
        ty: LongType,
        dst_cid: ConnectionId,
        src_cid: ConnectionId,
        number: PacketNumber,
        version: u32,
    },
    Retry {
        dst_cid: ConnectionId,
        src_cid: ConnectionId,
        version: u32,
    },
    Short {
        spin: bool,
        key_phase: bool,
        dst_cid: ConnectionId,
        number: PacketNumber,
    },
    VersionNegotiate {
        random: u8,
        src_cid: ConnectionId,
        dst_cid: ConnectionId,
    },
}

impl Header {
    pub(crate) fn encode(&self, w: &mut Vec<u8>) -> PartialEncode {
        use Header::*;
        let start = w.len();
        match *self {
            Initial(InitialHeader {
                ref dst_cid,
                ref src_cid,
                ref token,
                number,
                version,
            }) => {
                w.write(u8::from(LongHeaderType::Initial) | number.tag());
                w.write(version);
                dst_cid.encode_long(w);
                src_cid.encode_long(w);
                w.write_var(token.len() as u64);
                w.put_slice(token);
                w.write::<u16>(0); // Placeholder for payload length; see `set_payload_length`
                number.encode(w);
                PartialEncode {
                    start,
                    header_len: w.len() - start,
                    pn: Some((number.len(), true)),
                }
            }
            Long {
                ty,
                ref dst_cid,
                ref src_cid,
                number,
                version,
            } => {
                w.write(u8::from(LongHeaderType::Standard(ty)) | number.tag());
                w.write(version);
                dst_cid.encode_long(w);
                src_cid.encode_long(w);
                w.write::<u16>(0); // Placeholder for payload length; see `set_payload_length`
                number.encode(w);
                PartialEncode {
                    start,
                    header_len: w.len() - start,
                    pn: Some((number.len(), true)),
                }
            }
            Retry {
                ref dst_cid,
                ref src_cid,
                version,
            } => {
                w.write(u8::from(LongHeaderType::Retry));
                w.write(version);
                dst_cid.encode_long(w);
                src_cid.encode_long(w);
                PartialEncode {
                    start,
                    header_len: w.len() - start,
                    pn: None,
                }
            }
            Short {
                spin,
                key_phase,
                ref dst_cid,
                number,
            } => {
                w.write(
                    FIXED_BIT
                        | if key_phase { KEY_PHASE_BIT } else { 0 }
                        | if spin { SPIN_BIT } else { 0 }
                        | number.tag(),
                );
                w.put_slice(dst_cid);
                number.encode(w);
                PartialEncode {
                    start,
                    header_len: w.len() - start,
                    pn: Some((number.len(), false)),
                }
            }
            VersionNegotiate {
                ref random,
                ref dst_cid,
                ref src_cid,
            } => {
                w.write(0x80u8 | random);
                w.write::<u32>(0);
                dst_cid.encode_long(w);
                src_cid.encode_long(w);
                PartialEncode {
                    start,
                    header_len: w.len() - start,
                    pn: None,
                }
            }
        }
    }

    /// Whether the packet is encrypted on the wire
    pub(crate) fn is_protected(&self) -> bool {
        !matches!(*self, Self::Retry { .. } | Self::VersionNegotiate { .. })
    }

    pub(crate) fn number(&self) -> Option<PacketNumber> {
        use Header::*;
        Some(match *self {
            Initial(InitialHeader { number, .. }) => number,
            Long { number, .. } => number,
            Short { number, .. } => number,
            _ => {
                return None;
            }
        })
    }

    pub(crate) fn space(&self) -> SpaceId {
        use Header::*;
        match *self {
            Short { .. } => SpaceId::Data,
            Long {
                ty: LongType::ZeroRtt,
                ..
            } => SpaceId::Data,
            Long {
                ty: LongType::Handshake,
                ..
            } => SpaceId::Handshake,
            _ => SpaceId::Initial,
        }
    }

    pub(crate) fn key_phase(&self) -> bool {
        match *self {
            Self::Short { key_phase, .. } => key_phase,
            _ => false,
        }
    }

    pub(crate) fn is_short(&self) -> bool {
        matches!(*self, Self::Short { .. })
    }

    pub(crate) fn is_1rtt(&self) -> bool {
        self.is_short()
    }

    pub(crate) fn is_0rtt(&self) -> bool {
        matches!(
            *self,
            Self::Long {
                ty: LongType::ZeroRtt,
                ..
            }
        )
    }

    pub(crate) fn dst_cid(&self) -> ConnectionId {
        use Header::*;
        match *self {
            Initial(InitialHeader { dst_cid, .. }) => dst_cid,
            Long { dst_cid, .. } => dst_cid,
            Retry { dst_cid, .. } => dst_cid,
            Short { dst_cid, .. } => dst_cid,
            VersionNegotiate { dst_cid, .. } => dst_cid,
        }
    }

    /// Whether the payload of this packet contains QUIC frames
    pub(crate) fn has_frames(&self) -> bool {
        use Header::*;
        match *self {
            Initial(_) => true,
            Long { .. } => true,
            Retry { .. } => false,
            Short { .. } => true,
            VersionNegotiate { .. } => false,
        }
    }
}

pub(crate) struct PartialEncode {
    pub(crate) start: usize,
    pub(crate) header_len: usize,
    // Packet number length, payload length needed
    pn: Option<(usize, bool)>,
}

impl PartialEncode {
    pub(crate) fn finish(
        self,
        buf: &mut [u8],
        header_crypto: &dyn crypto::HeaderKey,
        crypto: Option<(u64, &dyn crypto::PacketKey)>,
    ) {
        let Self { header_len, pn, .. } = self;
        let (pn_len, write_len) = match pn {
            Some((pn_len, write_len)) => (pn_len, write_len),
            None => return,
        };

        let pn_pos = header_len - pn_len;
        if write_len {
            let len = buf.len() - header_len + pn_len;
            assert!(len < 2usize.pow(14)); // Fits in reserved space
            let mut slice = &mut buf[pn_pos - 2..pn_pos];
            slice.put_u16(len as u16 | (0b01 << 14));
        }

        if let Some((number, crypto)) = crypto {
            crypto.encrypt(number, buf, header_len);
        }

        debug_assert!(
            pn_pos + 4 + header_crypto.sample_size() <= buf.len(),
            "insufficient packet padding for header protection sampling"
        );
        header_crypto.encrypt(pn_pos, buf);
    }
}

/// Plain packet header
#[derive(Clone, Debug)]
pub enum ProtectedHeader {
    /// An Initial packet header
    Initial(ProtectedInitialHeader),
    /// A Long packet header, as used during the handshake
    Long {
        /// Type of the Long header packet
        ty: LongType,
        /// Destination Connection ID
        dst_cid: ConnectionId,
        /// Source Connection ID
        src_cid: ConnectionId,
        /// Length of the packet payload
        len: u64,
        /// QUIC version
        version: u32,
    },
    /// A Retry packet header
    Retry {
        /// Destination Connection ID
        dst_cid: ConnectionId,
        /// Source Connection ID
        src_cid: ConnectionId,
        /// QUIC version
        version: u32,
    },
    /// A short packet header, as used during the data phase
    Short {
        /// Spin bit
        spin: bool,
        /// Destination Connection ID
        dst_cid: ConnectionId,
    },
    /// A Version Negotiation packet header
    VersionNegotiate {
        /// Random value
        random: u8,
        /// Destination Connection ID
        dst_cid: ConnectionId,
        /// Source Connection ID
        src_cid: ConnectionId,
    },
}

impl ProtectedHeader {
    fn as_initial(&self) -> Option<&ProtectedInitialHeader> {
        match self {
            Self::Initial(x) => Some(x),
            _ => None,
        }
    }

    /// The destination Connection ID of the packet
    pub fn dst_cid(&self) -> &ConnectionId {
        use ProtectedHeader::*;
        match self {
            Initial(header) => &header.dst_cid,
            Long { dst_cid, .. } => dst_cid,
            Retry { dst_cid, .. } => dst_cid,
            Short { dst_cid, .. } => dst_cid,
            VersionNegotiate { dst_cid, .. } => dst_cid,
        }
    }

    fn payload_len(&self) -> Option<u64> {
        use ProtectedHeader::*;
        match self {
            Initial(ProtectedInitialHeader { len, .. }) | Long { len, .. } => Some(*len),
            _ => None,
        }
    }

    /// Decode a plain header from given buffer, with given [`ConnectionIdParser`].
    pub fn decode(
        buf: &mut io::Cursor<BytesMut>,
        cid_parser: &(impl ConnectionIdParser + ?Sized),
        supported_versions: &[u32],
        grease_quic_bit: bool,
    ) -> Result<Self, PacketDecodeError> {
        let first = buf.get::<u8>()?;
        if !grease_quic_bit && first & FIXED_BIT == 0 {
            return Err(PacketDecodeError::InvalidHeader("fixed bit unset"));
        }
        if first & LONG_HEADER_FORM == 0 {
            let spin = first & SPIN_BIT != 0;

            Ok(Self::Short {
                spin,
                dst_cid: cid_parser.parse(buf)?,
            })
        } else {
            let version = buf.get::<u32>()?;

            let dst_cid = ConnectionId::decode_long(buf)
                .ok_or(PacketDecodeError::InvalidHeader("malformed cid"))?;
            let src_cid = ConnectionId::decode_long(buf)
                .ok_or(PacketDecodeError::InvalidHeader("malformed cid"))?;

            // TODO: Support long CIDs for compatibility with future QUIC versions
            if version == 0 {
                let random = first & !LONG_HEADER_FORM;
                return Ok(Self::VersionNegotiate {
                    random,
                    dst_cid,
                    src_cid,
                });
            }

            if !supported_versions.contains(&version) {
                return Err(PacketDecodeError::UnsupportedVersion {
                    src_cid,
                    dst_cid,
                    version,
                });
            }

            match LongHeaderType::from_byte(first)? {
                LongHeaderType::Initial => {
                    let token_len = buf.get_var()?;
                    let token_start = buf.position() as usize;
                    if token_len > buf.remaining() as u64 {
                        return Err(PacketDecodeError::InvalidHeader("token out of bounds"));
                    }
                    let token_len = token_len as usize;
                    buf.advance(token_len);

                    let len = buf.get_var()?;
                    Ok(Self::Initial(ProtectedInitialHeader {
                        dst_cid,
                        src_cid,
                        token_pos: token_start..token_start + token_len,
                        len,
                        version,
                    }))
                }
                LongHeaderType::Retry => Ok(Self::Retry {
                    dst_cid,
                    src_cid,
                    version,
                }),
                LongHeaderType::Standard(ty) => Ok(Self::Long {
                    ty,
                    dst_cid,
                    src_cid,
                    len: buf.get_var()?,
                    version,
                }),
            }
        }
    }
}

/// Header of an Initial packet, before decryption
#[derive(Clone, Debug)]
pub struct ProtectedInitialHeader {
    /// Destination Connection ID
    pub dst_cid: ConnectionId,
    /// Source Connection ID
    pub src_cid: ConnectionId,
    /// The position of a token in the packet buffer
    pub token_pos: Range<usize>,
    /// Length of the packet payload
    pub len: u64,
    /// QUIC version
    pub version: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct InitialHeader {
    pub(crate) dst_cid: ConnectionId,
    pub(crate) src_cid: ConnectionId,
    pub(crate) token: Bytes,
    pub(crate) number: PacketNumber,
    pub(crate) version: u32,
}

// An encoded packet number
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) enum PacketNumber {
    U8(u8),
    U16(u16),
    U24(u32),
    U32(u32),
}

impl PacketNumber {
    pub(crate) fn new(n: u64, largest_acked: u64) -> Self {
        let range = (n - largest_acked) * 2;
        if range < 1 << 8 {
            Self::U8(n as u8)
        } else if range < 1 << 16 {
            Self::U16(n as u16)
        } else if range < 1 << 24 {
            Self::U24(n as u32)
        } else if range < 1 << 32 {
            Self::U32(n as u32)
        } else {
            panic!("packet number too large to encode")
        }
    }

    pub(crate) fn len(self) -> usize {
        use PacketNumber::*;
        match self {
            U8(_) => 1,
            U16(_) => 2,
            U24(_) => 3,
            U32(_) => 4,
        }
    }

    pub(crate) fn encode<W: BufMut>(self, w: &mut W) {
        use PacketNumber::*;
        match self {
            U8(x) => w.write(x),
            U16(x) => w.write(x),
            U24(x) => w.put_uint(u64::from(x), 3),
            U32(x) => w.write(x),
        }
    }

    pub(crate) fn decode<R: Buf>(len: usize, r: &mut R) -> Result<Self, PacketDecodeError> {
        use PacketNumber::*;
        let pn = match len {
            1 => U8(r.get()?),
            2 => U16(r.get()?),
            3 => U24(r.get_uint(3) as u32),
            4 => U32(r.get()?),
            _ => unreachable!(),
        };
        Ok(pn)
    }

    pub(crate) fn decode_len(tag: u8) -> usize {
        1 + (tag & 0x03) as usize
    }

    fn tag(self) -> u8 {
        use PacketNumber::*;
        match self {
            U8(_) => 0b00,
            U16(_) => 0b01,
            U24(_) => 0b10,
            U32(_) => 0b11,
        }
    }

    pub(crate) fn expand(self, expected: u64) -> u64 {
        // From Appendix A
        use PacketNumber::*;
        let truncated = match self {
            U8(x) => u64::from(x),
            U16(x) => u64::from(x),
            U24(x) => u64::from(x),
            U32(x) => u64::from(x),
        };
        let nbits = self.len() * 8;
        let win = 1 << nbits;
        let hwin = win / 2;
        let mask = win - 1;
        // The incoming packet number should be greater than expected - hwin and less than or equal
        // to expected + hwin
        //
        // This means we can't just strip the trailing bits from expected and add the truncated
        // because that might yield a value outside the window.
        //
        // The following code calculates a candidate value and makes sure it's within the packet
        // number window.
        let candidate = (expected & !mask) | truncated;
        if candidate < (1u64 << 62) - win
            && expected.checked_sub(hwin).is_some_and(|x| candidate <= x)
        {
            candidate + win
        } else if candidate > expected + hwin && candidate > win {
            candidate - win
        } else {
            candidate
        }
    }
}

/// A [`ConnectionIdParser`] implementation that assumes the connection ID is of fixed length
pub struct FixedLengthConnectionIdParser {
    expected_len: usize,
}

impl FixedLengthConnectionIdParser {
    /// Create a new instance of `FixedLengthConnectionIdParser`
    pub fn new(expected_len: usize) -> Self {
        Self { expected_len }
    }
}

impl ConnectionIdParser for FixedLengthConnectionIdParser {
    fn parse(&self, buffer: &mut dyn Buf) -> Result<ConnectionId, PacketDecodeError> {
        (buffer.remaining() >= self.expected_len)
            .then(|| ConnectionId::from_buf(buffer, self.expected_len))
            .ok_or(PacketDecodeError::InvalidHeader("packet too small"))
    }
}

/// Parse connection id in short header packet
pub trait ConnectionIdParser {
    /// Parse a connection id from given buffer
    fn parse(&self, buf: &mut dyn Buf) -> Result<ConnectionId, PacketDecodeError>;
}

/// Long packet type including non-uniform cases
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LongHeaderType {
    Initial,
    Retry,
    Standard(LongType),
}

impl LongHeaderType {
    fn from_byte(b: u8) -> Result<Self, PacketDecodeError> {
        use {LongHeaderType::*, LongType::*};
        debug_assert!(b & LONG_HEADER_FORM != 0, "not a long packet");
        Ok(match (b & 0x30) >> 4 {
            0x0 => Initial,
            0x1 => Standard(ZeroRtt),
            0x2 => Standard(Handshake),
            0x3 => Retry,
            _ => unreachable!(),
        })
    }
}

impl From<LongHeaderType> for u8 {
    fn from(ty: LongHeaderType) -> Self {
        use {LongHeaderType::*, LongType::*};
        match ty {
            Initial => LONG_HEADER_FORM | FIXED_BIT,
            Standard(ZeroRtt) => LONG_HEADER_FORM | FIXED_BIT | (0x1 << 4),
            Standard(Handshake) => LONG_HEADER_FORM | FIXED_BIT | (0x2 << 4),
            Retry => LONG_HEADER_FORM | FIXED_BIT | (0x3 << 4),
        }
    }
}

/// Long packet types with uniform header structure
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LongType {
    /// Handshake packet
    Handshake,
    /// 0-RTT packet
    ZeroRtt,
}

/// Packet decode error
#[derive(Debug, Error, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum PacketDecodeError {
    /// Packet uses a QUIC version that is not supported
    #[error("unsupported version {version:x}")]
    UnsupportedVersion {
        /// Source Connection ID
        src_cid: ConnectionId,
        /// Destination Connection ID
        dst_cid: ConnectionId,
        /// The version that was unsupported
        version: u32,
    },
    /// The packet header is invalid
    #[error("invalid header: {0}")]
    InvalidHeader(&'static str),
}

impl From<coding::UnexpectedEnd> for PacketDecodeError {
    fn from(_: coding::UnexpectedEnd) -> Self {
        Self::InvalidHeader("unexpected end of packet")
    }
}

pub(crate) const LONG_HEADER_FORM: u8 = 0x80;
pub(crate) const FIXED_BIT: u8 = 0x40;
pub(crate) const SPIN_BIT: u8 = 0x20;
const SHORT_RESERVED_BITS: u8 = 0x18;
const LONG_RESERVED_BITS: u8 = 0x0c;
const KEY_PHASE_BIT: u8 = 0x04;

/// Packet number space identifiers
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
pub enum SpaceId {
    /// Unprotected packets, used to bootstrap the handshake
    Initial = 0,
    Handshake = 1,
    /// Application data space, used for 0-RTT and post-handshake/1-RTT packets
    Data = 2,
}

impl SpaceId {
    pub fn iter() -> impl Iterator<Item = Self> {
        [Self::Initial, Self::Handshake, Self::Data].iter().cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_literal::hex;
    use std::io;

    fn check_pn(typed: PacketNumber, encoded: &[u8]) {
        let mut buf = Vec::new();
        typed.encode(&mut buf);
        assert_eq!(&buf[..], encoded);
        let decoded = PacketNumber::decode(typed.len(), &mut io::Cursor::new(&buf)).unwrap();
        assert_eq!(typed, decoded);
    }

    #[test]
    fn roundtrip_packet_numbers() {
        check_pn(PacketNumber::U8(0x7f), &hex!("7f"));
        check_pn(PacketNumber::U16(0x80), &hex!("0080"));
        check_pn(PacketNumber::U16(0x3fff), &hex!("3fff"));
        check_pn(PacketNumber::U32(0x0000_4000), &hex!("0000 4000"));
        check_pn(PacketNumber::U32(0xffff_ffff), &hex!("ffff ffff"));
    }

    #[test]
    fn pn_encode() {
        check_pn(PacketNumber::new(0x10, 0), &hex!("10"));
        check_pn(PacketNumber::new(0x100, 0), &hex!("0100"));
        check_pn(PacketNumber::new(0x10000, 0), &hex!("010000"));
    }

    #[test]
    fn pn_expand_independent_windows() {
        // RFC 9000 A.3. Use wire suffixes directly, independent of PacketNumber::new.
        use PacketNumber::*;
        let limit = 1u64 << 62;
        for (suffix, expected, decoded) in [
            (U8(0xff), 0x101, 0xff),
            (U16(0xfffe), 0x1_0001, 0xfffe),
            (U24(0xff_fffd), 0x100_0001, 0xff_fffd),
            (U32(0xffff_fffc), 0x1_0000_0001, 0xffff_fffc),
            (U8(0xff), 0, 0xff),
            (U8(0), 0x80, 0x100),
            (U8(0x81), 0x101, 0x181),
            (U8(0xff), limit - 1, limit - 1),
            (U8(0), limit - 1, limit - 256),
            (U16(0), limit - 1, limit - 65536),
            (U24(0), limit - 1, limit - (1 << 24)),
            (U32(0), limit - 1, limit - (1 << 32)),
        ] {
            assert_eq!(
                suffix.expand(expected),
                decoded,
                "RFC packet window at {expected}"
            );
        }
    }

    #[test]
    fn pn_expand_roundtrip() {
        for expected in 0..1024 {
            for actual in expected..1024 {
                assert_eq!(actual, PacketNumber::new(actual, expected).expand(expected));
            }
        }
    }

    #[cfg(any(feature = "rustls-aws-lc-rs", feature = "rustls-ring"))]
    #[test]
    fn header_encoding() {
        use crate::crypto::rustls::{initial_keys, initial_suite_from_provider};
        use crate::Side;
        #[cfg(all(feature = "rustls-aws-lc-rs", not(feature = "rustls-ring")))]
        use rustls::crypto::aws_lc_rs::default_provider;
        #[cfg(feature = "rustls-ring")]
        use rustls::crypto::ring::default_provider;
        use rustls::quic::Version;

        let dcid = ConnectionId::new(&hex!("06b858ec6f80452b"));
        let provider = default_provider();

        let suite = initial_suite_from_provider(&std::sync::Arc::new(provider)).unwrap();
        let client = initial_keys(Version::V1, dcid, Side::Client, &suite);
        let mut buf = Vec::new();
        let header = Header::Initial(InitialHeader {
            number: PacketNumber::U8(0),
            src_cid: ConnectionId::new(&[]),
            dst_cid: dcid,
            token: Bytes::new(),
            version: crate::DEFAULT_SUPPORTED_VERSIONS[0],
        });
        let encode = header.encode(&mut buf);
        let header_len = buf.len();
        buf.resize(header_len + 16 + client.packet.local.tag_len(), 0);
        encode.finish(
            &mut buf,
            &*client.header.local,
            Some((0, &*client.packet.local)),
        );

        for byte in &buf {
            print!("{byte:02x}");
        }
        println!();
        assert_eq!(
            buf[..],
            hex!(
                "c8000000010806b858ec6f80452b00004021be
                 3ef50807b84191a196f760a6dad1e9d1c430c48952cba0148250c21c0a6a70e1"
            )[..]
        );

        let server = initial_keys(Version::V1, dcid, Side::Server, &suite);
        let supported_versions = crate::DEFAULT_SUPPORTED_VERSIONS.to_vec();
        let decode = PartialDecode::new(
            buf.as_slice().into(),
            &FixedLengthConnectionIdParser::new(0),
            &supported_versions,
            false,
        )
        .unwrap()
        .0;
        let mut packet = decode.finish(Some(&*server.header.remote)).unwrap();
        assert_eq!(
            packet.header_data[..],
            hex!("c0000000010806b858ec6f80452b0000402100")[..]
        );
        server
            .packet
            .remote
            .decrypt(0, &packet.header_data, &mut packet.payload)
            .unwrap();
        assert_eq!(packet.payload[..], [0; 16]);
        match packet.header {
            Header::Initial(InitialHeader {
                number: PacketNumber::U8(0),
                ..
            }) => {}
            _ => {
                panic!("unexpected header {:?}", packet.header);
            }
        }
    }
}

#[cfg(test)]
mod routed_header_tests {
    use super::*;

    // RFC 9000 §§12.2, 12.3, 17.2–17.3. Literal v1 wire fixtures, independent
    // of Header::encode. Only the packet framing is under test here.
    const BODY: &[u8] = b"0123456789abcdefgh";
    const SHORT: &[u8] = &[0x64, 0xab, 0xcd, 0x13, 0x36];
    const INITIAL: &[u8] = &[
        0xc0, 0, 0, 0, 1, 2, 0xab, 0xcd, 3, 1, 2, 3, 3, 7, 8, 9, 0x40, 20, 0x13, 0x36,
    ];
    const HANDSHAKE: &[u8] = &[
        0xe0, 0, 0, 0, 1, 2, 0xab, 0xcd, 3, 1, 2, 3, 0x40, 20, 0x13, 0x36,
    ];
    const ZERO_RTT: &[u8] = &[
        0xd0, 0, 0, 0, 1, 2, 0xab, 0xcd, 3, 1, 2, 3, 0x40, 20, 0x13, 0x36,
    ];

    fn dst() -> ConnectionId {
        ConnectionId::new(&[0xab, 0xcd])
    }
    fn src() -> ConnectionId {
        ConnectionId::new(&[1, 2, 3])
    }

    // RFC 9001 §5.4. Exercise a masked PN length and key phase, with the
    // minimum sample available at PN offset + 4. No payload crypto required.
    struct Mask(usize);
    impl crypto::HeaderKey for Mask {
        fn decrypt(&self, offset: usize, packet: &mut [u8]) {
            assert_eq!(offset, self.0);
            packet[0] ^= if packet[0] & 0x80 == 0 { 5 } else { 1 };
            packet[offset] ^= 1;
            packet[offset + 1] ^= 2;
        }
        fn encrypt(&self, offset: usize, packet: &mut [u8]) {
            self.decrypt(offset, packet);
        }
        fn sample_size(&self) -> usize {
            16
        }
    }

    fn decode(bytes: &[u8]) -> Result<(PartialDecode, Option<BytesMut>), PacketDecodeError> {
        PartialDecode::new(
            BytesMut::from(bytes),
            &FixedLengthConnectionIdParser::new(2),
            &[1],
            false,
        )
    }

    fn route(
        header: &[u8],
        body: &[u8],
        offset: usize,
        space: Option<SpaceId>,
        zero: bool,
    ) -> PartialDecode {
        let wire = [header, body].concat();
        let (p, rest) = decode(&wire).unwrap();
        assert!(rest.is_none());
        assert_eq!(p.data(), wire);
        assert_eq!(p.len(), wire.len());
        assert_eq!(p.buf.position(), offset as u64);
        assert_eq!(*p.dst_cid(), dst());
        assert_eq!(p.space(), space);
        assert_eq!(p.is_initial(), space == Some(SpaceId::Initial));
        assert_eq!(
            p.initial_header().is_some(),
            space == Some(SpaceId::Initial)
        );
        assert_eq!(p.is_0rtt(), zero, "early data classification");
        let long = header[0] & 0x80 != 0;
        assert_eq!(p.has_long_header(), long);
        assert_eq!(matches!(p.plain_header, RoutedHeader::Extended(_)), long);
        if long && space.is_some() {
            let tail = [SHORT, BODY].concat();
            let (first, rest) = decode(&[wire.as_slice(), &tail].concat()).unwrap();
            assert_eq!(first.data(), wire);
            assert_eq!(first.buf.position(), offset as u64);
            assert_eq!(rest.as_deref(), Some(tail.as_slice()), "coalesced tail");
            assert_eq!(
                first.finish(Some(&Mask(offset))).unwrap().payload.as_ref(),
                body
            );
        }
        p
    }

    fn finish(p: PartialDecode, plain_first: u8, header: &[u8], body: &[u8]) -> Header {
        let protected = p.space().is_some();
        let key = Mask(p.buf.position() as usize);
        let packet = p
            .finish(protected.then_some(&key as &dyn crypto::HeaderKey))
            .unwrap();
        let mut expected = header.to_vec();
        expected[0] = plain_first;
        if protected {
            expected[key.0..].copy_from_slice(&[0x12, 0x34]);
            assert_eq!(packet.header.number(), Some(PacketNumber::U16(0x1234)));
        }
        assert_eq!(packet.header_data.as_ref(), expected);
        assert_eq!(packet.payload.as_ref(), body);
        if let Header::Initial(initial) = &packet.header {
            assert_eq!(initial.token.as_ref(), &[7, 8, 9], "Initial token offset");
        }
        let mut encoded = Vec::new();
        let partial = packet.header.encode(&mut encoded);
        encoded.extend_from_slice(body);
        partial.finish(&mut encoded, &key, None);
        assert_eq!(encoded, [header, body].concat());
        packet.header
    }

    #[test]
    fn initial() {
        let p = route(INITIAL, BODY, 18, Some(SpaceId::Initial), false);
        let h = p.initial_header().unwrap();
        assert_eq!(
            (h.dst_cid, h.src_cid, h.version, h.len),
            (dst(), src(), 1, 20)
        );
        assert_eq!(h.token_pos, 13..16);
        let Header::Initial(h) = finish(p, 0xc1, INITIAL, BODY) else {
            panic!("expected Initial")
        };
        assert_eq!((h.dst_cid, h.src_cid, h.version), (dst(), src(), 1));
    }

    fn check_long(header: &[u8], first: u8, kind: LongType, space: SpaceId) {
        let p = route(header, BODY, 14, Some(space), kind == LongType::ZeroRtt);
        let Some(ProtectedHeader::Long {
            ty,
            dst_cid,
            src_cid,
            version,
            len,
        }) = p.plain_header.extended()
        else {
            panic!("expected protected Long")
        };
        assert_eq!(
            (*ty, *dst_cid, *src_cid, *version, *len),
            (kind, dst(), src(), 1, 20)
        );
        let Header::Long {
            ty,
            dst_cid,
            src_cid,
            version,
            ..
        } = finish(p, first, header, BODY)
        else {
            panic!("expected Long")
        };
        assert_eq!((ty, dst_cid, src_cid, version), (kind, dst(), src(), 1));
    }

    #[test]
    fn handshake() {
        check_long(HANDSHAKE, 0xe1, LongType::Handshake, SpaceId::Handshake);
    }

    #[test]
    fn zero_rtt() {
        check_long(ZERO_RTT, 0xd1, LongType::ZeroRtt, SpaceId::Data);
    }

    #[test]
    fn short() {
        for (wire, plain, expected_spin, phase) in [
            (0x64, 0x61, true, false),
            (0x40, 0x45, false, true),
            (0x60, 0x65, true, true),
            (0x44, 0x41, false, false),
        ] {
            let mut header = SHORT.to_vec();
            header[0] = wire;
            let p = route(&header, BODY, 3, Some(SpaceId::Data), false);
            let RoutedHeader::Short { spin, dst_cid } = &p.plain_header else {
                panic!("expected inline Short")
            };
            assert_eq!((*spin, *dst_cid), (expected_spin, dst()), "inline spin bit");
            let Header::Short {
                spin,
                key_phase,
                dst_cid,
                ..
            } = finish(p, plain, &header, BODY)
            else {
                panic!("expected Short")
            };
            assert_eq!((spin, key_phase, dst_cid), (expected_spin, phase, dst()));
        }
    }

    #[test]
    fn retry() {
        let header = &[0xf0, 0, 0, 0, 1, 2, 0xab, 0xcd, 3, 1, 2, 3];
        let p = route(header, BODY, 12, None, false);
        let Some(ProtectedHeader::Retry {
            dst_cid,
            src_cid,
            version,
        }) = p.plain_header.extended()
        else {
            panic!("expected protected Retry")
        };
        assert_eq!((*dst_cid, *src_cid, *version), (dst(), src(), 1));
        let Header::Retry {
            dst_cid,
            src_cid,
            version,
        } = finish(p, 0xf0, header, BODY)
        else {
            panic!("expected Retry")
        };
        assert_eq!((dst_cid, src_cid, version), (dst(), src(), 1));
    }

    #[test]
    fn version_negotiation() {
        let header = &[0xed, 0, 0, 0, 0, 2, 0xab, 0xcd, 3, 1, 2, 3];
        let versions = &[0, 0, 0, 1, 0x6b, 0x33, 0x43, 0xcf];
        let p = route(header, versions, 12, None, false);
        let Some(ProtectedHeader::VersionNegotiate {
            dst_cid,
            src_cid,
            random,
        }) = p.plain_header.extended()
        else {
            panic!("expected protected VN")
        };
        assert_eq!((*dst_cid, *src_cid, *random), (dst(), src(), 0x6d));
        let Header::VersionNegotiate {
            dst_cid,
            src_cid,
            random,
        } = finish(p, 0xed, header, versions)
        else {
            panic!("expected VN")
        };
        assert_eq!((dst_cid, src_cid, random), (dst(), src(), 0x6d));
    }

    #[test]
    fn invalid_lengths() {
        for header in [INITIAL, HANDSHAKE, ZERO_RTT] {
            let truncated = [header, &BODY[..17]].concat();
            assert_eq!(
                decode(&truncated).unwrap_err(),
                PacketDecodeError::InvalidHeader("packet too short to contain payload length")
            );
            assert!(decode(&header[..header.len() - 3]).is_err());
        }
        // Both eight-byte lengths encode 2^32 + n. Truncating to usize on
        // wasm32 would accept the smaller valid packet or token.
        for (header, n) in [(&HANDSHAKE[..12], 20), (&INITIAL[..12], 3)] {
            let tail = if n == 20 {
                &HANDSHAKE[14..]
            } else {
                &INITIAL[13..]
            };
            assert!(
                decode(&[header, &[0xc0, 0, 0, 1, 0, 0, 0, n], tail, BODY].concat()).is_err(),
                "oversized wire length"
            );
        }
        assert_eq!(
            decode(&INITIAL[..15]).unwrap_err(),
            PacketDecodeError::InvalidHeader("token out of bounds")
        );
        assert!(decode(&SHORT[..2]).is_err());
        assert!(decode(&[0, 0xab, 0xcd]).is_err());
    }

    #[test]
    fn truncated_sample() {
        let (p, _) = decode(&[SHORT, &BODY[..17]].concat()).unwrap();
        assert!(matches!(
            p.finish(Some(&Mask(3))),
            Err(PacketDecodeError::InvalidHeader(
                "packet too short to extract header protection sample"
            ))
        ));
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn event_size() {
        let bytes = std::mem::size_of::<crate::ConnectionEvent>();
        assert!(bytes <= 160, "ConnectionEvent occupies {bytes} bytes");
    }
}

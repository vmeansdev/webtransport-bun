//! WebTransport capsule wire parser and streaming assembler.

use super::*;

/// Outcome of attempting to parse one capsule from the front of a buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapsuleParse {
    /// A recognized capsule was parsed; `consumed` bytes were used.
    Parsed { capsule: Capsule, consumed: usize },
    /// A well-formed capsule of an unrecognized type; skip `consumed` bytes.
    Skipped { consumed: usize },
    /// Not enough bytes yet; feed more and retry.
    Incomplete,
    /// A protocol violation; the CONNECT stream must be reset.
    Error(CapsuleError),
}

/// Parse a single capsule from the front of `buf` without consuming it. The
/// caller advances by `consumed` on `Parsed`/`Skipped`.
pub fn parse_capsule(buf: &[u8]) -> CapsuleParse {
    let Some((kind, n1)) = varint::decode(buf) else {
        return CapsuleParse::Incomplete;
    };
    let Some((len, n2)) = varint::decode(&buf[n1..]) else {
        return CapsuleParse::Incomplete;
    };
    // Bound every capsule we accumulate. Known capsules never exceed this; an
    // unknown capsule claiming more than the cap is treated as hostile.
    if len > MAX_CAPSULE_VALUE_LEN {
        return CapsuleParse::Error(CapsuleError::TooLarge);
    }
    let header = n1 + n2;
    let total = header + len as usize;
    if buf.len() < total {
        return CapsuleParse::Incomplete;
    }
    let value = &buf[header..total];
    match kind {
        CAPSULE_CLOSE_WT_SESSION => match parse_close_value(value) {
            Ok(capsule) => CapsuleParse::Parsed {
                capsule,
                consumed: total,
            },
            Err(e) => CapsuleParse::Error(e),
        },
        CAPSULE_DRAIN_WT_SESSION if !value.is_empty() => {
            CapsuleParse::Error(CapsuleError::DrainPayload)
        }
        CAPSULE_DRAIN_WT_SESSION => CapsuleParse::Parsed {
            capsule: Capsule::Drain,
            consumed: total,
        },
        CAPSULE_WT_MAX_STREAM_DATA | CAPSULE_WT_STREAM_DATA_BLOCKED => CapsuleParse::Parsed {
            capsule: Capsule::PerStreamFlow,
            consumed: total,
        },
        CAPSULE_WT_MAX_DATA => parsed_flow(FlowCapsule::MaxData, value, total),
        CAPSULE_WT_MAX_STREAMS_BIDI => parsed_flow(FlowCapsule::MaxStreamsBidi, value, total),
        CAPSULE_WT_MAX_STREAMS_UNI => parsed_flow(FlowCapsule::MaxStreamsUni, value, total),
        CAPSULE_WT_DATA_BLOCKED => parsed_flow(FlowCapsule::DataBlocked, value, total),
        CAPSULE_WT_STREAMS_BLOCKED_BIDI => {
            parsed_flow(FlowCapsule::StreamsBlockedBidi, value, total)
        }
        CAPSULE_WT_STREAMS_BLOCKED_UNI => parsed_flow(FlowCapsule::StreamsBlockedUni, value, total),
        _ => CapsuleParse::Skipped { consumed: total },
    }
}

fn parsed_flow(kind: FlowCapsule, value: &[u8], consumed: usize) -> CapsuleParse {
    let value = varint::decode(value)
        .filter(|&(_, n)| n == value.len())
        .map(|(v, _)| v);
    CapsuleParse::Parsed {
        capsule: Capsule::Flow { kind, value },
        consumed,
    }
}

fn parse_close_value(value: &[u8]) -> Result<Capsule, CapsuleError> {
    if value.len() < 4 || value.len() > 4 + MAX_REASON_LEN {
        return Err(CapsuleError::CloseLength);
    }
    let code = u32::from_be_bytes([value[0], value[1], value[2], value[3]]);
    let reason = std::str::from_utf8(&value[4..])
        .map_err(|_| CapsuleError::CloseUtf8)?
        .to_string();
    Ok(Capsule::Close { code, reason })
}

/// Bounded accumulator for capsules arriving on the CONNECT stream. DATA-frame
/// payloads are fed in as they are decoded; complete capsules are popped in
/// order. A capsule fragmented across feeds is reassembled here.
#[derive(Debug, Default)]
pub struct CapsuleAssembler {
    buf: Vec<u8>,
    /// Start of the unparsed bytes in `buf`. Parsed capsules are skipped by
    /// advancing this cursor; the consumed prefix is dropped once per `push`
    /// (or for free when everything was consumed), so a payload made of many
    /// tiny capsules costs linear time instead of one memmove per capsule.
    start: usize,
    /// Capsules handled since the last `push`.
    handled: usize,
    /// Set once a `WT_DRAIN_SESSION` has been surfaced for this session.
    drain_reported: bool,
    /// Test-only: bytes memmoved by buffer compaction, so a test can assert the
    /// work done is linear without timing anything.
    #[cfg(test)]
    pub(super) bytes_moved: usize,
}

impl CapsuleAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append DATA-frame payload bytes.
    pub fn push(&mut self, data: &[u8]) {
        self.compact();
        self.handled = 0;
        self.buf.extend_from_slice(data);
    }

    /// Drop the consumed prefix. Moves only the unparsed remainder (at most one
    /// partial capsule), and nothing at all when the buffer was fully consumed.
    fn compact(&mut self) {
        if self.start == 0 {
            return;
        }
        #[cfg(test)]
        {
            self.bytes_moved += self.buf.len() - self.start;
        }
        self.buf.drain(..self.start);
        self.start = 0;
    }

    /// Record a `WT_DRAIN_SESSION` and report whether it is the first one. The
    /// session is draining or it is not, so only the first is worth an event.
    pub fn note_drain(&mut self) -> bool {
        !std::mem::replace(&mut self.drain_reported, true)
    }

    /// Bytes currently buffered awaiting more input.
    pub fn buffered(&self) -> usize {
        self.buf.len() - self.start
    }

    fn consume(&mut self, consumed: usize) -> Result<(), CapsuleError> {
        if self.handled == MAX_CAPSULES_PER_PUSH {
            return Err(CapsuleError::TooMany);
        }
        self.handled += 1;
        self.start += consumed;
        if self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        }
        Ok(())
    }

    /// Pop the next complete capsule, if any. Returns:
    /// * `Ok(Some(capsule))` for a recognized capsule (unknown types are
    ///   silently skipped, matching the native receiver),
    /// * `Ok(None)` when more bytes are needed,
    /// * `Err(_)` on a protocol violation, including more than
    ///   [`MAX_CAPSULES_PER_PUSH`] capsules in one push (reset the CONNECT
    ///   stream).
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<Capsule>, CapsuleError> {
        loop {
            match parse_capsule(&self.buf[self.start..]) {
                CapsuleParse::Parsed { capsule, consumed } => {
                    self.consume(consumed)?;
                    return Ok(Some(capsule));
                }
                CapsuleParse::Skipped { consumed } => {
                    self.consume(consumed)?;
                    // Keep scanning for a capsule we care about.
                    continue;
                }
                CapsuleParse::Incomplete => return Ok(None),
                CapsuleParse::Error(e) => return Err(e),
            }
        }
    }
}

//! Length-prefixed stream deframing for native stream sinks.

/// Why a peer's frame header cannot be cut. Every variant is a wire fault
/// that ends the stream with `E_SINK_FRAME_FAULT`; `Display` gives the
/// detailed text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameFault {
    ShorterThanHeader { claimed: u64, header: usize },
    Overflow { claimed: u64 },
    TooLarge { total: u64, max: usize },
    Invalid { total: u64 },
}

impl std::fmt::Display for FrameFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::ShorterThanHeader { claimed, header } => write!(
                f,
                "E_SINK_FRAME_FAULT: claimed length {claimed} is shorter than the {header} byte header"
            ),
            Self::Overflow { claimed } => write!(
                f,
                "E_SINK_FRAME_FAULT: claimed length {claimed} overflows the frame size"
            ),
            Self::TooLarge { total, max } => write!(
                f,
                "E_SINK_FRAME_FAULT: frame of {total} bytes exceeds maxFrameBytes {max}"
            ),
            Self::Invalid { total } => write!(
                f,
                "E_SINK_FRAME_FAULT: frame of {total} bytes is not a valid frame size"
            ),
        }
    }
}

/// Declarative length-prefix framing (RFC §3 `StreamSinkFraming`). Validated
/// once at open; the deframer then cuts MESSAGE records out of the raw chunk
/// stream.
#[derive(Debug, Clone)]
pub struct FramingConfig {
    pub header_bytes: usize,
    pub length_offset: usize,
    pub length_width: usize,
    pub little_endian: bool,
    pub length_includes_header: bool,
    pub max_frame_bytes: usize,
}

impl FramingConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=64).contains(&self.header_bytes) {
            return Err("E_SINK_BAD_OPTIONS: framing headerBytes must be 1..=64".to_string());
        }
        if !matches!(self.length_width, 1 | 2 | 4 | 8) {
            return Err(
                "E_SINK_BAD_OPTIONS: framing lengthWidth must be 1, 2, 4, or 8".to_string(),
            );
        }
        if self.length_offset.saturating_add(self.length_width) > self.header_bytes {
            return Err(
                "E_SINK_BAD_OPTIONS: framing length field does not fit in the header".to_string(),
            );
        }
        if self.max_frame_bytes < self.header_bytes {
            return Err(
                "E_SINK_BAD_OPTIONS: framing maxFrameBytes is smaller than the header".to_string(),
            );
        }
        Ok(())
    }

    /// Total frame length claimed by a complete header, or the wire fault
    /// that disqualifies it.
    pub(super) fn frame_len(&self, header: &[u8]) -> Result<usize, FrameFault> {
        let raw = &header[self.length_offset..self.length_offset + self.length_width];
        let mut value: u64 = 0;
        if self.little_endian {
            for (i, b) in raw.iter().enumerate() {
                value |= (*b as u64) << (8 * i);
            }
        } else {
            for b in raw {
                value = (value << 8) | *b as u64;
            }
        }
        // All arithmetic stays in u64: `value` is peer-controlled and a
        // usize sum can wrap (to a tiny or zero total) before the cap check.
        let header = self.header_bytes as u64;
        let total: u64 = if self.length_includes_header {
            if value < header {
                return Err(FrameFault::ShorterThanHeader {
                    claimed: value,
                    header: self.header_bytes,
                });
            }
            value
        } else {
            header
                .checked_add(value)
                .ok_or(FrameFault::Overflow { claimed: value })?
        };
        if total > self.max_frame_bytes as u64 {
            return Err(FrameFault::TooLarge {
                total,
                max: self.max_frame_bytes,
            });
        }
        // Never hand the frame loops a total that cannot advance them.
        match usize::try_from(total) {
            Ok(total) if total >= self.header_bytes => Ok(total),
            _ => Err(FrameFault::Invalid { total }),
        }
    }
}

/// Incremental deframer. Whole frames inside a pushed chunk are sliced out of
/// that chunk; only frames split across chunk boundaries stage bytes.
pub struct Deframer {
    config: FramingConfig,
    staging: Vec<u8>,
}

impl Deframer {
    pub fn new(config: FramingConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            config,
            staging: Vec::new(),
        })
    }

    pub fn pending_bytes(&self) -> usize {
        self.staging.len()
    }

    /// Feed one chunk. Completed frames (header included) come back in
    /// order as owned `Bytes`: zero-copy slices of `chunk` for frames wholly
    /// inside it, copies only for frames staged across chunk boundaries.
    /// Owned frames let the caller `await` between frames, which the
    /// block-mode ring push needs. On a wire fault the frames completed
    /// before it stay in `out`; the deframer must not be fed again.
    pub fn push_bytes(
        &mut self,
        chunk: &bytes::Bytes,
        out: &mut Vec<bytes::Bytes>,
    ) -> Result<(), FrameFault> {
        let mut cursor = 0usize;
        // Complete the staged partial frame first.
        while !self.staging.is_empty() {
            let rest = &chunk[cursor..];
            if self.staging.len() < self.config.header_bytes {
                let want = self.config.header_bytes - self.staging.len();
                let take = want.min(rest.len());
                self.staging.extend_from_slice(&rest[..take]);
                cursor += take;
                if self.staging.len() < self.config.header_bytes {
                    return Ok(());
                }
                continue;
            }
            let total = self
                .config
                .frame_len(&self.staging[..self.config.header_bytes])?;
            let want = total.saturating_sub(self.staging.len());
            let take = want.min(rest.len());
            self.staging.extend_from_slice(&rest[..take]);
            cursor += take;
            if self.staging.len() < total {
                return Ok(());
            }
            out.push(bytes::Bytes::from(std::mem::take(&mut self.staging)));
        }
        // Whole frames slice the refcounted chunk without copying.
        loop {
            let rest = &chunk[cursor..];
            if rest.len() < self.config.header_bytes {
                break;
            }
            let total = self.config.frame_len(&rest[..self.config.header_bytes])?;
            if rest.len() < total {
                break;
            }
            out.push(chunk.slice(cursor..cursor + total));
            cursor += total;
        }
        if cursor < chunk.len() {
            self.staging.extend_from_slice(&chunk[cursor..]);
        }
        Ok(())
    }
}

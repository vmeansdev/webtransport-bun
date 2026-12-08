//! Datagram reflector rule compilation and packet mutation.

use super::*;

#[napi(object)]
pub struct ReflectorMatchInput {
    pub offset: u32,
    pub bytes: Vec<u8>,
}

/// One rewrite. `op` selects which of the optional fields are read:
/// `copy` uses `from`, `to`, `length`; `nowNs` and `holdNs` use `at`;
/// `zero` uses `at`, `length`; `set` uses `at`, `value`.
#[napi(object)]
pub struct ReflectorOpInput {
    pub op: String,
    pub at: Option<u32>,
    pub from: Option<u32>,
    pub to: Option<u32>,
    pub length: Option<u32>,
    pub value: Option<u32>,
}

#[napi(object)]
pub struct DatagramReflectorRuleInput {
    pub min_length: u32,
    pub reply_length: u32,
    pub matches: Vec<ReflectorMatchInput>,
    pub rewrite: Vec<ReflectorOpInput>,
}

#[derive(Debug)]
pub enum RuleError {
    /// Wrong shape: unknown op, missing field, empty or oversized lists.
    Shape(String),
    /// Right shape, out-of-bound offsets, lengths, or values.
    Range(String),
}

impl RuleError {
    pub fn message(&self) -> &str {
        match self {
            RuleError::Shape(m) | RuleError::Range(m) => m,
        }
    }
}

#[derive(Debug, Clone)]
enum Op {
    Copy {
        from: usize,
        to: usize,
        length: usize,
    },
    NowNs {
        at: usize,
    },
    HoldNs {
        at: usize,
    },
    Zero {
        at: usize,
        length: usize,
    },
    Set {
        at: usize,
        value: u8,
    },
}

#[derive(Debug, Clone)]
struct Match {
    offset: usize,
    bytes: Vec<u8>,
}

/// A rule whose every offset has been checked against `reply_length` and
/// `min_length`, so `matches` and `apply` index without bounds checks.
#[derive(Debug, Clone)]
pub struct CompiledRule {
    min_length: usize,
    reply_length: usize,
    matches: Vec<Match>,
    ops: Vec<Op>,
}

fn range_in(
    label: &str,
    start: u32,
    length: u32,
    bound: usize,
) -> Result<(usize, usize), RuleError> {
    let start = start as usize;
    let length = length as usize;
    if length == 0 {
        return Err(RuleError::Range(format!(
            "{label} length must be at least 1"
        )));
    }
    match start.checked_add(length) {
        Some(end) if end <= bound => Ok((start, length)),
        _ => Err(RuleError::Range(format!(
            "{label} range {start}..{} exceeds {bound}",
            start.saturating_add(length)
        ))),
    }
}

fn required(field: Option<u32>, op: &str, name: &str) -> Result<u32, RuleError> {
    field.ok_or_else(|| RuleError::Shape(format!("op {op} requires {name}")))
}

pub fn compile(input: &DatagramReflectorRuleInput) -> Result<CompiledRule, RuleError> {
    if input.reply_length == 0 {
        return Err(RuleError::Range(
            "replyLength must be at least 1".to_string(),
        ));
    }
    if input.reply_length > input.min_length {
        return Err(RuleError::Range(
            "replyLength must not exceed minLength".to_string(),
        ));
    }
    if input.min_length > MAX_REPLY_LENGTH {
        return Err(RuleError::Range(format!(
            "minLength must not exceed {MAX_REPLY_LENGTH}"
        )));
    }
    if input.matches.is_empty() || input.matches.len() > MAX_MATCHES {
        return Err(RuleError::Shape(format!(
            "match needs 1..={MAX_MATCHES} entries"
        )));
    }
    if input.rewrite.len() > MAX_OPS {
        return Err(RuleError::Shape(format!(
            "rewrite allows at most {MAX_OPS} ops"
        )));
    }
    let min_length = input.min_length as usize;
    let reply_length = input.reply_length as usize;
    let mut matches = Vec::with_capacity(input.matches.len());
    for m in &input.matches {
        let (offset, _) = range_in("match", m.offset, m.bytes.len() as u32, min_length)?;
        matches.push(Match {
            offset,
            bytes: m.bytes.clone(),
        });
    }
    let mut ops = Vec::with_capacity(input.rewrite.len());
    for op in &input.rewrite {
        let compiled = match op.op.as_str() {
            "copy" => {
                let length = required(op.length, "copy", "length")?;
                let (from, _) = range_in(
                    "copy.from",
                    required(op.from, "copy", "from")?,
                    length,
                    reply_length,
                )?;
                let (to, length) = range_in(
                    "copy.to",
                    required(op.to, "copy", "to")?,
                    length,
                    reply_length,
                )?;
                Op::Copy { from, to, length }
            }
            "nowNs" => {
                let (at, _) = range_in("nowNs", required(op.at, "nowNs", "at")?, 8, reply_length)?;
                Op::NowNs { at }
            }
            "holdNs" => {
                let (at, _) =
                    range_in("holdNs", required(op.at, "holdNs", "at")?, 8, reply_length)?;
                Op::HoldNs { at }
            }
            "zero" => {
                let (at, length) = range_in(
                    "zero",
                    required(op.at, "zero", "at")?,
                    required(op.length, "zero", "length")?,
                    reply_length,
                )?;
                Op::Zero { at, length }
            }
            "set" => {
                let value = required(op.value, "set", "value")?;
                if value > 255 {
                    return Err(RuleError::Range("set.value must be 0..=255".to_string()));
                }
                let (at, _) = range_in("set", required(op.at, "set", "at")?, 1, reply_length)?;
                Op::Set {
                    at,
                    value: value as u8,
                }
            }
            other => return Err(RuleError::Shape(format!("unknown op {other}"))),
        };
        ops.push(compiled);
    }
    Ok(CompiledRule {
        min_length,
        reply_length,
        matches,
        ops,
    })
}

impl CompiledRule {
    pub fn reply_length(&self) -> usize {
        self.reply_length
    }

    pub fn matches(&self, datagram: &[u8]) -> bool {
        if datagram.len() < self.min_length {
            return false;
        }
        self.matches
            .iter()
            .all(|m| &datagram[m.offset..m.offset + m.bytes.len()] == m.bytes.as_slice())
    }

    /// Build the reply: the datagram's first `reply_length` bytes with the ops
    /// applied in order. The caller guarantees `matches` returned true.
    pub fn apply(&self, datagram: &[u8], now_ns: u64, hold_ns: u64) -> Vec<u8> {
        let mut reply = datagram[..self.reply_length].to_vec();
        for op in &self.ops {
            match *op {
                Op::Copy { from, to, length } => reply.copy_within(from..from + length, to),
                Op::NowNs { at } => reply[at..at + 8].copy_from_slice(&now_ns.to_le_bytes()),
                Op::HoldNs { at } => reply[at..at + 8].copy_from_slice(&hold_ns.to_le_bytes()),
                Op::Zero { at, length } => reply[at..at + length].fill(0),
                Op::Set { at, value } => reply[at] = value,
            }
        }
        reply
    }
}

/// Monotonic nanoseconds since this process's reflector origin, which is
/// established no later than the first `set_rule`. The client never compares
/// this clock with its own; it is written for the peer's one-way estimates and
/// must only be monotonic. Anchoring the origin at rule installation rather
/// than at the first reflected datagram keeps the very first reply from
/// carrying a zero instant.
pub fn monotonic_ns() -> u64 {
    static ORIGIN: OnceLock<std::time::Instant> = OnceLock::new();
    let origin = ORIGIN.get_or_init(std::time::Instant::now);
    origin.elapsed().as_nanos().min(u64::MAX as u128) as u64
}

pub fn reason_for(
    error: &wtransport::error::SendDatagramError,
) -> crate::server_metrics::ReflectSendErrorReason {
    use crate::server_metrics::ReflectSendErrorReason as R;
    match error {
        wtransport::error::SendDatagramError::NotConnected => R::NotConnected,
        wtransport::error::SendDatagramError::UnsupportedByPeer => R::UnsupportedByPeer,
        wtransport::error::SendDatagramError::TooLarge => R::TooLarge,
    }
}

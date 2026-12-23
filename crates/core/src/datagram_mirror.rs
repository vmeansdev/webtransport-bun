//! One payload, many sessions: the cap, the failure-code enum and the
//! reject-free envelope the mirror send hands back.
//!
//! The registry work lives in `session_registry.rs` and the per-target send in
//! `session.rs`; what is here is the vocabulary, so the cap cannot drift and a
//! failure code cannot mean two things on the two sides of the boundary.
//!
//! The envelope is a **set**, not a prefix. `send_datagram_batch` reports
//! `{sent: k}` because element `k+1` of one session's batch genuinely cannot go
//! out before element `k`; a target list has no such ordering. Subscriber 4
//! being gone says nothing about subscriber 5, so every target is attempted
//! independently and the envelope names the ones that failed.

/// Largest target list one mirror call may carry.
///
/// Not `DATAGRAM_BATCH_MAX`: that cap bounds payload memory held outside the
/// queue's byte reservation, and a mirror holds one payload whatever `N` is.
/// This one bounds **time**. The call is synchronous, so it stalls the JS
/// thread for its whole duration; at the worst measured per-target cost of the
/// shipped target shape (90 ns, `tools/bench/mirror-send/RUNS.md`) a 1 ms stall
/// budget — ~20% of G2's p99 ≤ 5 ms ingest bound, which is where a stalled
/// emitter would surface, and in the wrong place — allows 11,111 targets.
///
/// `packages/webtransport/src/native/datagrams/datagram-mirror.ts` holds the only other copy and
/// `packages/webtransport/test/native/datagrams/native-datagram-mirror.test.ts` asserts the two
/// agree and that no third has appeared.
pub const DATAGRAM_MIRROR_MAX: u32 = 10_000;

/// Why one target did not take the payload.
///
/// A `u8` rather than a string: at 10,000 targets a per-failure string is
/// 10,000 allocations to say what four values say, and the whole point of the
/// failures-only envelope is that its cost is proportional to what went wrong.
/// The TypeScript decode table in `datagram-mirror.ts` is asserted exhaustive
/// against this list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MirrorFailure {
    /// Target is not in this server's registry: unknown, already reaped, or
    /// owned by another server in this process. From this server's point of
    /// view those are the same thing.
    SessionClosed = 1,
    /// Payload is larger than the target's `maxDatagramSize`, or quinn refused
    /// the send outright. Permanent for this payload.
    QueueFull = 2,
    /// The target had no queued-byte budget at this instant, or a parked send
    /// to it is still waiting (the mirror never overtakes one). The mirror
    /// never waits (design M3), so this is where backpressure lands; the
    /// caller's remedy is `session.sendDatagram()` on just these targets.
    WouldBlock = 3,
    /// The caller handed over more than `DATAGRAM_MIRROR_MAX` targets and this
    /// index is past the cap. Unreachable through the TypeScript wrapper, which
    /// throws `RangeError` before crossing; a raw-addon caller gets the tail
    /// named rather than silently dropped.
    TooManyTargets = 4,
}

impl MirrorFailure {
    /// The wire value for a target's refusal on the send path.
    pub(crate) fn from_refusal(refusal: crate::session::SendRefusal) -> Self {
        use crate::session::SendRefusal;
        match refusal {
            SendRefusal::SessionClosed => Self::SessionClosed,
            SendRefusal::WouldBlock => Self::WouldBlock,
            SendRefusal::QueueFull => Self::QueueFull,
        }
    }
}

/// Outcome of one mirror call. Never a rejection for a transport condition:
/// `sent + failed.len() == targets.len()` always holds.
///
/// `failed` carries indices into the caller's target list and `codes` is
/// parallel to it. Both are empty in the healthy case, which is the property
/// bought over a per-target array: a 10,000-subscriber broadcast where nothing
/// went wrong allocates nothing to say so.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct MirrorOutcome {
    pub sent: usize,
    pub failed: Vec<u32>,
    pub codes: Vec<u8>,
}

impl MirrorFailure {
    pub fn from_wire(code: u8) -> Self {
        match code {
            1 => Self::SessionClosed,
            2 => Self::QueueFull,
            3 => Self::WouldBlock,
            _ => Self::TooManyTargets,
        }
    }
}

impl MirrorOutcome {
    /// The targets that did not take the payload, by index, and why.
    pub fn failures(&self) -> impl Iterator<Item = (usize, MirrorFailure)> + '_ {
        let codes = self
            .codes
            .iter()
            .map(|code| MirrorFailure::from_wire(*code));
        self.failed.iter().map(|index| *index as usize).zip(codes)
    }

    fn record(&mut self, index: usize, failure: MirrorFailure) {
        self.failed.push(index as u32);
        self.codes.push(failure as u8);
    }
}

/// How much of a caller's target list one call may attempt, and how many
/// indices past it have to be reported rather than dropped.
pub(crate) fn split_at_cap(len: usize) -> usize {
    len.min(DATAGRAM_MIRROR_MAX as usize)
}

/// Fan one payload out over `targets`, attempting every one of them.
///
/// `send_one` says whether the target took the payload. It is called exactly once per in-cap target, in list order,
/// with no wait between them — the loop is the whole call.
pub(crate) fn fan_out<F>(targets_len: usize, mut send_one: F) -> MirrorOutcome
where
    F: FnMut(usize) -> std::result::Result<(), crate::session::SendRefusal>,
{
    let take = split_at_cap(targets_len);
    let mut outcome = MirrorOutcome::default();
    for index in 0..take {
        match send_one(index) {
            Ok(()) => outcome.sent += 1,
            Err(refusal) => outcome.record(index, MirrorFailure::from_refusal(refusal)),
        }
    }
    for index in take..targets_len {
        outcome.record(index, MirrorFailure::TooManyTargets);
    }
    debug_assert_eq!(outcome.sent + outcome.failed.len(), targets_len);
    outcome
}

#[cfg(test)]
#[path = "datagram_mirror_tests.rs"]
mod tests;

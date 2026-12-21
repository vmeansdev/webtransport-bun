//! Send side of WebTransport session flow control for ONE session: what the
//! peer currently lets us do. Pure bookkeeping, no quinn or endpoint types.
//!
//! Three independent dimensions: bidirectional streams and unidirectional
//! streams (cumulative counts we opened) and data (cumulative stream body bytes
//! we wrote). A dimension is unlimited until a limit exists for it.
//!
//! Why per dimension and "unlimited until told otherwise": Safari 26 runs
//! session flow control but sends only `WT_MAX_STREAMS` credit (and updates it);
//! it never sends `WT_MAX_DATA`, and its SETTINGS announce a data window of
//! 8 MiB that it does not enforce. Treating one capsule as limiting everything,
//! or reading the SETTINGS as a hard data limit, would stall a 24 MiB transfer.
//! Only a peer that is truly multi-session (see [`InitialLimits`]) starts
//! limited.

use crate::capsule::FlowCapsule;
use crate::governor::StreamKind;

/// Largest value a `WT_MAX_STREAMS` capsule may carry (2^60).
const MAX_STREAMS_LIMIT: u64 = 1 << 60;

/// Limits that apply from the start of a session. The caller supplies them only
/// for a true multi-session peer, whose `WT_INITIAL_MAX_*` SETTINGS are
/// authoritative; for every other peer the dimensions start unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitialLimits {
    pub streams_bidi: u64,
    pub streams_uni: u64,
    pub data: u64,
}

/// A peer flow-control violation; the session must be aborted with
/// `WT_FLOW_CONTROL_ERROR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowViolation {
    /// A `WT_MAX_*` capsule lowered a limit the peer had already given.
    LimitDecreased,
    /// A `WT_MAX_STREAMS` value above 2^60.
    StreamLimitTooLarge,
    /// A `WT_MAX_*` capsule whose value is not exactly one varint.
    Malformed,
}

impl FlowViolation {
    /// Short text for the session-close reason.
    pub fn detail(&self) -> &'static str {
        match self {
            Self::LimitDecreased => "flow-control limit decreased",
            Self::StreamLimitTooLarge => "WT_MAX_STREAMS above 2^60",
            Self::Malformed => "malformed flow-control capsule",
        }
    }
}

/// What the peer lets us send on one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendFlow {
    bidi_limit: Option<u64>,
    uni_limit: Option<u64>,
    data_limit: Option<u64>,
    bidi_opened: u64,
    uni_opened: u64,
    written: u64,
}

impl SendFlow {
    /// `None`: all three dimensions start unlimited. `Some`: all three start
    /// limited at the given values.
    pub fn new(initial: Option<InitialLimits>) -> Self {
        Self {
            bidi_limit: initial.map(|i| i.streams_bidi),
            uni_limit: initial.map(|i| i.streams_uni),
            data_limit: initial.map(|i| i.data),
            bidi_opened: 0,
            uni_opened: 0,
            written: 0,
        }
    }

    /// Apply a peer capsule. A `WT_MAX_*` value may only grow a limit; the first
    /// one for a dimension is the moment it becomes limited. `*_BLOCKED`
    /// capsules describe the peer's own blocking and have no effect here.
    pub fn on_capsule(
        &mut self,
        kind: FlowCapsule,
        value: Option<u64>,
    ) -> Result<(), FlowViolation> {
        let (limit, cap) = match kind {
            FlowCapsule::MaxStreamsBidi => (&mut self.bidi_limit, Some(MAX_STREAMS_LIMIT)),
            FlowCapsule::MaxStreamsUni => (&mut self.uni_limit, Some(MAX_STREAMS_LIMIT)),
            FlowCapsule::MaxData => (&mut self.data_limit, None),
            FlowCapsule::DataBlocked
            | FlowCapsule::StreamsBlockedBidi
            | FlowCapsule::StreamsBlockedUni => return Ok(()),
        };
        let v = value.ok_or(FlowViolation::Malformed)?;
        if cap.is_some_and(|cap| v > cap) {
            return Err(FlowViolation::StreamLimitTooLarge);
        }
        match *limit {
            Some(l) if v < l => Err(FlowViolation::LimitDecreased),
            Some(l) if v == l => Ok(()),
            _ => {
                *limit = Some(v);
                Ok(())
            }
        }
    }

    /// Apply the peer's initial limits that arrived after the session was
    /// created: each dimension that has no limit yet takes the initial value; a
    /// dimension a capsule already limited is left alone. Counters are kept.
    pub fn adopt_initial(&mut self, initial: InitialLimits) {
        self.bidi_limit.get_or_insert(initial.streams_bidi);
        self.uni_limit.get_or_insert(initial.streams_uni);
        self.data_limit.get_or_insert(initial.data);
    }

    /// Whether the peer's limit lets us open one more stream of this kind.
    pub fn may_open(&self, kind: StreamKind) -> bool {
        let (limit, opened) = match kind {
            StreamKind::Bidi => (self.bidi_limit, self.bidi_opened),
            StreamKind::Uni => (self.uni_limit, self.uni_opened),
        };
        limit.is_none_or(|l| opened < l)
    }

    /// Count a stream we opened.
    pub fn note_opened(&mut self, kind: StreamKind) {
        let n = match kind {
            StreamKind::Bidi => &mut self.bidi_opened,
            StreamKind::Uni => &mut self.uni_opened,
        };
        *n = n.saturating_add(1);
    }

    /// How many of `want` body bytes may be written now.
    pub fn writable(&self, want: usize) -> usize {
        match self.data_limit {
            None => want,
            Some(l) => {
                let credit = l.saturating_sub(self.written);
                want.min(usize::try_from(credit).unwrap_or(usize::MAX))
            }
        }
    }

    /// Count stream body bytes that were written.
    pub fn note_written(&mut self, n: usize) {
        self.written = self.written.saturating_add(n as u64);
    }

    pub fn streams_bidi_limit(&self) -> Option<u64> {
        self.bidi_limit
    }

    pub fn streams_uni_limit(&self) -> Option<u64> {
        self.uni_limit
    }

    pub fn data_limit(&self) -> Option<u64> {
        self.data_limit
    }

    pub fn bidi_opened(&self) -> u64 {
        self.bidi_opened
    }

    pub fn uni_opened(&self) -> u64 {
        self.uni_opened
    }

    pub fn written(&self) -> u64 {
        self.written
    }
}

/// What WE grant the peer on one session: a cumulative stream limit per type,
/// replenished as the peer's streams are released. Pure counters.
///
/// The limit we advertise is always `released + window` (clamped to 2^60) once
/// enough of the window has been consumed; it never decreases. A window of 0
/// grants nothing and never becomes due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecvFlow {
    bidi: RecvStreams,
    uni: RecvStreams,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecvStreams {
    window: u64,
    advertised: u64,
    opened: u64,
    released: u64,
}

impl RecvStreams {
    fn new(window: u64) -> Self {
        let window = window.min(MAX_STREAMS_LIMIT);
        Self {
            window,
            advertised: window,
            opened: 0,
            released: 0,
        }
    }

    fn candidate(&self) -> u64 {
        self.released
            .saturating_add(self.window)
            .min(MAX_STREAMS_LIMIT)
            .max(self.advertised)
    }

    fn is_due(&self) -> bool {
        // A zero window admits nothing; releasing a stream the peer opened
        // anyway must not turn into credit.
        if self.window == 0 {
            return false;
        }
        let remaining = self.advertised.saturating_sub(self.opened);
        remaining.saturating_mul(2) <= self.window && self.candidate() > self.advertised
    }
}

impl RecvFlow {
    /// `bidi_window` and `uni_window` are clamped to 2^60. The first advertised
    /// limit of each type equals its window.
    pub fn new(bidi_window: u64, uni_window: u64) -> Self {
        Self {
            bidi: RecvStreams::new(bidi_window),
            uni: RecvStreams::new(uni_window),
        }
    }

    fn of(&self, kind: StreamKind) -> &RecvStreams {
        match kind {
            StreamKind::Bidi => &self.bidi,
            StreamKind::Uni => &self.uni,
        }
    }

    fn of_mut(&mut self, kind: StreamKind) -> &mut RecvStreams {
        match kind {
            StreamKind::Bidi => &mut self.bidi,
            StreamKind::Uni => &mut self.uni,
        }
    }

    /// Count one peer-initiated stream. Returns whether it is within the limit
    /// we advertised (`false`: the peer ran past its credit). The stream is
    /// counted either way.
    pub fn note_peer_opened(&mut self, kind: StreamKind) -> bool {
        let t = self.of_mut(kind);
        t.opened = t.opened.saturating_add(1);
        t.opened <= t.advertised
    }

    /// One counted stream is finished from our side. Never exceeds `opened`.
    pub fn note_released(&mut self, kind: StreamKind) {
        let t = self.of_mut(kind);
        if t.released < t.opened {
            t.released += 1;
        }
    }

    /// A new limit for this type if one is due; records it as advertised, so a
    /// second call without further releases returns `None`.
    pub fn take_due_grant(&mut self, kind: StreamKind) -> Option<u64> {
        let t = self.of_mut(kind);
        if !t.is_due() {
            return None;
        }
        t.advertised = t.candidate();
        Some(t.advertised)
    }

    pub fn advertised(&self, kind: StreamKind) -> u64 {
        self.of(kind).advertised
    }

    pub fn opened(&self, kind: StreamKind) -> u64 {
        self.of(kind).opened
    }

    pub fn released(&self, kind: StreamKind) -> u64 {
        self.of(kind).released
    }
}

#[cfg(test)]
#[path = "flow_control_tests.rs"]
mod tests;

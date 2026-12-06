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
    pub fn may_open(&self, bidi: bool) -> bool {
        let (limit, opened) = if bidi {
            (self.bidi_limit, self.bidi_opened)
        } else {
            (self.uni_limit, self.uni_opened)
        };
        limit.is_none_or(|l| opened < l)
    }

    /// Count a stream we opened.
    pub fn note_opened(&mut self, bidi: bool) {
        let n = if bidi {
            &mut self.bidi_opened
        } else {
            &mut self.uni_opened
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

    fn of(&self, bidi: bool) -> &RecvStreams {
        if bidi {
            &self.bidi
        } else {
            &self.uni
        }
    }

    fn of_mut(&mut self, bidi: bool) -> &mut RecvStreams {
        if bidi {
            &mut self.bidi
        } else {
            &mut self.uni
        }
    }

    /// Count one peer-initiated stream. Returns whether it is within the limit
    /// we advertised (`false`: the peer ran past its credit). The stream is
    /// counted either way.
    pub fn note_peer_opened(&mut self, bidi: bool) -> bool {
        let t = self.of_mut(bidi);
        t.opened = t.opened.saturating_add(1);
        t.opened <= t.advertised
    }

    /// One counted stream is finished from our side. Never exceeds `opened`.
    pub fn note_released(&mut self, bidi: bool) {
        let t = self.of_mut(bidi);
        if t.released < t.opened {
            t.released += 1;
        }
    }

    /// A new limit for this type if one is due; records it as advertised, so a
    /// second call without further releases returns `None`.
    pub fn take_due_grant(&mut self, bidi: bool) -> Option<u64> {
        let t = self.of_mut(bidi);
        if !t.is_due() {
            return None;
        }
        t.advertised = t.candidate();
        Some(t.advertised)
    }

    pub fn advertised(&self, bidi: bool) -> u64 {
        self.of(bidi).advertised
    }

    pub fn opened(&self, bidi: bool) -> u64 {
        self.of(bidi).opened
    }

    pub fn released(&self, bidi: bool) -> u64 {
        self.of(bidi).released
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capsule::FlowCapsule;

    const MAX_STREAMS: u64 = 1 << 60;

    fn limited() -> SendFlow {
        SendFlow::new(None)
    }

    #[test]
    fn every_dimension_is_unlimited_by_default() {
        let f = limited();
        assert_eq!(f.streams_bidi_limit(), None);
        assert_eq!(f.streams_uni_limit(), None);
        assert_eq!(f.data_limit(), None);
        assert!(f.may_open(true) && f.may_open(false));
        assert_eq!(f.writable(usize::MAX), usize::MAX);
    }

    #[test]
    fn a_capsule_limits_only_its_own_dimension() {
        // Safari 26 sends stream credit but never data credit: a 24 MiB
        // transfer must not stall on a data limit that never arrives.
        let mut f = limited();
        f.on_capsule(FlowCapsule::MaxStreamsUni, Some(143)).unwrap();
        assert_eq!(f.streams_uni_limit(), Some(143));
        assert_eq!(f.streams_bidi_limit(), None);
        assert_eq!(f.data_limit(), None);
        assert!(f.may_open(true));
        assert_eq!(f.writable(24 << 20), 24 << 20);

        let mut f = limited();
        f.on_capsule(FlowCapsule::MaxData, Some(10)).unwrap();
        assert_eq!(f.data_limit(), Some(10));
        assert_eq!(f.streams_bidi_limit(), None);
        assert_eq!(f.streams_uni_limit(), None);

        let mut f = limited();
        f.on_capsule(FlowCapsule::MaxStreamsBidi, Some(7)).unwrap();
        assert_eq!(f.streams_bidi_limit(), Some(7));
        assert_eq!(f.streams_uni_limit(), None);
    }

    #[test]
    fn increasing_a_limit_raises_it() {
        let mut f = limited();
        f.on_capsule(FlowCapsule::MaxStreamsBidi, Some(5)).unwrap();
        f.on_capsule(FlowCapsule::MaxStreamsBidi, Some(9)).unwrap();
        assert_eq!(f.streams_bidi_limit(), Some(9));
        f.on_capsule(FlowCapsule::MaxData, Some(5)).unwrap();
        f.on_capsule(FlowCapsule::MaxData, Some(1 << 62)).unwrap();
        assert_eq!(f.data_limit(), Some(1 << 62));
    }

    #[test]
    fn an_equal_limit_is_a_no_op() {
        let mut f = limited();
        f.on_capsule(FlowCapsule::MaxStreamsUni, Some(5)).unwrap();
        assert_eq!(f.on_capsule(FlowCapsule::MaxStreamsUni, Some(5)), Ok(()));
        assert_eq!(f.streams_uni_limit(), Some(5));
        f.on_capsule(FlowCapsule::MaxData, Some(5)).unwrap();
        assert_eq!(f.on_capsule(FlowCapsule::MaxData, Some(5)), Ok(()));
        assert_eq!(f.data_limit(), Some(5));
    }

    #[test]
    fn a_decreasing_limit_is_a_violation_and_changes_nothing() {
        let mut f = limited();
        for kind in [
            FlowCapsule::MaxStreamsBidi,
            FlowCapsule::MaxStreamsUni,
            FlowCapsule::MaxData,
        ] {
            f.on_capsule(kind, Some(10)).unwrap();
            assert_eq!(
                f.on_capsule(kind, Some(9)),
                Err(FlowViolation::LimitDecreased)
            );
        }
        assert_eq!(f.streams_bidi_limit(), Some(10));
        assert_eq!(f.streams_uni_limit(), Some(10));
        assert_eq!(f.data_limit(), Some(10));
    }

    #[test]
    fn stream_limits_accept_2_pow_60_and_reject_one_more() {
        for kind in [FlowCapsule::MaxStreamsBidi, FlowCapsule::MaxStreamsUni] {
            let mut f = limited();
            assert_eq!(f.on_capsule(kind, Some(MAX_STREAMS)), Ok(()));
            assert_eq!(
                f.on_capsule(kind, Some(MAX_STREAMS + 1)),
                Err(FlowViolation::StreamLimitTooLarge)
            );
            let mut g = limited();
            assert_eq!(
                g.on_capsule(kind, Some(MAX_STREAMS + 1)),
                Err(FlowViolation::StreamLimitTooLarge)
            );
        }
    }

    #[test]
    fn the_data_limit_has_no_2_pow_60_cap() {
        let mut f = limited();
        assert_eq!(
            f.on_capsule(FlowCapsule::MaxData, Some((1 << 62) - 1)),
            Ok(())
        );
        assert_eq!(f.data_limit(), Some((1 << 62) - 1));
    }

    #[test]
    fn a_malformed_max_capsule_is_a_violation() {
        for kind in [
            FlowCapsule::MaxStreamsBidi,
            FlowCapsule::MaxStreamsUni,
            FlowCapsule::MaxData,
        ] {
            assert_eq!(
                limited().on_capsule(kind, None),
                Err(FlowViolation::Malformed)
            );
        }
    }

    #[test]
    fn blocked_capsules_are_ignored_even_when_malformed() {
        let mut f = SendFlow::new(Some(InitialLimits {
            streams_bidi: 1,
            streams_uni: 2,
            data: 3,
        }));
        for kind in [
            FlowCapsule::DataBlocked,
            FlowCapsule::StreamsBlockedBidi,
            FlowCapsule::StreamsBlockedUni,
        ] {
            assert_eq!(f.on_capsule(kind, Some(0)), Ok(()));
            assert_eq!(f.on_capsule(kind, None), Ok(()));
        }
        assert_eq!(f.streams_bidi_limit(), Some(1));
        assert_eq!(f.streams_uni_limit(), Some(2));
        assert_eq!(f.data_limit(), Some(3));
        let u = limited();
        assert_eq!(u.data_limit(), None);
    }

    #[test]
    fn initial_limits_apply_to_all_dimensions_and_a_capsule_raises_them() {
        let mut f = SendFlow::new(Some(InitialLimits {
            streams_bidi: 4,
            streams_uni: 6,
            data: 100,
        }));
        assert_eq!(f.streams_bidi_limit(), Some(4));
        assert_eq!(f.streams_uni_limit(), Some(6));
        assert_eq!(f.data_limit(), Some(100));
        assert_eq!(f.writable(1000), 100);
        f.on_capsule(FlowCapsule::MaxData, Some(500)).unwrap();
        f.on_capsule(FlowCapsule::MaxStreamsBidi, Some(5)).unwrap();
        assert_eq!(f.data_limit(), Some(500));
        assert_eq!(f.streams_bidi_limit(), Some(5));
        assert_eq!(
            f.on_capsule(FlowCapsule::MaxStreamsUni, Some(5)),
            Err(FlowViolation::LimitDecreased)
        );
    }

    #[test]
    fn zero_initial_streams_block_until_a_capsule_raises_the_limit() {
        let mut f = SendFlow::new(Some(InitialLimits {
            streams_bidi: 0,
            streams_uni: 0,
            data: 0,
        }));
        assert!(!f.may_open(true) && !f.may_open(false));
        assert_eq!(f.writable(10), 0);
        f.on_capsule(FlowCapsule::MaxStreamsUni, Some(1)).unwrap();
        assert!(f.may_open(false));
        assert!(!f.may_open(true));
    }

    #[test]
    fn may_open_flips_exactly_at_the_limit_and_back_after_a_raise() {
        let mut f = limited();
        f.on_capsule(FlowCapsule::MaxStreamsBidi, Some(2)).unwrap();
        assert!(f.may_open(true));
        f.note_opened(true);
        assert!(f.may_open(true));
        f.note_opened(true);
        assert_eq!(f.bidi_opened(), 2);
        assert!(!f.may_open(true));
        assert!(f.may_open(false), "uni is a separate dimension");
        f.on_capsule(FlowCapsule::MaxStreamsBidi, Some(3)).unwrap();
        assert!(f.may_open(true));
        f.note_opened(true);
        assert!(!f.may_open(true));
    }

    #[test]
    fn streams_opened_before_a_limit_appears_count_against_it() {
        let mut f = limited();
        f.note_opened(false);
        f.note_opened(false);
        assert_eq!(f.uni_opened(), 2);
        f.on_capsule(FlowCapsule::MaxStreamsUni, Some(2)).unwrap();
        assert!(!f.may_open(false));
    }

    #[test]
    fn writable_clamps_to_the_remaining_credit_and_reaches_zero() {
        let mut f = limited();
        f.on_capsule(FlowCapsule::MaxData, Some(10)).unwrap();
        assert_eq!(f.writable(4), 4);
        assert_eq!(f.writable(100), 10);
        f.note_written(4);
        assert_eq!(f.written(), 4);
        assert_eq!(f.writable(100), 6);
        f.note_written(6);
        assert_eq!(f.writable(100), 0);
        assert_eq!(f.writable(0), 0);
        f.on_capsule(FlowCapsule::MaxData, Some(12)).unwrap();
        assert_eq!(f.writable(100), 2);
    }

    #[test]
    fn writes_past_the_limit_leave_zero_credit_not_an_underflow() {
        let mut f = limited();
        f.note_written(50);
        f.on_capsule(FlowCapsule::MaxData, Some(10)).unwrap();
        assert_eq!(f.writable(5), 0);
    }

    #[test]
    fn counters_saturate_instead_of_overflowing() {
        let mut f = limited();
        // Start near the top: on a 32-bit target two `usize::MAX` writes do not
        // reach `u64::MAX`.
        f.written = u64::MAX - 1;
        f.note_written(usize::MAX);
        assert_eq!(f.written(), u64::MAX);
        f.note_opened(true);
        for _ in 0..2 {
            f.bidi_opened = u64::MAX;
            f.note_opened(true);
        }
        assert_eq!(f.bidi_opened(), u64::MAX);
    }

    #[test]
    fn adopt_initial_fills_only_dimensions_without_a_limit() {
        let initial = InitialLimits {
            streams_bidi: 4,
            streams_uni: 6,
            data: 100,
        };
        let mut f = limited();
        f.note_opened(false);
        f.note_written(30);
        f.adopt_initial(initial);
        assert_eq!(f.streams_bidi_limit(), Some(4));
        assert_eq!(f.streams_uni_limit(), Some(6));
        assert_eq!(f.data_limit(), Some(100));
        assert_eq!((f.uni_opened(), f.written()), (1, 30), "counters untouched");
        assert_eq!(f.writable(1000), 70);

        let mut f = limited();
        f.on_capsule(FlowCapsule::MaxStreamsUni, Some(50)).unwrap();
        f.on_capsule(FlowCapsule::MaxData, Some(7)).unwrap();
        f.adopt_initial(initial);
        assert_eq!(f.streams_uni_limit(), Some(50), "capsule limit wins");
        assert_eq!(f.data_limit(), Some(7), "capsule limit wins");
        assert_eq!(f.streams_bidi_limit(), Some(4));
    }

    #[test]
    fn violation_details_are_distinct_human_text() {
        let all = [
            FlowViolation::LimitDecreased,
            FlowViolation::StreamLimitTooLarge,
            FlowViolation::Malformed,
        ];
        assert_eq!(
            FlowViolation::LimitDecreased.detail(),
            "flow-control limit decreased"
        );
        for (i, a) in all.iter().enumerate() {
            assert!(!a.detail().is_empty());
            for b in &all[i + 1..] {
                assert_ne!(a.detail(), b.detail());
            }
        }
    }

    // --- RecvFlow ---

    #[test]
    fn recv_first_limit_equals_the_window_per_type() {
        let f = RecvFlow::new(4, 7);
        assert_eq!(f.advertised(true), 4);
        assert_eq!(f.advertised(false), 7);
        assert_eq!((f.opened(true), f.released(true)), (0, 0));
    }

    #[test]
    fn recv_window_is_clamped_to_2_pow_60() {
        let f = RecvFlow::new(u64::MAX, (1 << 60) + 1);
        assert_eq!(f.advertised(true), MAX_STREAMS);
        assert_eq!(f.advertised(false), MAX_STREAMS);
    }

    #[test]
    fn recv_opened_reports_whether_within_the_advertised_limit() {
        let mut f = RecvFlow::new(2, 2);
        assert!(f.note_peer_opened(true));
        assert!(f.note_peer_opened(true));
        assert!(!f.note_peer_opened(true));
        assert_eq!(f.opened(true), 3);
        assert!(f.note_peer_opened(false), "uni is counted separately");
    }

    #[test]
    fn recv_release_never_exceeds_opened() {
        let mut f = RecvFlow::new(4, 4);
        f.note_released(true);
        assert_eq!(f.released(true), 0);
        f.note_peer_opened(true);
        f.note_released(true);
        f.note_released(true);
        assert_eq!(f.released(true), 1);
    }

    #[test]
    fn recv_grant_is_due_at_half_the_window_and_carries_released_plus_window() {
        let mut f = RecvFlow::new(4, 4);
        for _ in 0..4 {
            f.note_peer_opened(true);
        }
        assert_eq!(f.take_due_grant(true), None, "nothing released yet");
        f.note_released(true);
        assert_eq!(f.take_due_grant(true), Some(5));
        assert_eq!(f.advertised(true), 5);
        assert_eq!(f.take_due_grant(true), None, "one capsule per change");
        f.note_released(true);
        f.note_released(true);
        assert_eq!(f.take_due_grant(true), Some(7), "always the newest value");
    }

    #[test]
    fn recv_grant_waits_until_remaining_credit_is_at_most_half_the_window() {
        let mut f = RecvFlow::new(4, 4);
        f.note_peer_opened(true);
        f.note_released(true);
        // remaining = 3, 3 * 2 > 4: not due although a bigger limit exists.
        assert_eq!(f.take_due_grant(true), None);
        f.note_peer_opened(true);
        f.note_released(true);
        // remaining = 2, 2 * 2 <= 4, candidate 6 > 4.
        assert_eq!(f.take_due_grant(true), Some(6));
    }

    #[test]
    fn recv_types_are_independent() {
        let mut f = RecvFlow::new(2, 2);
        f.note_peer_opened(true);
        f.note_peer_opened(true);
        f.note_released(true);
        assert_eq!(f.take_due_grant(false), None);
        assert_eq!(f.take_due_grant(true), Some(3));
    }

    #[test]
    fn recv_window_zero_never_grants() {
        let mut f = RecvFlow::new(0, 0);
        assert_eq!(f.advertised(true), 0);
        assert!(!f.note_peer_opened(true));
        f.note_released(true);
        assert_eq!(f.take_due_grant(true), None);
        assert_eq!(f.advertised(true), 0);
    }

    #[test]
    fn recv_window_one_grants_after_every_release() {
        let mut f = RecvFlow::new(1, 1);
        assert!(f.note_peer_opened(false));
        assert_eq!(f.take_due_grant(false), None);
        f.note_released(false);
        assert_eq!(f.take_due_grant(false), Some(2));
        assert!(f.note_peer_opened(false));
        assert!(!f.note_peer_opened(false));
        f.note_released(false);
        assert_eq!(f.take_due_grant(false), Some(3));
    }

    #[test]
    fn recv_window_two_grants_once_one_stream_is_released() {
        let mut f = RecvFlow::new(2, 2);
        f.note_peer_opened(true);
        f.note_peer_opened(true);
        f.note_released(true);
        assert_eq!(f.take_due_grant(true), Some(3));
        f.note_peer_opened(true);
        f.note_released(true);
        assert_eq!(f.take_due_grant(true), Some(4));
    }

    #[test]
    fn recv_opening_past_the_limit_does_not_underflow() {
        let mut f = RecvFlow::new(2, 2);
        for _ in 0..10 {
            f.note_peer_opened(true);
        }
        assert_eq!(f.opened(true), 10);
        f.note_released(true);
        f.note_released(true);
        assert_eq!(f.take_due_grant(true), Some(4));
        f.note_released(true);
        assert_eq!(f.take_due_grant(true), Some(5));
    }

    #[test]
    fn recv_large_window_grants_only_when_half_consumed_and_clamps() {
        let mut f = RecvFlow::new(1 << 59, 4);
        f.note_peer_opened(true);
        f.note_released(true);
        assert_eq!(f.take_due_grant(true), None);
        let mut f = RecvFlow::new(MAX_STREAMS, 4);
        f.note_peer_opened(true);
        f.note_released(true);
        assert_eq!(f.take_due_grant(true), None, "already at 2^60");
        assert_eq!(f.advertised(true), MAX_STREAMS);
    }

    #[test]
    fn recv_candidate_is_clamped_to_2_pow_60() {
        let mut f = RecvFlow::new((1 << 60) - 2, 4);
        // Counters set directly: 2^59 real calls are not an option.
        f.bidi.opened = (1 << 60) - 3;
        f.bidi.released = 5;
        assert_eq!(f.take_due_grant(true), Some(MAX_STREAMS));
        assert_eq!(f.take_due_grant(true), None);
        assert_eq!(f.advertised(true), MAX_STREAMS);
    }
}

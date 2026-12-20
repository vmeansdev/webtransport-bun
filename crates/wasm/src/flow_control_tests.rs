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
    assert!(f.may_open(StreamKind::Bidi) && f.may_open(StreamKind::Uni));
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
    assert!(f.may_open(StreamKind::Bidi));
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
    f.on_capsule(FlowCapsule::MaxData, Some((1 << 62) - 1))
        .unwrap();
    assert_eq!(f.data_limit(), Some((1 << 62) - 1));
}

#[test]
fn each_stream_kind_counts_against_its_own_cap() {
    let mut f = limited();
    f.on_capsule(FlowCapsule::MaxStreamsUni, Some(1)).unwrap();
    f.on_capsule(FlowCapsule::MaxStreamsBidi, Some(2)).unwrap();
    f.note_opened(StreamKind::Uni);
    assert!(!f.may_open(StreamKind::Uni), "the uni cap of 1 is spent");
    assert!(f.may_open(StreamKind::Bidi), "a uni open spent bidi credit");
    f.note_opened(StreamKind::Bidi);
    assert!(f.may_open(StreamKind::Bidi));
    f.note_opened(StreamKind::Bidi);
    assert!(!f.may_open(StreamKind::Bidi), "the bidi cap of 2 is spent");
    assert_eq!((f.uni_opened(), f.bidi_opened()), (1, 2));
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
    let mut u = limited();
    u.on_capsule(FlowCapsule::DataBlocked, Some(99)).unwrap();
    u.on_capsule(FlowCapsule::StreamsBlockedBidi, Some(8))
        .unwrap();
    u.on_capsule(FlowCapsule::StreamsBlockedUni, None).unwrap();
    assert_eq!(u.data_limit(), None);
    assert_eq!(u.streams_bidi_limit(), None);
    assert_eq!(u.streams_uni_limit(), None);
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
    assert!(!f.may_open(StreamKind::Bidi) && !f.may_open(StreamKind::Uni));
    assert_eq!(f.writable(10), 0);
    f.on_capsule(FlowCapsule::MaxStreamsUni, Some(1)).unwrap();
    assert!(f.may_open(StreamKind::Uni));
    assert!(!f.may_open(StreamKind::Bidi));
}

#[test]
fn may_open_flips_exactly_at_the_limit_and_back_after_a_raise() {
    let mut f = limited();
    f.on_capsule(FlowCapsule::MaxStreamsBidi, Some(2)).unwrap();
    assert!(f.may_open(StreamKind::Bidi));
    f.note_opened(StreamKind::Bidi);
    assert!(f.may_open(StreamKind::Bidi));
    f.note_opened(StreamKind::Bidi);
    assert_eq!(f.bidi_opened(), 2);
    assert!(!f.may_open(StreamKind::Bidi));
    assert!(f.may_open(StreamKind::Uni), "uni is a separate dimension");
    f.on_capsule(FlowCapsule::MaxStreamsBidi, Some(3)).unwrap();
    assert!(f.may_open(StreamKind::Bidi));
    f.note_opened(StreamKind::Bidi);
    assert!(!f.may_open(StreamKind::Bidi));
}

#[test]
fn streams_opened_before_a_limit_appears_count_against_it() {
    let mut f = limited();
    f.note_opened(StreamKind::Uni);
    f.note_opened(StreamKind::Uni);
    assert_eq!(f.uni_opened(), 2);
    f.on_capsule(FlowCapsule::MaxStreamsUni, Some(2)).unwrap();
    assert!(!f.may_open(StreamKind::Uni));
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
    f.bidi_opened = u64::MAX;
    f.uni_opened = u64::MAX;
    f.note_opened(StreamKind::Bidi);
    f.note_opened(StreamKind::Uni);
    assert_eq!(f.bidi_opened(), u64::MAX);
    assert_eq!(f.uni_opened(), u64::MAX);
}

#[test]
fn adopt_initial_fills_only_dimensions_without_a_limit() {
    let initial = InitialLimits {
        streams_bidi: 4,
        streams_uni: 6,
        data: 100,
    };
    let mut f = limited();
    f.note_opened(StreamKind::Uni);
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
    assert_eq!(
        FlowViolation::StreamLimitTooLarge.detail(),
        "WT_MAX_STREAMS above 2^60"
    );
    assert_eq!(
        FlowViolation::Malformed.detail(),
        "malformed flow-control capsule"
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
    assert_eq!(f.advertised(StreamKind::Bidi), 4);
    assert_eq!(f.advertised(StreamKind::Uni), 7);
    assert_eq!(
        (f.opened(StreamKind::Bidi), f.released(StreamKind::Bidi)),
        (0, 0)
    );
}

#[test]
fn recv_window_is_clamped_to_2_pow_60() {
    let f = RecvFlow::new(u64::MAX, (1 << 60) + 1);
    assert_eq!(f.advertised(StreamKind::Bidi), MAX_STREAMS);
    assert_eq!(f.advertised(StreamKind::Uni), MAX_STREAMS);
}

#[test]
fn recv_opened_reports_whether_within_the_advertised_limit() {
    let mut f = RecvFlow::new(2, 2);
    assert!(f.note_peer_opened(StreamKind::Bidi));
    assert!(f.note_peer_opened(StreamKind::Bidi));
    assert!(!f.note_peer_opened(StreamKind::Bidi));
    assert_eq!(f.opened(StreamKind::Bidi), 3);
    assert!(
        f.note_peer_opened(StreamKind::Uni),
        "uni is counted separately"
    );
}

#[test]
fn recv_release_never_exceeds_opened() {
    let mut f = RecvFlow::new(4, 4);
    f.note_released(StreamKind::Bidi);
    assert_eq!(f.released(StreamKind::Bidi), 0);
    f.note_peer_opened(StreamKind::Bidi);
    f.note_released(StreamKind::Bidi);
    f.note_released(StreamKind::Bidi);
    assert_eq!(f.released(StreamKind::Bidi), 1);
}

#[test]
fn recv_grant_is_due_at_half_the_window_and_carries_released_plus_window() {
    let mut f = RecvFlow::new(4, 4);
    for _ in 0..4 {
        f.note_peer_opened(StreamKind::Bidi);
    }
    assert_eq!(
        f.take_due_grant(StreamKind::Bidi),
        None,
        "nothing released yet"
    );
    f.note_released(StreamKind::Bidi);
    assert_eq!(f.take_due_grant(StreamKind::Bidi), Some(5));
    assert_eq!(f.advertised(StreamKind::Bidi), 5);
    assert_eq!(
        f.take_due_grant(StreamKind::Bidi),
        None,
        "one capsule per change"
    );
    f.note_released(StreamKind::Bidi);
    f.note_released(StreamKind::Bidi);
    assert_eq!(
        f.take_due_grant(StreamKind::Bidi),
        Some(7),
        "always the newest value"
    );
}

#[test]
fn recv_grant_waits_until_remaining_credit_is_at_most_half_the_window() {
    let mut f = RecvFlow::new(4, 4);
    f.note_peer_opened(StreamKind::Bidi);
    f.note_released(StreamKind::Bidi);
    // remaining = 3, 3 * 2 > 4: not due although a bigger limit exists.
    assert_eq!(f.take_due_grant(StreamKind::Bidi), None);
    f.note_peer_opened(StreamKind::Bidi);
    f.note_released(StreamKind::Bidi);
    // remaining = 2, 2 * 2 <= 4, candidate 6 > 4.
    assert_eq!(f.take_due_grant(StreamKind::Bidi), Some(6));
}

#[test]
fn recv_types_are_independent() {
    let mut f = RecvFlow::new(2, 2);
    f.note_peer_opened(StreamKind::Bidi);
    f.note_peer_opened(StreamKind::Bidi);
    f.note_released(StreamKind::Bidi);
    assert_eq!(f.take_due_grant(StreamKind::Uni), None);
    assert_eq!(f.take_due_grant(StreamKind::Bidi), Some(3));
}

#[test]
fn recv_window_zero_never_grants() {
    let mut f = RecvFlow::new(0, 0);
    assert_eq!(f.advertised(StreamKind::Bidi), 0);
    assert!(!f.note_peer_opened(StreamKind::Bidi));
    f.note_released(StreamKind::Bidi);
    assert_eq!(f.take_due_grant(StreamKind::Bidi), None);
    assert_eq!(f.advertised(StreamKind::Bidi), 0);
}

#[test]
fn recv_window_one_grants_after_every_release() {
    let mut f = RecvFlow::new(1, 1);
    assert!(f.note_peer_opened(StreamKind::Uni));
    assert_eq!(f.take_due_grant(StreamKind::Uni), None);
    f.note_released(StreamKind::Uni);
    assert_eq!(f.take_due_grant(StreamKind::Uni), Some(2));
    assert!(f.note_peer_opened(StreamKind::Uni));
    assert!(!f.note_peer_opened(StreamKind::Uni));
    f.note_released(StreamKind::Uni);
    assert_eq!(f.take_due_grant(StreamKind::Uni), Some(3));
}

#[test]
fn recv_window_two_grants_once_one_stream_is_released() {
    let mut f = RecvFlow::new(2, 2);
    f.note_peer_opened(StreamKind::Bidi);
    f.note_peer_opened(StreamKind::Bidi);
    f.note_released(StreamKind::Bidi);
    assert_eq!(f.take_due_grant(StreamKind::Bidi), Some(3));
    f.note_peer_opened(StreamKind::Bidi);
    f.note_released(StreamKind::Bidi);
    assert_eq!(f.take_due_grant(StreamKind::Bidi), Some(4));
}

#[test]
fn recv_opening_past_the_limit_does_not_underflow() {
    let mut f = RecvFlow::new(2, 2);
    for _ in 0..10 {
        f.note_peer_opened(StreamKind::Bidi);
    }
    assert_eq!(f.opened(StreamKind::Bidi), 10);
    f.note_released(StreamKind::Bidi);
    f.note_released(StreamKind::Bidi);
    assert_eq!(f.take_due_grant(StreamKind::Bidi), Some(4));
    f.note_released(StreamKind::Bidi);
    assert_eq!(f.take_due_grant(StreamKind::Bidi), Some(5));
}

#[test]
fn recv_large_window_grants_only_when_half_consumed_and_clamps() {
    let mut f = RecvFlow::new(1 << 59, 4);
    f.note_peer_opened(StreamKind::Bidi);
    f.note_released(StreamKind::Bidi);
    assert_eq!(f.take_due_grant(StreamKind::Bidi), None);
    let mut f = RecvFlow::new(MAX_STREAMS, 4);
    f.note_peer_opened(StreamKind::Bidi);
    f.note_released(StreamKind::Bidi);
    assert_eq!(f.take_due_grant(StreamKind::Bidi), None, "already at 2^60");
    assert_eq!(f.advertised(StreamKind::Bidi), MAX_STREAMS);
}

#[test]
fn recv_candidate_is_clamped_to_2_pow_60() {
    let mut f = RecvFlow::new((1 << 60) - 2, 4);
    // Counters set directly: 2^59 real calls are not an option.
    f.bidi.opened = (1 << 60) - 3;
    f.bidi.released = 5;
    assert_eq!(f.take_due_grant(StreamKind::Bidi), Some(MAX_STREAMS));
    assert_eq!(f.take_due_grant(StreamKind::Bidi), None);
    assert_eq!(f.advertised(StreamKind::Bidi), MAX_STREAMS);
}

#[test]
fn odd_receive_window_waits_until_less_than_half_remains() {
    let mut f = RecvFlow::new(1, 5);
    for _ in 0..2 {
        assert!(f.note_peer_opened(StreamKind::Uni));
        f.note_released(StreamKind::Uni);
    }
    assert_eq!(
        f.take_due_grant(StreamKind::Uni),
        None,
        "three credits remain"
    );
    assert!(f.note_peer_opened(StreamKind::Uni));
    f.note_released(StreamKind::Uni);
    assert_eq!(
        f.take_due_grant(StreamKind::Uni),
        Some(8),
        "two credits remain"
    );
}

use super::*;

#[test]
fn an_empty_target_list_produces_an_empty_envelope() {
    let result = fan_out(0, |_| unreachable!("nothing to send"));
    assert_eq!(result.sent, 0);
    assert!(result.failed.is_empty());
    assert!(result.codes.is_empty());
}

#[test]
fn every_target_is_attempted_and_a_failure_does_not_stop_the_fan_out() {
    let mut attempted = Vec::new();
    let result = fan_out(5, |index| {
        attempted.push(index);
        if index == 0 {
            Some("E_SESSION_CLOSED")
        } else {
            None
        }
    });
    assert_eq!(
        attempted,
        vec![0, 1, 2, 3, 4],
        "a dead target at index 0 must not end the broadcast"
    );
    assert_eq!(result.sent, 4);
    assert_eq!(result.failed, &[0]);
    assert_eq!(result.codes, &[MirrorFailure::SessionClosed as u8]);
}

#[test]
fn failures_carry_their_own_index_and_code_in_target_order() {
    let result = fan_out(4, |index| match index {
        1 => Some(crate::session::WOULD_BLOCK),
        3 => Some("E_QUEUE_FULL"),
        _ => None,
    });
    assert_eq!(result.sent, 2);
    assert_eq!(result.failed, &[1, 3]);
    assert_eq!(
        result.codes,
        &[
            MirrorFailure::WouldBlock as u8,
            MirrorFailure::QueueFull as u8
        ]
    );
}

#[test]
fn sent_and_failed_always_account_for_every_target() {
    for failing in [0usize, 1, 3, 8] {
        let result = fan_out(8, |index| {
            if index < failing {
                Some("E_SESSION_CLOSED")
            } else {
                None
            }
        });
        assert_eq!(result.sent, 8 - failing);
        assert_eq!(result.failed, (0..failing as u32).collect::<Vec<_>>());
        assert_eq!(
            result.codes,
            vec![MirrorFailure::SessionClosed as u8; failing]
        );
        assert_eq!(
            result.sent + result.failed.len(),
            8,
            "the envelope must account for every target"
        );
    }
}

#[test]
fn an_unmapped_code_degrades_to_queue_full_rather_than_panicking() {
    assert_eq!(
        MirrorFailure::from_code("E_SOMETHING_NEW"),
        MirrorFailure::QueueFull
    );
    assert_eq!(
        MirrorFailure::from_code("E_SESSION_CLOSED"),
        MirrorFailure::SessionClosed
    );
    assert_eq!(
        MirrorFailure::from_code(crate::session::WOULD_BLOCK),
        MirrorFailure::WouldBlock
    );
}

#[test]
fn the_over_cap_tail_is_reported_rather_than_dropped() {
    let cap = DATAGRAM_MIRROR_MAX as usize;
    let mut attempted = 0usize;
    let result = fan_out(cap + 3, |_| {
        attempted += 1;
        None
    });
    assert_eq!(attempted, cap, "only the in-cap prefix is attempted");
    assert_eq!(result.sent, cap);
    assert_eq!(result.failed, &[cap as u32, cap as u32 + 1, cap as u32 + 2]);
    assert_eq!(result.codes, [MirrorFailure::TooManyTargets as u8; 3]);
}

#[test]
fn the_cap_is_the_only_bound_on_the_attempted_prefix() {
    let cap = DATAGRAM_MIRROR_MAX as usize;
    assert_eq!(split_at_cap(0), 0);
    assert_eq!(split_at_cap(1), 1);
    assert_eq!(split_at_cap(cap), cap);
    assert_eq!(split_at_cap(cap + 1), cap);
}

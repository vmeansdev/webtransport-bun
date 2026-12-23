use super::*;
use crate::session::SendRefusal;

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
            Err(SendRefusal::SessionClosed)
        } else {
            Ok(())
        }
    });
    assert_eq!(
        attempted,
        vec![0, 1, 2, 3, 4],
        "a dead target at index 0 must not end the broadcast"
    );
    assert_eq!(result.sent, 4);
    assert_eq!(result.failed, &[0]);
    assert_eq!(result.codes, &[1], "wire id for closed session");
}

#[test]
fn failures_carry_their_own_index_and_code_in_target_order() {
    let result = fan_out(4, |index| match index {
        1 => Err(SendRefusal::WouldBlock),
        3 => Err(SendRefusal::QueueFull),
        _ => Ok(()),
    });
    assert_eq!(result.sent, 2);
    assert_eq!(result.failed, &[1, 3]);
    assert_eq!(
        result.codes,
        &[3, 2],
        "wire ids distinguish contention from oversize"
    );
}

#[test]
fn sent_and_failed_always_account_for_every_target() {
    for failing in [0usize, 1, 3, 8] {
        let result = fan_out(8, |index| {
            if index < failing {
                Err(SendRefusal::SessionClosed)
            } else {
                Ok(())
            }
        });
        assert_eq!(result.sent, 8 - failing);
        assert_eq!(result.failed, (0..failing as u32).collect::<Vec<_>>());
        assert_eq!(result.codes, vec![1; failing]);
        assert_eq!(
            result.sent + result.failed.len(),
            8,
            "the envelope must account for every target"
        );
    }
}

/// The wire ids JavaScript reads, and the codes the same refusals carry
/// everywhere else.
#[test]
fn each_refusal_keeps_its_wire_id_and_code() {
    for (refusal, wire, code) in [
        (SendRefusal::SessionClosed, 1, "E_SESSION_CLOSED"),
        (SendRefusal::QueueFull, 2, "E_QUEUE_FULL"),
        (SendRefusal::WouldBlock, 3, "E_WOULD_BLOCK"),
    ] {
        assert_eq!(MirrorFailure::from_refusal(refusal) as u8, wire);
        assert_eq!(refusal.code(), code);
    }
}

#[test]
fn the_over_cap_tail_is_reported_rather_than_dropped() {
    let cap = 10_000;
    let mut attempted = Vec::new();
    let result = fan_out(cap + 3, |index| {
        attempted.push(index);
        Ok(())
    });
    assert_eq!(
        attempted,
        (0..cap).collect::<Vec<_>>(),
        "only the in-cap prefix is attempted"
    );
    assert_eq!(result.sent, cap);
    assert_eq!(result.failed, &[cap as u32, cap as u32 + 1, cap as u32 + 2]);
    assert_eq!(result.codes, [4; 3]);
}

#[test]
fn the_cap_is_the_only_bound_on_the_attempted_prefix() {
    let cap = 10_000;
    assert_eq!(DATAGRAM_MIRROR_MAX, 10_000, "native mirror target cap");
    assert_eq!(split_at_cap(0), 0);
    assert_eq!(split_at_cap(1), 1);
    assert_eq!(split_at_cap(cap), cap);
    assert_eq!(split_at_cap(cap + 1), cap);
}

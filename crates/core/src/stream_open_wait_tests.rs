use super::*;
use std::cell::RefCell;

const TIMEOUT_MS: u32 = 1000;
const TIMED_OUT: &str = "E_BACKPRESSURE_TIMEOUT: waitUntilAvailable timed out after 1000ms";

fn at_local_limit() -> WtError {
    WtError::bare(WtCode::ELimitExceeded)
}

fn without_credit() -> WtError {
    crate::error::peer_stream_credit_error()
}

/// Runs an open whose tries settle as `tries` says, the last one repeating,
/// and whose waits for a slot settle with `freed`. Gives the outcome, each
/// try with its time in milliseconds, and the number of waits.
async fn run(
    tries: Vec<WtResult<u8>>,
    freed: WtResult<()>,
) -> (WtResult<u8>, Vec<(OpenAttempt, u128)>, usize) {
    let start = Instant::now();
    let made = RefCell::new(Vec::new());
    let waits = RefCell::new(0);
    let outcome = open_within(
        TIMEOUT_MS,
        OpenAttempt::First,
        |attempt| {
            let index = made.borrow().len().min(tries.len() - 1);
            made.borrow_mut()
                .push((attempt, start.elapsed().as_millis()));
            std::future::ready(tries[index].clone())
        },
        || {
            |deadline: Instant| {
                *waits.borrow_mut() += 1;
                assert_eq!(deadline - start, Duration::from_millis(1000));
                std::future::ready(freed.clone())
            }
        },
    )
    .await;
    (outcome, made.into_inner(), waits.into_inner())
}

#[tokio::test(start_paused = true)]
async fn an_open_that_succeeds_or_fails_for_another_reason_is_not_retried() {
    let (outcome, tries, waits) = run(vec![Ok(7)], Ok(())).await;
    assert_eq!(outcome.expect("opened"), 7);
    assert_eq!((tries.len(), waits), (1, 0));
    let closed = WtError::bare(WtCode::ESessionClosed);
    let (outcome, tries, waits) = run(vec![Err(closed)], Ok(())).await;
    assert_eq!(outcome.expect_err("closed").to_string(), "E_SESSION_CLOSED");
    assert_eq!((tries.len(), waits), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn an_open_refused_at_a_local_limit_waits_for_a_slot_and_counts_once() {
    let refused = || Err(at_local_limit());
    let (outcome, tries, waits) = run(vec![refused(), refused(), Ok(7)], Ok(())).await;
    assert_eq!(outcome.expect("opened"), 7);
    assert_eq!(waits, 2);
    let attempts: Vec<_> = tries.iter().map(|(attempt, _)| *attempt).collect();
    assert_eq!(
        attempts,
        [
            OpenAttempt::First,
            OpenAttempt::AfterRefusal,
            OpenAttempt::AfterRefusal
        ],
        "a waiting open is refused once"
    );
}

#[tokio::test(start_paused = true)]
async fn a_wait_for_a_slot_that_fails_ends_the_open() {
    for (wait, expected) in [
        (WtCode::EBackpressureTimeout, TIMED_OUT),
        (WtCode::ESessionClosed, "E_SESSION_CLOSED"),
    ] {
        let (outcome, tries, _) = run(vec![Err(at_local_limit())], Err(WtError::bare(wait))).await;
        assert_eq!(outcome.expect_err("not opened").to_string(), expected);
        assert_eq!(tries.len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn an_open_without_peer_credit_backs_off_until_the_deadline() {
    let (outcome, tries, waits) = run(vec![Err(without_credit())], Ok(())).await;
    assert_eq!(outcome.expect_err("not opened").to_string(), TIMED_OUT);
    assert_eq!(waits, 0, "a local slot would not help");
    assert!(
        tries
            .iter()
            .all(|(attempt, _)| *attempt == OpenAttempt::First)
    );
    let at: Vec<_> = tries.iter().map(|(_, at)| *at).collect();
    assert_eq!(at[..8], [0, 2, 6, 14, 30, 62, 126, 190]);
    assert_eq!(at.last(), Some(&1000), "the last try is at the deadline");
}

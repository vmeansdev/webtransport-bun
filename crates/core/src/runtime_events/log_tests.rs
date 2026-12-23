use super::{LineThrottle, SUMMARY_INTERVAL_NS, ThrottledLine, bare_error_line};

/// 10 000 drops 150 us apart span 1.5 s: the first prints, one summary
/// prints a second later, and every drop is either printed or still counted.
#[test]
fn a_drop_storm_prints_the_first_drop_and_one_summary_per_second() {
    let report = LineThrottle::new();
    let lines: Vec<_> = (0..10_000u64)
        .filter_map(|i| report.record(1_000 + i * 150_000).map(|line| (i, line)))
        .collect();
    assert_eq!(
        lines,
        [
            (0, ThrottledLine::First),
            (6_667, ThrottledLine::Summary(6_667))
        ]
    );
    assert_eq!(1 + 6_667 + report.unprinted(), 10_000);
}

#[test]
fn a_drop_after_a_quiet_second_prints_the_drops_it_follows() {
    let report = LineThrottle::new();
    assert_eq!(report.record(0), Some(ThrottledLine::First));
    assert_eq!(report.record(5), None);
    assert_eq!(report.record(SUMMARY_INTERVAL_NS - 2), None);
    assert_eq!(
        report.record(SUMMARY_INTERVAL_NS),
        Some(ThrottledLine::Summary(3))
    );
    assert_eq!(report.unprinted(), 0);
    assert_eq!(report.record(SUMMARY_INTERVAL_NS + 1), None);
}

/// The bare error line of a failed handshake storm: the first one prints as
/// it always did, the rest only as a counted summary a second later.
#[test]
fn bare_error_lines_print_the_first_and_then_one_counted_summary() {
    let errors = LineThrottle::new();
    let printed: Vec<_> = [0, 1_000, 2_000, SUMMARY_INTERVAL_NS + 10]
        .into_iter()
        .filter_map(|now| errors.record(now).map(bare_error_line))
        .collect();
    assert_eq!(
        printed,
        [
            "webtransport-native: [error]",
            "webtransport-native: [error] x3 (error events since the last line)"
        ]
    );
}

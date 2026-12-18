use super::{DropLine, DropReport, SUMMARY_INTERVAL_NS};

/// 10 000 drops 150 us apart span 1.5 s: the first prints, one summary
/// prints a second later, and every drop is either printed or still counted.
#[test]
fn a_drop_storm_prints_the_first_drop_and_one_summary_per_second() {
    let report = DropReport::new();
    let lines: Vec<_> = (0..10_000u64)
        .filter_map(|i| report.record(1_000 + i * 150_000).map(|line| (i, line)))
        .collect();
    assert_eq!(
        lines,
        [(0, DropLine::First), (6_667, DropLine::Summary(6_667))]
    );
    assert_eq!(1 + 6_667 + report.unprinted(), 10_000);
}

#[test]
fn a_drop_after_a_quiet_second_prints_the_drops_it_follows() {
    let report = DropReport::new();
    assert_eq!(report.record(0), Some(DropLine::First));
    assert_eq!(report.record(5), None);
    assert_eq!(report.record(SUMMARY_INTERVAL_NS - 2), None);
    assert_eq!(
        report.record(SUMMARY_INTERVAL_NS),
        Some(DropLine::Summary(3))
    );
    assert_eq!(report.unprinted(), 0);
    assert_eq!(report.record(SUMMARY_INTERVAL_NS + 1), None);
}

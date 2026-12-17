use super::quic_stats_from_snapshot;

#[test]
fn quic_stats_snapshot_maps_raw_datagram_stages_exactly() {
    let mut raw = wtransport::quinn::ConnectionStats::default();
    raw.path.rtt = std::time::Duration::from_micros(2_500);
    raw.frame_tx.datagram = 17;
    raw.frame_rx.datagram = 19;
    raw.udp_tx.datagrams = 23;
    raw.udp_rx.datagrams = 29;
    raw.udp_tx.bytes = 31;
    raw.udp_rx.bytes = 37;
    raw.path.sent_packets = 41;
    raw.path.lost_packets = 43;
    raw.datagrams_dropped = 47;

    let mapped = quic_stats_from_snapshot(&raw, Some(1_200));

    assert_eq!(mapped.datagram_frames_sent, 17.0);
    assert_eq!(mapped.datagram_frames_received, 19.0);
    assert_eq!(mapped.udp_datagrams_sent, 23.0);
    assert_eq!(mapped.udp_datagrams_received, 29.0);
    assert_eq!(mapped.bytes_sent, 31.0);
    assert_eq!(mapped.bytes_received, 37.0);
    assert_eq!(mapped.packets_sent, 41.0);
    assert_eq!(mapped.packets_lost, 43.0);
    assert_eq!(mapped.max_datagram_size, Some(1_200));
    assert_eq!(mapped.rtt_ms, 2.5);
    assert_eq!(mapped.datagrams_dropped_incoming, 47.0);
}

#[test]
fn quic_aggregate_sums_every_stage_over_two_sessions() {
    let mut a = wtransport::quinn::ConnectionStats::default();
    a.udp_rx.datagrams = 100;
    a.udp_tx.datagrams = 90;
    a.frame_rx.datagram = 80;
    a.frame_tx.datagram = 70;
    a.path.sent_packets = 60;
    a.path.lost_packets = 5;
    let mut b = wtransport::quinn::ConnectionStats::default();
    b.udp_rx.datagrams = 1;
    b.udp_tx.datagrams = 2;
    b.frame_rx.datagram = 3;
    b.frame_tx.datagram = 4;
    b.path.sent_packets = 6;
    b.path.lost_packets = 7;

    let mut agg = super::QuicAggregate::default();
    assert_eq!(
        agg,
        super::QuicAggregate {
            sessions: 0,
            udp_datagrams_received: 0,
            udp_datagrams_sent: 0,
            datagram_frames_received: 0,
            datagram_frames_sent: 0,
            packets_sent: 0,
            packets_lost: 0,
        }
    );
    agg.accumulate(&a);
    agg.accumulate(&b);

    assert_eq!(agg.sessions, 2);
    assert_eq!(agg.udp_datagrams_received, 101);
    assert_eq!(agg.udp_datagrams_sent, 92);
    assert_eq!(agg.datagram_frames_received, 83);
    assert_eq!(agg.datagram_frames_sent, 74);
    assert_eq!(agg.packets_sent, 66);
    assert_eq!(agg.packets_lost, 12);
}

#[test]
fn latency_histogram_includes_each_bound_and_keeps_overflow_in_total() {
    use crate::histogram::LatencyHistogram;
    use std::time::Duration;
    // Independent METRICS.md contract in microseconds.
    let us = [
        1u64, 5, 10, 25, 50, 100, 250, 500, 1000, 5000, 10000, 20000, 25000, 50000, 100000, 250000,
        300000, 500000, 1000000, 2500000, 5000000, 10000000,
    ];
    assert_eq!(crate::histogram::BUCKETS, us.map(|n| n as f64 / 1e6));
    let h = LatencyHistogram::default();
    assert_eq!(h.snapshot(), ([0; 22], 0, 0.0));
    for bound in us {
        for ns in [bound * 1000 - 1, bound * 1000, bound * 1000 + 1] {
            h.observe(Duration::from_nanos(ns));
        }
    }
    let sum = us.iter().sum::<u64>() * 3000;
    let expected = std::array::from_fn(|i| 3 * i as u64 + 2);
    assert_eq!(h.snapshot(), (expected, 66, sum as f64 / 1e9));
    assert_eq!(h.count(), 66);

    assert_eq!(h.snapshot().2, sum as f64 / 1e9);
    assert_eq!(
        h.quiescent_sums_ns(),
        [u128::from(sum); 2],
        "exact nanoseconds across all histogram bounds"
    );
}

#[test]
fn histogram_sum_matches_the_same_population_during_recording() {
    let h = crate::histogram::LatencyHistogram::default();
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                for _ in 0..5000 {
                    h.observe(std::time::Duration::from_secs(1));
                }
            });
        }
        for _ in 0..5000 {
            let (bins, n, sum) = h.snapshot();
            assert_eq!(bins[17], 0);
            assert_eq!(bins[18], n);
            assert_eq!(n as f64, sum);
        }
    });
    assert_eq!(h.snapshot().2, 10000.0);
    h.observe(std::time::Duration::from_nanos(123));
    assert_eq!(h.snapshot().2, 10000.000000123);
    h.observe(std::time::Duration::from_nanos(u64::MAX));
    h.observe(std::time::Duration::from_nanos(u64::MAX));
    assert!(h.snapshot().2 > 36_000_000_000.0);
    let expected_ns = 10_000_000_000_123u128 + 2 * u128::from(u64::MAX);
    assert_eq!(
        h.snapshot().2,
        expected_ns as f64 / 1e9,
        "wide histogram sum in seconds"
    );
}

//! Per-server sums of quinn transport counters.

/// Per-server sums of quinn transport counters over the connections that were
/// live when the snapshot was taken.
///
/// Semantics: LIVE connections only. quinn owns its stats per connection, so a
/// session that has already closed takes its counters with it — this is a
/// boundary sample, not a lifetime counter. Differencing two boundaries is only
/// valid while the session set is stable (a steady measurement window); across
/// a window where sessions churn, the delta undercounts by whatever the
/// departed connections carried.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct QuicAggregate {
    pub sessions: u64,
    pub udp_datagrams_received: u64,
    pub udp_datagrams_sent: u64,
    pub datagram_frames_received: u64,
    pub datagram_frames_sent: u64,
    pub packets_sent: u64,
    pub packets_lost: u64,
}

impl QuicAggregate {
    /// Fold one connection's raw quinn stats into the running sums.
    pub fn accumulate(&mut self, stats: &wtransport::quinn::ConnectionStats) {
        self.sessions = self.sessions.saturating_add(1);
        self.udp_datagrams_received = self
            .udp_datagrams_received
            .saturating_add(stats.udp_rx.datagrams);
        self.udp_datagrams_sent = self
            .udp_datagrams_sent
            .saturating_add(stats.udp_tx.datagrams);
        self.datagram_frames_received = self
            .datagram_frames_received
            .saturating_add(stats.frame_rx.datagram);
        self.datagram_frames_sent = self
            .datagram_frames_sent
            .saturating_add(stats.frame_tx.datagram);
        self.packets_sent = self.packets_sent.saturating_add(stats.path.sent_packets);
        self.packets_lost = self.packets_lost.saturating_add(stats.path.lost_packets);
    }
}

use super::*;
use crate::latency_probe::AtomicHistogram;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use wtransport::quinn;

/// Per-window QUIC tap, summed over live connections. `frame_tx_datagram` is the
/// stage-ledger tap between "the client enqueued it" and "the wire carried it";
/// the gap is quinn's silent send-buffer eviction and is the only way a datagram
/// can vanish before the kernel sees it.
#[derive(Clone, Copy, Default)]
pub(super) struct QuicTap {
    connections: u64,
    frame_tx_datagram: u64,
    frame_rx_datagram: u64,
    sent_packets: u64,
    lost_packets: u64,
}

impl QuicTap {
    fn add(&mut self, s: &quinn::ConnectionStats) {
        self.connections += 1;
        self.frame_tx_datagram += s.frame_tx.datagram;
        self.frame_rx_datagram += s.frame_rx.datagram;
        self.sent_packets += s.path.sent_packets;
        self.lost_packets += s.path.lost_packets;
    }

    pub(super) fn delta(&self, base: &QuicTap) -> QuicTap {
        QuicTap {
            connections: self.connections,
            frame_tx_datagram: self
                .frame_tx_datagram
                .saturating_sub(base.frame_tx_datagram),
            frame_rx_datagram: self
                .frame_rx_datagram
                .saturating_sub(base.frame_rx_datagram),
            sent_packets: self.sent_packets.saturating_sub(base.sent_packets),
            lost_packets: self.lost_packets.saturating_sub(base.lost_packets),
        }
    }

    pub(super) fn to_json(self) -> String {
        format!(
            concat!(
                "{{\"connections\":{},\"frameTxDatagram\":{},\"frameRxDatagram\":{},",
                "\"sentPackets\":{},\"lostPackets\":{}}}"
            ),
            self.connections,
            self.frame_tx_datagram,
            self.frame_rx_datagram,
            self.sent_packets,
            self.lost_packets,
        )
    }
}

type ConnRegistry = Arc<Mutex<Vec<quinn::Connection>>>;

pub(super) fn sample_quic(registry: &ConnRegistry) -> QuicTap {
    let mut tap = QuicTap::default();
    let conns = match registry.lock() {
        Ok(c) => c,
        Err(poisoned) => poisoned.into_inner(),
    };
    for conn in conns.iter() {
        tap.add(&conn.stats());
    }
    tap
}

/// One shard's share of the measurement populations, attributed by each
/// session's own opening DCID (sharded arms only). Same windows, same
/// counters, same histograms as the process-wide ones, so the conductor can
/// merge them bucket by bucket across processes.
#[derive(Default)]
pub(super) struct ShardStats {
    /// Sessions currently connected to this shard by this process.
    pub(super) live: AtomicI64,
    pub(super) steady: WindowStats,
    pub(super) steady_drain: WindowStats,
    pub(super) storm_survivors: WindowStats,
}

/// Everything a session task shares with the run.
pub(super) struct Shared {
    pub(super) steady: WindowStats,
    pub(super) steady_drain: WindowStats,
    pub(super) storm_survivors: WindowStats,
    pub(super) lifetime: WindowStats,
    pub(super) sessions: SessionCounters,
    pub(super) registry: ConnRegistry,
    pub(super) errors: Mutex<Vec<String>>,
    pub(super) latencies: Mutex<Vec<u64>>,
    pub(super) reconnect_latencies: Mutex<Vec<u64>>,
    pub(super) connect_start_offsets_ns: Mutex<Vec<u64>>,
    /// Indexed by sockarray slot; empty unless `--shard-count` is set.
    pub(super) shards: Vec<ShardStats>,
    /// Anchored storm: monotonic sever instant + reconnect delay, the instant
    /// every cohort reconnect is registered to issue its first Initial at.
    pub(super) storm_reconnect_anchor_ns: AtomicU64,
    /// Anchored storm: first-Initial issue instant minus the anchor, per
    /// cohort reconnect (V-R reads its maximum).
    pub(super) reconnect_initial_late: AtomicHistogram,
    pub(super) reconnect_initials: AtomicU64,
    /// Cohort sessions closed at the sever flip.
    pub(super) severed_closed: AtomicU64,
    pub(super) raid_joins_sent: AtomicU64,
}

impl Shared {
    pub(super) fn shard(&self, slot: Option<u32>) -> Option<&ShardStats> {
        slot.and_then(|slot| self.shards.get(slot as usize))
    }

    pub(super) fn shard_live(&self, slot: Option<u32>, delta: i64) {
        if let Some(shard) = self.shard(slot) {
            shard.live.fetch_add(delta, Ordering::Relaxed);
        }
    }

    pub(super) fn shard_live_snapshot(&self) -> Option<Vec<i64>> {
        if self.shards.is_empty() {
            return None;
        }
        Some(
            self.shards
                .iter()
                .map(|shard| shard.live.load(Ordering::Relaxed))
                .collect(),
        )
    }

    #[cfg(test)]
    pub(super) fn new(capacity: usize) -> Shared {
        Self::with_shards(capacity, 0)
    }

    pub(super) fn with_shards(capacity: usize, shard_count: usize) -> Shared {
        Shared {
            shards: (0..shard_count).map(|_| ShardStats::default()).collect(),
            storm_reconnect_anchor_ns: AtomicU64::new(0),
            reconnect_initial_late: AtomicHistogram::new(),
            reconnect_initials: AtomicU64::new(0),
            severed_closed: AtomicU64::new(0),
            raid_joins_sent: AtomicU64::new(0),
            steady: WindowStats::default(),
            steady_drain: WindowStats::default(),
            storm_survivors: WindowStats::default(),
            lifetime: WindowStats::default(),
            sessions: SessionCounters::default(),
            registry: Arc::new(Mutex::new(Vec::with_capacity(capacity))),
            errors: Mutex::new(Vec::new()),
            latencies: Mutex::new(Vec::with_capacity(capacity)),
            reconnect_latencies: Mutex::new(Vec::new()),
            connect_start_offsets_ns: Mutex::new(Vec::with_capacity(capacity)),
        }
    }

    pub(super) fn record_error(&self, e: String) {
        if let Ok(mut recorded) = self.errors.lock() {
            if recorded.len() < MAX_RECORDED_ERRORS {
                recorded.push(e);
            }
        }
    }
}

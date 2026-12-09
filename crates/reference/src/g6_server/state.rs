use super::*;
use crate::g6_protocol::{CLASS_ACTION, CLASS_MOVE, CLASS_RAID, CLASS_RAID_JOIN, CLASS_SNAPSHOT};
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use wtransport::Connection;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SessionKind {
    Player,
    Publisher,
    Raid,
}

#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct EmitterCounters {
    pub(super) snapshot_due: u64,
    pub(super) snapshot_issued: u64,
    pub(super) ack_due: u64,
    pub(super) ack_issued: u64,
    pub(super) raid_forwarded: u64,
    pub(super) send_errors: u64,
}

#[derive(Default, Clone, Debug, Eq, PartialEq)]
pub(super) struct ServerCounters {
    pub(super) rx_total: u64,
    pub(super) rx_unstamped: u64,
    pub(super) rx_move: u64,
    pub(super) rx_action: u64,
    pub(super) rx_snapshot: u64,
    pub(super) rx_raid: u64,
    pub(super) rx_raid_join: u64,
    pub(super) rate_limited_count: u64,
    pub(super) limit_exceeded_count: u64,
    pub(super) emitter: EmitterCounters,
}

#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RawConnectionStats {
    pub(super) datagram_frames_sent: u64,
    pub(super) datagram_frames_received: u64,
    pub(super) udp_datagrams_sent: u64,
    pub(super) udp_datagrams_received: u64,
}

#[derive(Clone)]
pub(super) struct SessionHandle {
    pub(super) connection: Connection,
    pub(super) kind: Arc<Mutex<SessionKind>>,
    pub(super) alive: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum PrefixKey {
    V4(u32),
    V6(u64),
}

pub(super) struct SharedState {
    pub(super) counters: Mutex<ServerCounters>,
    pub(super) connections: Mutex<Vec<SessionHandle>>,
    pub(super) measurements: Mutex<MeasurementState>,
    pub(super) settings: ServerSettings,
    pub(super) handshakes_in_flight: Mutex<usize>,
    pub(super) handshake_bucket: Mutex<TokenBucket>,
    pub(super) handshake_prefix_buckets: Mutex<HashMap<PrefixKey, TokenBucket>>,
    pub(super) sessions_in_use: Mutex<usize>,
    pub(super) datagram_bucket: Mutex<TokenBucket>,
    pub(super) stream_bucket: Mutex<TokenBucket>,
    pub(super) streams_in_use: Mutex<u64>,
}

impl SharedState {
    pub(super) fn new(settings: ServerSettings) -> Self {
        Self {
            counters: Mutex::new(ServerCounters::default()),
            connections: Mutex::new(Vec::new()),
            measurements: Mutex::new(MeasurementState::default()),
            settings,
            handshakes_in_flight: Mutex::new(0),
            handshake_bucket: Mutex::new(TokenBucket::new(
                settings.rate_limits.handshakes_per_sec,
                settings.rate_limits.handshakes_burst,
            )),
            handshake_prefix_buckets: Mutex::new(HashMap::new()),
            sessions_in_use: Mutex::new(0),
            datagram_bucket: Mutex::new(TokenBucket::new(
                settings.rate_limits.datagrams_per_sec,
                settings.rate_limits.datagrams_burst,
            )),
            stream_bucket: Mutex::new(TokenBucket::new(
                settings.rate_limits.streams_per_sec,
                settings.rate_limits.streams_burst,
            )),
            streams_in_use: Mutex::new(0),
        }
    }
}

#[derive(Default, Clone, Copy, Debug)]
pub(super) struct MeasurementSnapshot {
    pub(super) cpu_ms: Option<f64>,
    pub(super) rss_mb: Option<f64>,
    pub(super) raw: RawConnectionStats,
}

#[derive(Default, Clone, Debug)]
pub(super) struct MeasurementState {
    pub(super) steady_start: Option<MeasurementSnapshot>,
    pub(super) drain_start: Option<MeasurementSnapshot>,
    pub(super) synchronized: bool,
    pub(super) rss_max_mb: Option<f64>,
}

pub(super) fn note_class(counters: &mut ServerCounters, class: u8) -> bool {
    match class {
        CLASS_MOVE => counters.rx_move += 1,
        CLASS_ACTION => counters.rx_action += 1,
        CLASS_SNAPSHOT => counters.rx_snapshot += 1,
        CLASS_RAID => counters.rx_raid += 1,
        CLASS_RAID_JOIN => counters.rx_raid_join += 1,
        _ => return false,
    }
    true
}

pub(super) fn record_action_ack(counters: &mut ServerCounters, sent_ok: bool) {
    counters.emitter.ack_due += 1;
    if sent_ok {
        counters.emitter.ack_issued += 1;
    } else {
        counters.emitter.send_errors += 1;
    }
}

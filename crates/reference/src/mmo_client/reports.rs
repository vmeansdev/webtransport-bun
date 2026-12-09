use super::*;
use crate::g6_sharding::{server_id_for_slot, SERVER_CID_LEN};
use std::sync::atomic::Ordering;

/// The anchored storm's process-level instants (sharded arms). Unix ms are
/// for cross-process skew (V-T, all generator processes share one host
/// clock); monotonic ns are this process's own anchors.
#[derive(Default)]
pub(super) struct AnchoredStorm {
    pub(super) sever_barrier: Option<PhaseBarrierProof>,
    pub(super) sever_unix_ms: Option<u64>,
    pub(super) sever_monotonic_ns: Option<u64>,
    pub(super) storm_start_unix_ms: Option<u64>,
    pub(super) storm_start_monotonic_ns: Option<u64>,
    pub(super) storm_end_unix_ms: Option<u64>,
    pub(super) storm_end_monotonic_ns: Option<u64>,
    pub(super) shards_at_storm_end: Option<Vec<i64>>,
}

pub(super) struct ArmsSnapshots<'a> {
    pub(super) steady_entry: Option<&'a [i64]>,
    pub(super) storm_end: Option<&'a [i64]>,
    pub(super) idle: Option<&'a [i64]>,
}

/// `{"1":n,...}` keyed by server id (slot + 1), or null.
fn shard_counts_json(counts: Option<&[i64]>) -> String {
    match counts {
        None => "null".to_string(),
        Some(counts) => format!(
            "{{{}}}",
            counts
                .iter()
                .enumerate()
                .map(|(slot, n)| format!("\"{}\":{n}", server_id_for_slot(slot as u32)))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

/// The sharded arms' block of the mmo-client/2 report: placement, raid
/// membership, per-shard populations, and the anchored storm's instants.
pub(super) fn arms_json(
    options: &Options,
    shared: &Shared,
    snapshots: ArmsSnapshots<'_>,
    anchored: &AnchoredStorm,
) -> String {
    let shards = if shared.shards.is_empty() {
        "null".to_string()
    } else {
        format!(
            "{{{}}}",
            shared
                .shards
                .iter()
                .enumerate()
                .map(|(slot, shard)| format!(
                    "\"{}\":{{\"steady\":{},\"steadyDrain\":{},\"stormSurvivors\":{}}}",
                    server_id_for_slot(slot as u32),
                    shard.steady.to_json(),
                    shard.steady_drain.to_json(),
                    shard.storm_survivors.to_json(),
                ))
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    let storm = if options.storm_anchored {
        format!(
            concat!(
                "{{\"timeline\":\"anchored\",\"cohort\":{},\"reconnectDelayMs\":{},",
                "\"severBarrier\":{},\"severUnixMs\":{},\"severMonotonicNs\":{},",
                "\"stormStartUnixMs\":{},\"stormStartMonotonicNs\":{},",
                "\"stormEndUnixMs\":{},\"stormEndMonotonicNs\":{},",
                "\"severedClosed\":{},\"reconnectInitials\":{},",
                "\"initialIssueClock\":\"dcid-provider-call\",",
                "\"reconnectInitialLate\":{}}}"
            ),
            options.storm_cohort,
            options.storm_reconnect_delay.as_millis(),
            anchored
                .sever_barrier
                .as_ref()
                .map(PhaseBarrierProof::to_json)
                .unwrap_or_else(|| "null".to_string()),
            json_u64(anchored.sever_unix_ms),
            json_u64(anchored.sever_monotonic_ns),
            json_u64(anchored.storm_start_unix_ms),
            json_u64(anchored.storm_start_monotonic_ns),
            json_u64(anchored.storm_end_unix_ms),
            json_u64(anchored.storm_end_monotonic_ns),
            shared.severed_closed.load(Ordering::Relaxed),
            shared.reconnect_initials.load(Ordering::Relaxed),
            shared.reconnect_initial_late.to_json(),
        )
    } else {
        "null".to_string()
    };
    format!(
        concat!(
            "{{\"shardCount\":{},\"targetSlot\":{},\"targetServerId\":{},",
            "\"dcidLen\":{},\"serverCidLen\":{},\"dcidHashPlaced\":{},",
            "\"placement\":\"fnv1a32-first8-mod-shardCount\",",
            "\"raidMembership\":\"{}\",\"raidJoinsSent\":{},",
            "\"sessionsByShard\":{{\"steadyEntry\":{},\"stormEnd\":{},\"idle\":{}}},",
            "\"shards\":{},\"storm\":{}}}"
        ),
        json_u64(options.shard_count.map(u64::from)),
        json_u64(options.target_slot.map(u64::from)),
        json_u64(
            options
                .target_slot
                .map(|slot| u64::from(server_id_for_slot(slot)))
        ),
        options.dcid_len,
        SERVER_CID_LEN,
        g6_sharding::hash_placed(options.dcid_len),
        if options.raid_membership_explicit {
            "explicit"
        } else {
            "legacy"
        },
        shared.raid_joins_sent.load(Ordering::Relaxed),
        shard_counts_json(snapshots.steady_entry),
        shard_counts_json(snapshots.storm_end),
        shard_counts_json(snapshots.idle),
        shards,
        storm,
    )
}

/// `{"mode":"pump"|"legacy","pumpsSpawned":N,"pumpsLive":N}` for the report.
pub(super) fn datagram_driver_json(stats: wtransport::DatagramDriverStats) -> String {
    format!(
        "{{\"mode\":\"{}\",\"pumpsSpawned\":{},\"pumpsLive\":{}}}",
        if stats.pump { "pump" } else { "legacy" },
        stats.pumps_spawned,
        stats.pumps_live
    )
}

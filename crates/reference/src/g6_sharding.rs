//! Client-side placement for the sharded G6 arms (plan
//! `docs/superpowers/plans/2026-10-06-g6-sharded-arms.md`, registered
//! semantics 1 and 3).
//!
//! The sharded deployment steers an opening Initial whose DCID length differs
//! from the server CID length by hashing the client's own DCID
//! (`examples/quic-lb/steer_by_cid.bpf.c`, `place_by_client_dcid`): FNV-1a over
//! the first eight octets, modulo `MAX_INSTANCES`, selects sockarray slot `K`,
//! which holds the shard whose QUIC-LB server id is `K + 1`. So a client that
//! chooses its own opening DCID knows — before the server says anything — which
//! shard will own the connection. That is what lets the raid publisher and its
//! subscribers co-locate on one shard, and what lets every session attribute its
//! samples to a shard without trusting the server.
//!
//! Nothing here is used unless `--shard-count` is passed; without it the
//! endpoint keeps quinn's own provider (also random 20-octet DCIDs:
//! quinn-proto 0.11.16 `ClientConfig::new` uses
//! `RandomConnectionIdGenerator::new(MAX_CID_SIZE)`, `MAX_CID_SIZE == 20`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use wtransport::quinn::ConnectionId;

/// Registered opening-DCID length (plan §1): quinn's default, and different
/// from [`SERVER_CID_LEN`], so the steering program hash-places it.
pub(crate) const REGISTERED_DCID_LEN: usize = 20;
/// `CID_LEN` in `steer_by_cid.bpf.c`: 1 + SERVER_ID_LEN (2) + NONCE_LEN (8).
/// An opening DCID of exactly this length takes the server-id path instead of
/// the client-DCID hash and, missing in `slot_by_server_id`, the kernel hash.
pub(crate) const SERVER_CID_LEN: usize = 1 + 2 + 8;
/// `place_by_client_dcid` refuses shorter DCIDs (RFC 9000 §7.2).
pub(crate) const MIN_HASHED_DCID_LEN: usize = 8;
/// The BPF sockarray build cap the scan uses (`-DMAX_INSTANCES`, ≤ 64).
pub(crate) const MAX_SHARDS: u32 = 64;

const FNV_OFFSET_BASIS: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

/// FNV-1a over the first eight octets, exactly as the BPF program computes it.
pub(crate) fn fnv1a_first8(dcid: &[u8]) -> Option<u32> {
    if dcid.len() < MIN_HASHED_DCID_LEN {
        return None;
    }
    let mut hash = FNV_OFFSET_BASIS;
    for &octet in &dcid[..8] {
        hash ^= u32::from(octet);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    Some(hash)
}

/// Whether the steering program hash-places an opening long-header packet
/// with a DCID of this length (rather than reading a server id from it).
pub(crate) fn hash_placed(dcid_len: usize) -> bool {
    dcid_len >= MIN_HASHED_DCID_LEN && dcid_len != SERVER_CID_LEN
}

/// The sockarray slot `place_by_client_dcid` selects for this DCID with
/// `MAX_INSTANCES == shard_count`. Slot `K` holds server id `K + 1`.
pub(crate) fn placement_slot(dcid: &[u8], shard_count: u32) -> Option<u32> {
    if shard_count == 0 {
        return None;
    }
    fnv1a_first8(dcid).map(|hash| hash % shard_count)
}

pub(crate) fn server_id_for_slot(slot: u32) -> u32 {
    slot + 1
}

/// SplitMix64 over an atomic counter: uniform 64-bit words for DCID octets
/// without a new dependency. Opening DCIDs need unpredictability against
/// nothing here — only uniformity, so placement of untargeted sessions is the
/// same uniform spread quinn's own random DCIDs give.
pub(crate) struct DcidRng {
    state: AtomicU64,
}

impl DcidRng {
    pub(crate) fn seeded(seed: u64) -> Self {
        Self {
            state: AtomicU64::new(seed),
        }
    }

    pub(crate) fn from_entropy() -> Self {
        let mut seed = [0u8; 8];
        let from_urandom = std::fs::File::open("/dev/urandom")
            .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut seed))
            .is_ok();
        let seed = if from_urandom {
            u64::from_le_bytes(seed)
        } else {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            nanos ^ (u64::from(std::process::id()) << 32)
        };
        Self::seeded(seed)
    }

    pub(crate) fn next_u64(&self) -> u64 {
        let mut z = self
            .state
            .fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed)
            .wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub(crate) fn fill(&self, out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            let word = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
    }
}

/// What a session's opening DCIDs look like. Only [`DcidPlan::new`] builds
/// one, so every plan has a reachable target: [`DcidPlan::draw`] for a slot
/// outside the shard count would never return.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DcidPlan {
    len: usize,
    shard_count: u32,
    /// Draw until the placement slot equals this one (raid co-location).
    target_slot: Option<u32>,
}

impl DcidPlan {
    pub(crate) fn new(
        len: usize,
        shard_count: u32,
        target_slot: Option<u32>,
    ) -> Result<Self, String> {
        if shard_count == 0 || shard_count > MAX_SHARDS {
            return Err(format!(
                "mmo-client: --shard-count must be 1..={MAX_SHARDS}, got {shard_count}"
            ));
        }
        if !(MIN_HASHED_DCID_LEN..=REGISTERED_DCID_LEN).contains(&len) {
            return Err(format!(
                "mmo-client: --dcid-len must be {MIN_HASHED_DCID_LEN}..={REGISTERED_DCID_LEN}, got {len}"
            ));
        }
        if let Some(slot) = target_slot
            && slot >= shard_count
        {
            return Err(format!(
                "mmo-client: --target-shard {slot} is not a slot of {shard_count} shards"
            ));
        }
        Ok(Self {
            len,
            shard_count,
            target_slot,
        })
    }

    /// One opening DCID and the number of draws it took.
    pub(crate) fn draw(&self, rng: &DcidRng) -> (Vec<u8>, u32) {
        let mut attempts = 0u32;
        loop {
            attempts = attempts.saturating_add(1);
            let mut dcid = vec![0u8; self.len];
            rng.fill(&mut dcid);
            match self.target_slot {
                None => return (dcid, attempts),
                Some(target) if placement_slot(&dcid, self.shard_count) == Some(target) => {
                    return (dcid, attempts);
                }
                Some(_) => {}
            }
        }
    }
}

/// The opening DCID quinn actually used for one connection attempt, and the
/// instant it was issued (the provider is called synchronously inside
/// `quinn::Endpoint::connect`, immediately before the first Initial is
/// queued — the client-side Initial issue instant V-R reads).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Opening {
    pub dcid: Vec<u8>,
    pub issued_ns: u64,
}

#[derive(Default)]
pub(crate) struct OpeningRecord {
    first: Mutex<Option<Opening>>,
}

impl OpeningRecord {
    fn record(&self, opening: Opening) {
        if let Ok(mut slot) = self.first.lock()
            && slot.is_none()
        {
            *slot = Some(opening);
        }
    }

    pub(crate) fn take(&self) -> Option<Opening> {
        self.first.lock().ok().and_then(|mut slot| slot.take())
    }
}

tokio::task_local! {
    /// Scoped around one `Endpoint::connect` future: the endpoint is shared by
    /// many sessions, so the provider learns *which* session it is serving from
    /// the task it runs on, never from a shared slot two concurrent connects
    /// could race on.
    pub static OPENING: Arc<OpeningRecord>;
}

pub(crate) type DcidProvider = Arc<dyn Fn() -> ConnectionId + Send + Sync>;

pub(crate) fn provider(plan: DcidPlan, rng: Arc<DcidRng>, clock: fn() -> u64) -> DcidProvider {
    Arc::new(move || {
        let (dcid, _) = plan.draw(&rng);
        let issued_ns = clock();
        let cid = ConnectionId::new(&dcid);
        let _ = OPENING.try_with(|record| record.record(Opening { dcid, issued_ns }));
        cid
    })
}

/// Process `index`'s share of a cohort split by **global** session index across
/// `processes` generator processes. Global index `g = local * processes +
/// index`; the cohort is `g < cohort`. The share is therefore exactly
/// `evenShare` (`tools/load/g6-client-merge.ts`), and the severed sessions of
/// process `index` are its first `share` local indices. Only the tests use
/// it, to pin that rule against the TypeScript merge.
#[cfg(test)]
pub(crate) fn cohort_share(cohort: usize, processes: usize, index: usize) -> usize {
    if processes == 0 || index >= processes {
        return 0;
    }
    cohort / processes + usize::from(index < cohort % processes)
}

#[cfg(test)]
#[path = "g6_sharding_tests.rs"]
mod tests;

use super::*;
use crate::g6_protocol::{UPSTREAM_PAYLOAD_BYTES, action_every_nth_tick};
use crate::g6_sharding::{DcidPlan, REGISTERED_DCID_LEN};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Role {
    Realm,
    Publisher,
    RaidSubscriber,
}

impl Role {
    pub(super) fn parse(raw: &str) -> Option<Role> {
        match raw {
            "realm" => Some(Role::Realm),
            "publisher" => Some(Role::Publisher),
            "raid-subscriber" | "raid" => Some(Role::RaidSubscriber),
            _ => None,
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Role::Realm => "realm",
            Role::Publisher => "publisher",
            Role::RaidSubscriber => "raid-subscriber",
        }
    }
}

#[derive(Clone)]
pub(super) struct Options {
    pub(super) role: Role,
    pub(super) url: String,
    pub(super) sessions: usize,
    /// Realm sessions that drive the registered movement/snapshot workload.
    /// The remaining established sessions are receive-only and identify
    /// themselves with RAID_JOIN so the server excludes them from snapshots.
    pub(super) active_workload_sessions: Option<usize>,
    /// `--active-sessions` (or every session) as `parse_args` validated it.
    pub(super) driving_sessions: usize,
    pub(super) endpoints: usize,
    /// Skip the 127.0.x.1 per-endpoint source-IP aliases (a co-resident
    /// trick): an off-box Linux generator binds them successfully and then
    /// routes nothing, where macOS fails the bind and falls back anyway.
    pub(super) bind_default: bool,
    pub(super) fixed_source_port_base: Option<u16>,
    /// `--endpoints`, `--bind-default` and `--fixed-source-port-base` as
    /// `parse_args` validated them.
    pub(super) endpoint_config: EndpointConfig,
    pub(super) connect_concurrency: usize,
    /// Maximum offered connection starts per second. Zero preserves the
    /// historical unpaced burst.
    pub(super) connect_rate_per_sec: u64,
    pub(super) steady: Duration,
    pub(super) drain: Duration,
    pub(super) idle: Duration,
    /// Upstream movement interval. 250 ms = the registered 4 pps (§1.2).
    pub(super) send_interval: Duration,
    /// Every Nth upstream tick carries `ACTION` and draws an ack (§1.4).
    pub(super) action_every: u64,
    pub(super) payload_bytes: usize,
    pub(super) connect_timeout: Duration,
    pub(super) json_out: Option<String>,
    pub(super) pre_registration_sha256: Option<String>,
    pub(super) started_at: Option<String>,
    pub(super) phase_barrier_id: Option<String>,
    pub(super) phase_barrier_dir: Option<String>,
    /// This process's name at the barrier. Defaults to the role, which is
    /// only distinct when every party has a different role; N processes of
    /// one role (a split generator) must each pass their own.
    pub(super) phase_barrier_party: Option<String>,
    pub(super) phase_barrier_parties: usize,
    pub(super) phase_barrier_timeout: Duration,
    /// The `--phase-barrier-*` set as `parse_args` validated it.
    pub(super) phase_barrier: Option<PhaseBarrier>,
    pub(super) diagnostic_host_udp: bool,
    pub(super) receiver_diagnostic: receiver_diagnostic::Config,
    /// Session *i* of *N* phase-offsets by `i/N` of one interval. On for the
    /// steady realm (G1's registered process, T02's reason); the storm's
    /// alignment is a separate, deliberate thing and lives in the storm phase.
    pub(super) stagger_sends: bool,
    /// Sessions severed when the storm fires. Zero disables the storm arm.
    pub(super) storm_cohort: usize,
    pub(super) storm_reconnect_delay: Duration,
    pub(super) storm_window: Duration,
    /// Post-storm steady window, so the realm is seen to re-stabilize.
    pub(super) post_storm: Duration,
    /// Permits the reconnect may use. **Zero means no pool**, which is the
    /// registered configuration: a pool is a semaphore, and a semaphore is what
    /// the retracted accept-rate figures were actually measuring.
    pub(super) storm_concurrency: usize,
    /// Sharded arms: shard count of the deployment (`MAX_INSTANCES`). Enables
    /// the client-chosen opening DCID and per-shard attribution.
    pub(super) shard_count: Option<u32>,
    /// Sharded arms: draw opening DCIDs that place on this sockarray slot
    /// (server id = slot + 1).
    pub(super) target_slot: Option<u32>,
    /// Opening DCID length; 20 is registered, 11 is the negative control.
    pub(super) dcid_len: usize,
    /// Only `raid-subscriber` sessions send RAID_JOIN, each carrying a member
    /// token, and a realm process refuses a passive tail.
    pub(super) raid_membership_explicit: bool,
    /// Sever at a barrier-coordinated instant; open the storm window one
    /// reconnect delay later (see `PHASE_SEVER`).
    pub(super) storm_anchored: bool,
}

impl Options {
    pub(super) fn arms_enabled(&self) -> bool {
        self.shard_count.is_some() || self.raid_membership_explicit || self.storm_anchored
    }

    /// The DCID plan of a sharded run, refused when its shape is not one.
    pub(super) fn dcid_plan(&self) -> Result<Option<DcidPlan>, String> {
        self.shard_count
            .map(|shard_count| DcidPlan::new(self.dcid_len, shard_count, self.target_slot))
            .transpose()
    }

    pub(super) fn defaults() -> Options {
        let sessions = 100;
        Options {
            role: Role::Realm,
            url: DEFAULT_URL.to_string(),
            sessions,
            active_workload_sessions: None,
            driving_sessions: sessions,
            endpoints: 1,
            bind_default: false,
            fixed_source_port_base: None,
            endpoint_config: EndpointConfig::DEFAULT,
            connect_concurrency: 500,
            connect_rate_per_sec: 0,
            steady: Duration::from_secs(120),
            drain: Duration::from_millis(DEFAULT_DRAIN_MS),
            idle: Duration::from_secs(30),
            send_interval: Duration::from_millis(250),
            action_every: action_every_nth_tick(),
            payload_bytes: UPSTREAM_PAYLOAD_BYTES,
            connect_timeout: Duration::from_secs(300),
            json_out: None,
            pre_registration_sha256: None,
            started_at: None,
            phase_barrier_id: None,
            phase_barrier_dir: None,
            phase_barrier_party: None,
            phase_barrier_parties: 0,
            phase_barrier_timeout: Duration::from_millis(DEFAULT_PHASE_BARRIER_TIMEOUT_MS),
            phase_barrier: None,
            diagnostic_host_udp: false,
            receiver_diagnostic: receiver_diagnostic::Config::default(),
            stagger_sends: true,
            storm_cohort: 0,
            storm_reconnect_delay: Duration::from_millis(1000),
            storm_window: Duration::from_secs(120),
            post_storm: Duration::from_secs(60),
            storm_concurrency: 0,
            shard_count: None,
            target_slot: None,
            dcid_len: REGISTERED_DCID_LEN,
            raid_membership_explicit: false,
            storm_anchored: false,
        }
    }
}

use super::*;
use crate::latency_probe::monotonic_ns;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub(super) struct PhaseBarrierProof {
    pub(super) id: String,
    pub(super) role: String,
    pub(super) parties: usize,
    pub(super) ready_unix_ms: u64,
    pub(super) ready_monotonic_ns: u64,
    pub(super) release_unix_ms: u64,
    pub(super) release_monotonic_ns: u64,
    pub(super) steady_enter_unix_ms: u64,
    pub(super) steady_enter_monotonic_ns: u64,
}

impl PhaseBarrierProof {
    pub(super) fn to_json(&self) -> String {
        format!(
            concat!(
                "{{",
                "\"id\":\"{}\",",
                "\"role\":\"{}\",",
                "\"parties\":{},",
                "\"readyUnixMs\":{},",
                "\"readyMonotonicNs\":{},",
                "\"releaseUnixMs\":{},",
                "\"releaseMonotonicNs\":{},",
                "\"steadyEnterUnixMs\":{},",
                "\"steadyEnterMonotonicNs\":{}",
                "}}"
            ),
            escape(&self.id),
            escape(&self.role),
            self.parties,
            self.ready_unix_ms,
            self.ready_monotonic_ns,
            self.release_unix_ms,
            self.release_monotonic_ns,
            self.steady_enter_unix_ms,
            self.steady_enter_monotonic_ns
        )
    }
}

pub(super) fn unix_now_ms() -> Result<u64, Box<dyn std::error::Error>> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX))
}

fn validate_phase_barrier_component(
    label: &str,
    value: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if value.is_empty()
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(
            format!("mmo-client: --{label} must use only [A-Za-z0-9._-], got '{value}'").into(),
        );
    }
    Ok(())
}

/// One ready file per party: two parties with the same name would share a
/// file and each count one arrival, so the barrier could never release.
pub(super) fn phase_barrier_ready_name(id: &str, party: &str) -> String {
    format!("{id}.{party}.ready")
}

/// The barrier options, checked as a set. `parse_args` validates them once
/// into `Options::phase_barrier`, so a bad combination is refused before
/// anything connects and each barrier reads the checked values.
#[derive(Clone, Debug)]
pub(super) struct PhaseBarrier {
    id: String,
    dir: String,
    party: String,
    role: Role,
    parties: usize,
    timeout: Duration,
}

pub(super) fn phase_barrier_config(
    options: &Options,
) -> Result<Option<PhaseBarrier>, Box<dyn std::error::Error>> {
    let Some(id) = options.phase_barrier_id.as_deref() else {
        if options.phase_barrier_dir.is_some() || options.phase_barrier_parties > 0 {
            return Err(
                "mmo-client: --phase-barrier-id is required when phase barrier options are set"
                    .into(),
            );
        }
        return Ok(None);
    };
    let Some(dir) = options.phase_barrier_dir.as_deref() else {
        return Err(
            "mmo-client: --phase-barrier-dir is required when --phase-barrier-id is set".into(),
        );
    };
    if options.phase_barrier_parties == 0 {
        return Err(
            "mmo-client: --phase-barrier-parties must be at least 1 when --phase-barrier-id is set"
                .into(),
        );
    }
    validate_phase_barrier_component("phase-barrier-id", id)?;
    let party = options
        .phase_barrier_party
        .as_deref()
        .unwrap_or(options.role.as_str());
    validate_phase_barrier_component("phase-barrier-party", party)?;
    Ok(Some(PhaseBarrier {
        id: id.to_string(),
        dir: dir.to_string(),
        party: party.to_string(),
        role: options.role,
        parties: options.phase_barrier_parties,
        timeout: options.phase_barrier_timeout,
    }))
}

/// Rendezvous at `barrier`, or at its `stage` (a later rendezvous of the same
/// parties).
pub(super) async fn wait_for_phase_barrier(
    barrier: &PhaseBarrier,
    stage: Option<&str>,
) -> Result<PhaseBarrierProof, Box<dyn std::error::Error>> {
    let PhaseBarrier {
        id,
        dir,
        party,
        role,
        parties,
        timeout,
    } = barrier;
    let (role, parties) = (*role, *parties);
    // A later rendezvous of the same parties (the anchored storm's sever)
    // uses its own id, so its ready and release files never collide with the
    // steady-entry barrier's. Stages are fixed names that keep the id valid.
    let staged_id = stage.map(|stage| format!("{id}-{stage}"));
    let id = staged_id.as_deref().unwrap_or(id.as_str());
    fs::create_dir_all(dir)?;
    let dir_path = Path::new(dir);
    let ready_path = dir_path.join(phase_barrier_ready_name(id, party));
    let release_path = dir_path.join(format!("{id}.release"));
    let ready_unix_ms = unix_now_ms()?;
    let ready_monotonic_ns = monotonic_ns();
    fs::write(
        &ready_path,
        format!(
            concat!(
                "role={}\n",
                "parties={}\n",
                "readyUnixMs={}\n",
                "readyMonotonicNs={}\n"
            ),
            role.as_str(),
            parties,
            ready_unix_ms,
            ready_monotonic_ns,
        ),
    )?;
    let deadline = Instant::now() + *timeout;
    let prefix = format!("{id}.");
    let suffix = ".ready";
    let mut release_unix_ms: Option<u64> = None;
    let mut release_monotonic_ns: Option<u64> = None;
    loop {
        if Instant::now() >= deadline {
            return Err(format!(
                "mmo-client: phase barrier timed out waiting for {}/{}, role={}",
                fs::read_dir(dir_path)?
                    .filter_map(Result::ok)
                    .filter(|entry| {
                        entry
                            .file_name()
                            .to_str()
                            .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(suffix))
                    })
                    .count(),
                parties,
                role.as_str()
            )
            .into());
        }
        let ready_count = fs::read_dir(dir_path)?
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(suffix))
            })
            .count();
        if ready_count >= parties {
            let release_value = unix_now_ms()?;
            let release_monotonic_value = monotonic_ns();
            match OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&release_path)
            {
                Ok(mut file) => {
                    writeln!(file, "releaseUnixMs={release_value}")?;
                    writeln!(file, "releaseMonotonicNs={release_monotonic_value}")?;
                    release_unix_ms = Some(release_value);
                    release_monotonic_ns = Some(release_monotonic_value);
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let mut buf = String::new();
                    fs::File::open(&release_path)?.read_to_string(&mut buf)?;
                    for line in buf.lines() {
                        if let Some(value) = line.strip_prefix("releaseUnixMs=") {
                            release_unix_ms = value.parse::<u64>().ok();
                        } else if let Some(value) = line.strip_prefix("releaseMonotonicNs=") {
                            release_monotonic_ns = value.parse::<u64>().ok();
                        }
                    }
                    if release_unix_ms.is_some() && release_monotonic_ns.is_some() {
                        break;
                    }
                }
                Err(err) => return Err(Box::new(err)),
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let release_unix_ms = release_unix_ms
        .ok_or("mmo-client: phase barrier release file existed but was unreadable")?;
    let release_monotonic_ns = release_monotonic_ns
        .ok_or("mmo-client: phase barrier release file omitted releaseMonotonicNs")?;
    Ok(PhaseBarrierProof {
        id: id.to_string(),
        role: role.as_str().to_string(),
        parties,
        ready_unix_ms,
        ready_monotonic_ns,
        release_unix_ms,
        release_monotonic_ns,
        steady_enter_unix_ms: 0,
        steady_enter_monotonic_ns: 0,
    })
}

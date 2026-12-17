use super::*;
use crate::g6_sharding::REGISTERED_DCID_LEN;

pub(super) fn validate_connect_concurrency(value: usize) -> Result<(), Box<dyn std::error::Error>> {
    if value == 0 {
        Err("mmo-client: --connect-concurrency must be a positive integer".into())
    } else {
        Ok(())
    }
}

pub(super) fn validate_active_workload_sessions(
    sessions: usize,
    active: Option<usize>,
) -> Result<usize, Box<dyn std::error::Error>> {
    let resolved = active.unwrap_or(sessions);
    if resolved == 0 || resolved > sessions {
        Err(
            format!("mmo-client: --active-sessions must be in 1..={sessions}, got {resolved}")
                .into(),
        )
    } else {
        Ok(resolved)
    }
}

pub(super) fn session_drives_workload(index: usize, active_workload_sessions: usize) -> bool {
    index < active_workload_sessions
}

/// The sharded arms' option set must be coherent before anything connects:
/// a target or a non-default DCID length means nothing without the shard
/// count, an explicit-membership realm must not carry a passive tail (that
/// tail is what used to send RAID_JOIN), and an anchored storm needs a cohort.
/// A sharded run's storm must be anchored: the legacy storm reconnects
/// without moving the session's shard attribution.
pub(super) fn validate_arms_options(o: &Options) -> Result<(), Box<dyn std::error::Error>> {
    match o.dcid_plan() {
        Some(plan) => plan.validate()?,
        None => {
            if o.target_slot.is_some() || o.dcid_len != REGISTERED_DCID_LEN {
                return Err(
                    "mmo-client: --target-shard and --dcid-len require --shard-count".into(),
                );
            }
        }
    }
    if o.raid_membership_explicit
        && o.role == Role::Realm
        && o.active_workload_sessions
            .is_some_and(|active| active != o.sessions)
    {
        return Err(
            "mmo-client: --raid-membership explicit requires --active-sessions == --sessions for a realm"
                .into(),
        );
    }
    if o.storm_anchored && o.storm_cohort == 0 {
        return Err("mmo-client: --storm-timeline anchored requires --storm-cohort > 0".into());
    }
    if o.shard_count.is_some() && o.storm_cohort > 0 && !o.storm_anchored {
        return Err(
            "mmo-client: --shard-count with --storm-cohort requires --storm-timeline anchored"
                .into(),
        );
    }
    Ok(())
}

pub(super) fn validate_pre_registration_sha256(
    value: Option<&str>,
) -> Result<String, Box<dyn std::error::Error>> {
    let Some(sha) = value else {
        return Err(
            "mmo-client: --preregistration-sha256 is required for mmo-client/2 reports".into(),
        );
    };
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "mmo-client: --preregistration-sha256 must be 64 hex chars, got '{sha}'"
        )
        .into());
    }
    Ok(sha.to_string())
}

pub(super) fn validate_started_at(
    value: Option<&str>,
) -> Result<String, Box<dyn std::error::Error>> {
    let Some(started_at) = value else {
        return Err("mmo-client: --started-at is required for mmo-client/2 reports".into());
    };
    let bytes = started_at.as_bytes();
    let is_digits = |slice: &[u8]| slice.iter().all(u8::is_ascii_digit);
    let parse_u32 =
        |slice: &[u8]| -> Option<u32> { std::str::from_utf8(slice).ok()?.parse::<u32>().ok() };
    let is_leap_year = |year: u32| {
        (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
    };
    let fractional = if bytes.len() == 20 {
        &[][..]
    } else if bytes.len() > 21 && bytes[19] == b'.' {
        &bytes[20..bytes.len() - 1]
    } else {
        &[0u8][..]
    };
    let year = bytes.get(0..4).and_then(parse_u32);
    let month = bytes.get(5..7).and_then(parse_u32);
    let day = bytes.get(8..10).and_then(parse_u32);
    let hour = bytes.get(11..13).and_then(parse_u32);
    let minute = bytes.get(14..16).and_then(parse_u32);
    let second = bytes.get(17..19).and_then(parse_u32);
    let max_day = match month {
        Some(1 | 3 | 5 | 7 | 8 | 10 | 12) => Some(31),
        Some(4 | 6 | 9 | 11) => Some(30),
        Some(2) => Some(if year.is_some_and(is_leap_year) {
            29
        } else {
            28
        }),
        _ => None,
    };
    let valid = bytes.len() >= 20
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && is_digits(&bytes[0..4])
        && is_digits(&bytes[5..7])
        && is_digits(&bytes[8..10])
        && is_digits(&bytes[11..13])
        && is_digits(&bytes[14..16])
        && is_digits(&bytes[17..19])
        && matches!(bytes.last(), Some(b'Z'))
        && (bytes.len() == 20 || (!fractional.is_empty() && is_digits(fractional)))
        && month.is_some_and(|value| (1..=12).contains(&value))
        && day
            .zip(max_day)
            .is_some_and(|(value, limit)| (1..=limit).contains(&value))
        && hour.is_some_and(|value| value <= 23)
        && minute.is_some_and(|value| value <= 59)
        && second.is_some_and(|value| value <= 59);
    if !valid {
        return Err(format!(
            "mmo-client: --started-at must be an RFC3339 UTC timestamp, got '{started_at}'"
        )
        .into());
    }
    Ok(started_at.to_string())
}

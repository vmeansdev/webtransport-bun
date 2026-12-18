use super::*;
use crate::latency_probe::STAMP_BYTES_V3;
use std::time::Duration;

fn parse_or_default<T>(flag: &str, raw: Option<String>, default: T) -> T
where
    T: std::str::FromStr + Copy,
    <T as std::str::FromStr>::Err: std::fmt::Display,
{
    match raw {
        Some(v) => match v.parse::<T>() {
            Ok(parsed) => parsed,
            Err(e) => {
                eprintln!("mmo-client: invalid value for {flag} ('{v}'): {e}; using default");
                default
            }
        },
        None => default,
    }
}

/* -------------------------------------------------------------------------- */
/* Entry                                                                       */
/* -------------------------------------------------------------------------- */

pub(super) fn parse_strict<T>(
    flag: &str,
    raw: Option<String>,
) -> Result<T, Box<dyn std::error::Error>>
where
    T: std::str::FromStr,
    <T as std::str::FromStr>::Err: std::fmt::Display,
{
    let value = raw.ok_or_else(|| format!("mmo-client: {flag} requires a value"))?;
    value.parse::<T>().map_err(|error| {
        format!("mmo-client: invalid value for {flag} ('{value}'): {error}").into()
    })
}

pub(super) fn parse_args() -> Result<Options, Box<dyn std::error::Error>> {
    parse_args_from(std::env::args().skip(1))
}

pub(super) fn parse_args_from(
    mut args: impl Iterator<Item = String>,
) -> Result<Options, Box<dyn std::error::Error>> {
    let mut o = Options::defaults();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--role" => {
                let raw = args.next().unwrap_or_default();
                match Role::parse(&raw) {
                    Some(r) => o.role = r,
                    None => eprintln!("mmo-client: unknown --role '{raw}'; using realm"),
                }
            }
            "--url" => o.url = args.next().unwrap_or_else(|| DEFAULT_URL.to_string()),
            "--sessions" => o.sessions = parse_or_default("--sessions", args.next(), o.sessions),
            "--active-sessions" => {
                o.active_workload_sessions = Some(parse_strict("--active-sessions", args.next())?);
            }
            "--endpoints" => {
                o.endpoints = parse_strict("--endpoints", args.next())?;
            }
            "--bind-default" => o.bind_default = true,
            "--fixed-source-port-base" => {
                o.fixed_source_port_base =
                    Some(parse_strict("--fixed-source-port-base", args.next())?);
            }
            "--connect-concurrency" => {
                o.connect_concurrency = parse_strict("--connect-concurrency", args.next())?;
            }
            "--connect-rate-per-sec" => {
                o.connect_rate_per_sec = parse_strict("--connect-rate-per-sec", args.next())?;
            }
            "--steady-secs" => {
                o.steady = Duration::from_secs(parse_or_default(
                    "--steady-secs",
                    args.next(),
                    o.steady.as_secs(),
                ))
            }
            "--drain-ms" => {
                o.drain = Duration::from_millis(parse_or_default(
                    "--drain-ms",
                    args.next(),
                    o.drain.as_millis() as u64,
                ))
            }
            "--idle-secs" => {
                o.idle = Duration::from_secs(parse_or_default(
                    "--idle-secs",
                    args.next(),
                    o.idle.as_secs(),
                ))
            }
            "--send-interval-ms" => {
                o.send_interval = Duration::from_millis(
                    parse_or_default(
                        "--send-interval-ms",
                        args.next(),
                        o.send_interval.as_millis() as u64,
                    )
                    .max(1),
                )
            }
            "--action-every" => {
                o.action_every = parse_or_default("--action-every", args.next(), o.action_every)
            }
            "--payload-bytes" => {
                o.payload_bytes = parse_or_default("--payload-bytes", args.next(), o.payload_bytes)
                    // Every upstream datagram carries a version-3 stamp; a
                    // payload too short to hold one is not a smaller
                    // measurement, it is no measurement.
                    .max(STAMP_BYTES_V3)
            }
            "--connect-timeout-secs" => {
                o.connect_timeout = Duration::from_secs(parse_or_default(
                    "--connect-timeout-secs",
                    args.next(),
                    o.connect_timeout.as_secs(),
                ))
            }
            "--json-out" => o.json_out = args.next(),
            "--preregistration-sha256" => o.pre_registration_sha256 = args.next(),
            "--started-at" => o.started_at = args.next(),
            "--phase-barrier-id" => o.phase_barrier_id = args.next(),
            "--phase-barrier-dir" => o.phase_barrier_dir = args.next(),
            "--phase-barrier-party" => o.phase_barrier_party = args.next(),
            "--phase-barrier-parties" => {
                o.phase_barrier_parties = parse_or_default(
                    "--phase-barrier-parties",
                    args.next(),
                    o.phase_barrier_parties,
                )
            }
            "--phase-barrier-timeout-ms" => {
                o.phase_barrier_timeout = Duration::from_millis(parse_or_default(
                    "--phase-barrier-timeout-ms",
                    args.next(),
                    o.phase_barrier_timeout.as_millis() as u64,
                ))
            }
            "--diagnostic-host-udp" => o.diagnostic_host_udp = true,
            "--receiver-diagnostic-fd" => o.receiver_diagnostic.set_fd(args.next())?,
            "--receiver-diagnostic-token" => o.receiver_diagnostic.set_token(args.next())?,
            "--no-stagger" => o.stagger_sends = false,
            "--storm-cohort" => {
                o.storm_cohort = parse_or_default("--storm-cohort", args.next(), o.storm_cohort)
            }
            "--storm-reconnect-delay-ms" => {
                o.storm_reconnect_delay = Duration::from_millis(parse_or_default(
                    "--storm-reconnect-delay-ms",
                    args.next(),
                    o.storm_reconnect_delay.as_millis() as u64,
                ))
            }
            "--storm-window-secs" => {
                o.storm_window = Duration::from_secs(parse_or_default(
                    "--storm-window-secs",
                    args.next(),
                    o.storm_window.as_secs(),
                ))
            }
            "--post-storm-secs" => {
                o.post_storm = Duration::from_secs(parse_or_default(
                    "--post-storm-secs",
                    args.next(),
                    o.post_storm.as_secs(),
                ))
            }
            "--storm-concurrency" => {
                o.storm_concurrency =
                    parse_or_default("--storm-concurrency", args.next(), o.storm_concurrency)
            }
            "--send-interval-us" => {
                let micros: u64 = parse_strict("--send-interval-us", args.next())?;
                if micros == 0 {
                    return Err("mmo-client: --send-interval-us must be positive".into());
                }
                o.send_interval = Duration::from_micros(micros);
            }
            "--shard-count" => o.shard_count = Some(parse_strict("--shard-count", args.next())?),
            "--target-shard" => o.target_slot = Some(parse_strict("--target-shard", args.next())?),
            "--dcid-len" => o.dcid_len = parse_strict("--dcid-len", args.next())?,
            "--raid-membership" => {
                o.raid_membership_explicit = match args.next().as_deref() {
                    Some("explicit") => true,
                    Some("legacy") => false,
                    other => {
                        return Err(format!(
                        "mmo-client: --raid-membership must be explicit or legacy, got {other:?}"
                    )
                        .into())
                    }
                }
            }
            "--storm-timeline" => {
                o.storm_anchored = match args.next().as_deref() {
                    Some("anchored") => true,
                    Some("legacy") => false,
                    other => {
                        return Err(format!(
                            "mmo-client: --storm-timeline must be anchored or legacy, got {other:?}"
                        )
                        .into())
                    }
                }
            }
            _ => {}
        }
    }
    validate_connect_concurrency(o.connect_concurrency)?;
    validate_arms_options(&o)?;
    o.phase_barrier = phase_barrier_config(&o)?;
    o.receiver_diagnostic.validate(o.endpoints)?;
    o.driving_sessions = validate_active_workload_sessions(o.sessions, o.active_workload_sessions)?;
    o.endpoint_config = validate_endpoint_configuration(
        o.endpoints,
        o.bind_default,
        o.fixed_source_port_base,
        current_nofile_soft_limit(),
    )?;
    Ok(o)
}

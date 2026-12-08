//! Egress pacer knob parsing and runtime config reconciliation.

use super::*;

/// One integer knob, read: unset (or empty), a value in `min..=max`, or why it
/// is invalid. Pure so the rules are testable without the process memo.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Knob {
    Unset,
    Value(u64),
    Invalid(String),
}

pub(crate) fn parse_knob(name: &str, raw: Option<&str>, min: u64, max: u64) -> Knob {
    let Some(raw) = raw.map(str::trim) else {
        return Knob::Unset;
    };
    if raw.is_empty() {
        return Knob::Unset;
    }
    match raw.parse::<u64>() {
        Ok(v) if (min..=max).contains(&v) => Knob::Value(v),
        _ => Knob::Invalid(format!(
            "{name} must be an integer {min}..={max}, got '{raw}'"
        )),
    }
}

/// The `egressPacer` option, bounds-checked: `pps` 1..=[`PPS_MAX`], `clump`
/// 1..=64, `queueMs` 1..=[`QUEUE_MS_MAX`]. The facade checks the same bounds;
/// this is the backstop for a caller that reaches the addon directly.
pub(crate) fn option_config(
    pps: Option<u64>,
    clump: Option<u64>,
    queue_ms: Option<u64>,
) -> Result<PacerConfig, String> {
    let pps = pps
        .filter(|v| (1..=PPS_MAX).contains(v))
        .ok_or_else(|| format!("egressPacer.pps must be an integer 1..={PPS_MAX}"))?;
    if clump.is_some_and(|v| !(1..=CLUMP_MAX as u64).contains(&v)) {
        return Err(format!(
            "egressPacer.clump must be an integer 1..={CLUMP_MAX}"
        ));
    }
    if queue_ms.is_some_and(|v| !(1..=QUEUE_MS_MAX).contains(&v)) {
        return Err(format!(
            "egressPacer.queueMs must be an integer 1..={QUEUE_MS_MAX}"
        ));
    }
    Ok(pacer_config(pps, clump, queue_ms))
}

/// A configuration with the same clamps and defaults whichever source it came
/// from. `pps` must be non-zero.
pub(crate) fn pacer_config(pps: u64, clump: Option<u64>, queue_ms: Option<u64>) -> PacerConfig {
    PacerConfig {
        pps,
        clump: clump
            .map(|v| (v as usize).clamp(1, CLUMP_MAX))
            .unwrap_or(CLUMP_DEFAULT),
        queue_ms: queue_ms.unwrap_or(QUEUE_MS_DEFAULT).max(1),
    }
}

/// Install the `egressPacer` server option as the process-wide configuration.
///
/// The option wins over the environment when it arrives first. Asking again
/// for the identical configuration is fine (several servers in one process may
/// all pass it); asking for a different one, or for a pacer after the process
/// already resolved "off", is refused rather than silently ignored.
///
/// Call it only once the server that asked has been created (TLS parsed,
/// socket bound): a `createServer` that fails must not consume the process's
/// one configuration. [`check_config`] is the non-committing pre-flight.
pub(crate) fn install_config(wanted: PacerConfig) -> Result<(), String> {
    reconcile(CONFIG.get_or_init(|| Some(wanted)).as_ref(), &wanted)
}

/// Would [`install_config`] accept `wanted` right now? Commits nothing.
pub(crate) fn check_config(wanted: &PacerConfig) -> Result<(), String> {
    match CONFIG.get() {
        None => Ok(()),
        Some(resolved) => reconcile(resolved.as_ref(), wanted),
    }
}

pub(super) fn reconcile(
    resolved: Option<&PacerConfig>,
    wanted: &PacerConfig,
) -> Result<(), String> {
    match resolved {
        Some(c) if c == wanted => Ok(()),
        Some(c) => Err(format!(
            "egressPacer {{ pps: {}, clump: {}, queueMs: {} }} conflicts with the process-wide egress pacer already configured as {{ pps: {}, clump: {}, queueMs: {} }}; the pacer has one schedule per process",
            wanted.pps, wanted.clump, wanted.queue_ms, c.pps, c.clump, c.queue_ms
        )),
        None => Err(
            "egressPacer cannot be enabled: this process already resolved the egress pacer as off (no option and no WEBTRANSPORT_PACER_PPS when it was first used)"
                .to_string(),
        ),
    }
}

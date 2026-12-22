use std::time::Duration;

pub(super) const DEFAULT_URL: &str = "https://127.0.0.1:4433";
pub(super) const DEFAULT_SESSIONS: usize = 100;
pub(super) const DEFAULT_DURATION_SECS: u64 = 30;
pub(super) const DEFAULT_DATAGRAMS_PER_SEC: u64 = 1000;
pub(super) const DEFAULT_STREAMS_PER_SEC: u64 = 10;
pub(super) const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const JOIN_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const JOIN_POLL_INTERVAL: Duration = Duration::from_millis(50);
pub(super) const JOIN_ABORT_WAIT: Duration = Duration::from_secs(1);
/// Per-probe echo deadline. 2s is ample locally, but a shared CI runner
/// handshaking hundreds of concurrent sessions can push a single echo past it;
/// `LOAD_CLIENT_PROBE_TIMEOUT_MS` gives such lanes headroom without relaxing
/// the load-phase error contract (a probe that never echoes still fails).
pub(super) fn probe_timeout() -> Duration {
    std::env::var("LOAD_CLIENT_PROBE_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(2))
}
pub(super) const LOAD_DRAIN_GRACE: Duration = Duration::from_millis(250);
pub(super) const DEFAULT_MAX_SESSION_ERRORS: u64 = 0;
pub(super) const DEFAULT_MAX_DATAGRAM_ERRORS: u64 = 0;
pub(super) const DEFAULT_MAX_STREAM_ERRORS: u64 = 0;
pub(super) const DEFAULT_RECONNECT_HOLD_MS: u64 = 1_000;
/// 0 keeps the legacy tiny string payloads; a positive value pads every load
/// datagram to exactly that many bytes for bandwidth-oriented runs.
pub(super) const DEFAULT_PAYLOAD_BYTES: usize = 0;
/// 64 Hz is the competitive-FPS default and the one the latency axis registers.
pub(super) const DEFAULT_TICK_HZ: u64 = 64;
/// Floor on the uniform arm's wake period, applied to latency-stamped runs
/// only. Comfortably above the ~1 ms timer granularity both Linux and macOS
/// give tokio, so a requested rate above ~500/s/session is actually produced
/// instead of quietly halved.
pub(super) const MIN_UNIFORM_PERIOD_NS: u64 = 2_000_000;
pub(super) const RECONNECT_ERROR_BACKOFF: Duration = Duration::from_millis(50);
pub(super) const PROBE_DATAGRAM_PREFIX: &str = "probe:datagram-echo:";
pub(super) const PROBE_UNI_ECHO_PREFIX: &str = "probe:uni-echo:";
pub(super) const PROBE_UNI_STOP_PREFIX: &str = "probe:uni-stop:";
pub(super) const PROBE_BIDI_ECHO_PREFIX: &str = "probe:bidi-echo:";
pub(super) const PROBE_BIDI_RESET_PREFIX: &str = "probe:bidi-reset:";
pub(super) const LOAD_UNI_PREFIX: &str = "load:uni:";
pub(super) const LOAD_BIDI_PREFIX: &str = "load:bidi:";

/// How the load client spaces its datagrams in time.
///
/// `Uniform` is the shape every previous bench used: one datagram per interval,
/// with each session phase-offset so arrivals spread out. `Tick` is the game
/// server shape: every session fires its whole per-tick quota back-to-back at
/// the *same* shared deadline, then goes quiet. Same aggregate rate, completely
/// different arrival process — best case for batch fill, worst case for the tail.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ArrivalProfile {
    #[default]
    Uniform,
    Tick,
}

impl ArrivalProfile {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Uniform => "uniform",
            Self::Tick => "tick",
        }
    }

    /// Session `index` of `sessions`' phase offset in one send period.
    /// Uniform spreads sessions evenly across the period; tick deliberately
    /// does not. A caller only asks for an index below `sessions`, so
    /// `sessions > 0` whenever this runs.
    pub(super) fn offset_ns(self, period_ns: u64, index: usize, sessions: usize) -> u64 {
        match self {
            Self::Uniform => period_ns * index as u64 / sessions as u64,
            Self::Tick => 0,
        }
    }
}

pub(super) fn parse_arrival_profile(raw: Option<&str>) -> ArrivalProfile {
    match raw {
        Some("uniform") | None => ArrivalProfile::Uniform,
        Some("tick") => ArrivalProfile::Tick,
        Some(other) => {
            eprintln!("load-client: invalid value for --arrival ('{other}'); using default");
            ArrivalProfile::Uniform
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ClientMode {
    #[default]
    Load,
    Reconnect,
}

impl ClientMode {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Reconnect => "reconnect",
        }
    }
}

pub(super) fn parse_client_mode(raw: Option<&str>) -> ClientMode {
    match raw {
        Some("load") | None => ClientMode::Load,
        Some("reconnect") => ClientMode::Reconnect,
        Some(other) => {
            eprintln!("load-client: invalid value for --mode ('{other}'); using default");
            ClientMode::Load
        }
    }
}

pub(super) fn parse_or_default<T>(flag: &str, raw: Option<String>, default: T) -> T
where
    T: std::str::FromStr + Copy,
    <T as std::str::FromStr>::Err: std::fmt::Display,
{
    match raw {
        Some(v) => match v.parse::<T>() {
            Ok(parsed) => parsed,
            Err(e) => {
                eprintln!("load-client: invalid value for {flag} ('{v}'): {e}; using default");
                default
            }
        },
        None => default,
    }
}

/// Only the load clock sends groups, in whole nanosecond slots, and the window
/// must hold whole groups so the scheduled count stays exact.
pub(super) fn check_datagram_group(cli: &super::Cli, diagnostics: bool) -> Result<(), String> {
    let (group, rate) = (cli.datagram_group, cli.datagrams_per_sec);
    let clocked = super::deadline::eligible(
        cli.arrival,
        cli.latency_stamp,
        cli.payload_bytes,
        rate,
        cli.streams_per_sec,
    );
    let reason = if group <= 1 {
        return Ok(());
    } else if cli.mode != ClientMode::Load {
        "needs --mode load"
    } else if diagnostics {
        "cannot run with LOAD_SCHEDULE_DIAGNOSTICS"
    } else if rate < 200 {
        "needs --datagrams-per-sec >= 200"
    } else if !clocked {
        "needs uniform, unstamped, unpadded datagrams with streams or at 1000/s"
    } else if !group
        .checked_mul(1_000_000_000)
        .is_some_and(|ns| ns.is_multiple_of(rate))
    {
        "needs a whole number of nanoseconds per group"
    } else if !cli
        .duration_secs
        .checked_mul(rate)
        .is_some_and(|total| total.is_multiple_of(group))
    {
        "needs a whole number of groups in --duration"
    } else {
        return Ok(());
    };
    Err(format!("--datagram-group {group} {reason}"))
}

#[derive(Clone, Copy)]
pub(super) struct ErrorBudgets {
    pub(super) max_session_errors: u64,
    pub(super) max_datagram_errors: u64,
    pub(super) max_stream_errors: u64,
}

pub(super) struct RunOptions<'a> {
    pub(super) mode: ClientMode,
    pub(super) url: &'a str,
    pub(super) num_sessions: usize,
    pub(super) ramp: Duration,
    pub(super) duration: Duration,
    pub(super) datagrams_per_sec: u64,
    pub(super) streams_per_sec: u64,
    pub(super) reconnect_hold: Duration,
    pub(super) skip_probes: bool,
    pub(super) payload_bytes: usize,
    pub(super) arrival: ArrivalProfile,
    pub(super) tick_hz: u64,
    pub(super) latency_stamp: bool,
    pub(super) datagram_group: u64,
    pub(super) budgets: ErrorBudgets,
}

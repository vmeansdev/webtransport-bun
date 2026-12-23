use super::*;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub(super) struct Options {
    pub(super) port: u16,
    pub(super) sessions: usize,
    pub(super) cert_pem: PathBuf,
    pub(super) key_pem: PathBuf,
    pub(super) duration_secs: u64,
    pub(super) idle_secs: u64,
    pub(super) drain_ms: u64,
    pub(super) server_settings: ServerSettings,
    pub(super) phase_path: Option<PathBuf>,
    pub(super) summary_json: Option<PathBuf>,
    pub(super) ready_path: Option<PathBuf>,
}

impl Options {
    pub(super) fn parse() -> Result<Self, String> {
        Self::parse_from(std::env::args().skip(1))
    }

    pub(super) fn parse_from<I>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = String>,
    {
        let mut args = args.into_iter();
        let mut port = DEFAULT_PORT;
        let mut sessions = None;
        let mut cert_pem = None;
        let mut key_pem = None;
        let mut duration_secs = DEFAULT_DURATION_SECS;
        let mut idle_secs = DEFAULT_IDLE_SECS;
        let mut drain_ms = DEFAULT_DRAIN_MS;
        let mut phase_path = None;
        let mut summary_json = None;
        let mut ready_path = None;
        let mut max_sessions = None;
        let mut max_handshakes_in_flight = None;
        let mut max_streams_per_session_bidi = None;
        let mut max_streams_per_session_uni = None;
        let mut max_streams_global = None;
        let mut max_datagram_size = None;
        let mut max_queued_bytes_per_session = None;
        let mut max_queued_bytes_per_stream = None;
        let mut idle_timeout_ms = None;
        let mut handshakes_per_sec = None;
        let mut handshakes_burst = None;
        let mut handshakes_burst_per_prefix = None;
        let mut streams_per_sec = None;
        let mut streams_burst = None;
        let mut datagrams_per_sec = None;
        let mut datagrams_burst = None;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--port" => {
                    port = parse_arg::<u16>(&mut args, "--port")?;
                }
                "--sessions" => {
                    sessions = Some(parse_arg::<usize>(&mut args, "--sessions")?);
                }
                "--cert-pem" => {
                    cert_pem = Some(PathBuf::from(parse_string_arg(&mut args, "--cert-pem")?));
                }
                "--key-pem" => {
                    key_pem = Some(PathBuf::from(parse_string_arg(&mut args, "--key-pem")?));
                }
                "--duration-secs" => {
                    duration_secs = parse_arg::<u64>(&mut args, "--duration-secs")?;
                }
                "--idle-secs" => {
                    idle_secs = parse_arg::<u64>(&mut args, "--idle-secs")?;
                }
                "--drain-ms" => {
                    drain_ms = parse_arg::<u64>(&mut args, "--drain-ms")?;
                }
                "--max-sessions" => {
                    max_sessions = Some(parse_arg::<usize>(&mut args, "--max-sessions")?);
                }
                "--max-handshakes-in-flight" => {
                    max_handshakes_in_flight =
                        Some(parse_arg::<usize>(&mut args, "--max-handshakes-in-flight")?);
                }
                "--max-streams-per-session-bidi" => {
                    max_streams_per_session_bidi = Some(parse_arg::<u64>(
                        &mut args,
                        "--max-streams-per-session-bidi",
                    )?);
                }
                "--max-streams-per-session-uni" => {
                    max_streams_per_session_uni = Some(parse_arg::<u64>(
                        &mut args,
                        "--max-streams-per-session-uni",
                    )?);
                }
                "--max-streams-global" => {
                    max_streams_global = Some(parse_arg::<u64>(&mut args, "--max-streams-global")?);
                }
                "--max-datagram-size" => {
                    max_datagram_size = Some(parse_arg::<usize>(&mut args, "--max-datagram-size")?);
                }
                "--max-queued-bytes-per-session" => {
                    max_queued_bytes_per_session = Some(parse_arg::<usize>(
                        &mut args,
                        "--max-queued-bytes-per-session",
                    )?);
                }
                "--max-queued-bytes-per-stream" => {
                    max_queued_bytes_per_stream = Some(parse_arg::<usize>(
                        &mut args,
                        "--max-queued-bytes-per-stream",
                    )?);
                }
                "--idle-timeout-ms" => {
                    idle_timeout_ms = Some(parse_arg::<u64>(&mut args, "--idle-timeout-ms")?);
                }
                "--handshakes-per-sec" => {
                    handshakes_per_sec = Some(parse_arg::<u64>(&mut args, "--handshakes-per-sec")?);
                }
                "--handshakes-burst" => {
                    handshakes_burst = Some(parse_arg::<u64>(&mut args, "--handshakes-burst")?);
                }
                "--handshakes-burst-per-prefix" => {
                    handshakes_burst_per_prefix = Some(parse_arg::<u64>(
                        &mut args,
                        "--handshakes-burst-per-prefix",
                    )?);
                }
                "--streams-per-sec" => {
                    streams_per_sec = Some(parse_arg::<u64>(&mut args, "--streams-per-sec")?);
                }
                "--streams-burst" => {
                    streams_burst = Some(parse_arg::<u64>(&mut args, "--streams-burst")?);
                }
                "--datagrams-per-sec" => {
                    datagrams_per_sec = Some(parse_arg::<u64>(&mut args, "--datagrams-per-sec")?);
                }
                "--datagrams-burst" => {
                    datagrams_burst = Some(parse_arg::<u64>(&mut args, "--datagrams-burst")?);
                }
                "--phase-path" => {
                    phase_path = Some(PathBuf::from(parse_string_arg(&mut args, "--phase-path")?));
                }
                "--summary-json" => {
                    summary_json = Some(PathBuf::from(parse_string_arg(
                        &mut args,
                        "--summary-json",
                    )?));
                }
                "--ready-path" => {
                    ready_path = Some(PathBuf::from(parse_string_arg(&mut args, "--ready-path")?));
                }
                other => return Err(format!("g6-server: unknown flag {other}")),
            }
        }
        let sessions = sessions.ok_or("g6-server: --sessions is required")?;
        let defaults = ServerSettings::for_sessions(sessions);
        Ok(Self {
            port,
            sessions,
            cert_pem: cert_pem.ok_or("g6-server: --cert-pem is required")?,
            key_pem: key_pem.ok_or("g6-server: --key-pem is required")?,
            duration_secs,
            idle_secs,
            drain_ms,
            server_settings: ServerSettings {
                limits: LimitSettings {
                    max_sessions: max_sessions.unwrap_or(defaults.limits.max_sessions),
                    max_handshakes_in_flight: max_handshakes_in_flight
                        .unwrap_or(defaults.limits.max_handshakes_in_flight),
                    max_streams_per_session_bidi: max_streams_per_session_bidi
                        .unwrap_or(defaults.limits.max_streams_per_session_bidi),
                    max_streams_per_session_uni: max_streams_per_session_uni
                        .unwrap_or(defaults.limits.max_streams_per_session_uni),
                    max_streams_global: max_streams_global
                        .unwrap_or(defaults.limits.max_streams_global),
                    max_datagram_size: max_datagram_size
                        .unwrap_or(defaults.limits.max_datagram_size),
                    max_queued_bytes_per_session: max_queued_bytes_per_session
                        .unwrap_or(defaults.limits.max_queued_bytes_per_session),
                    max_queued_bytes_per_stream: max_queued_bytes_per_stream
                        .unwrap_or(defaults.limits.max_queued_bytes_per_stream),
                    idle_timeout_ms: idle_timeout_ms.unwrap_or(defaults.limits.idle_timeout_ms),
                },
                rate_limits: RateLimitSettings {
                    handshakes_per_sec: handshakes_per_sec
                        .unwrap_or(defaults.rate_limits.handshakes_per_sec),
                    handshakes_burst: handshakes_burst
                        .unwrap_or(defaults.rate_limits.handshakes_burst),
                    handshakes_burst_per_prefix: handshakes_burst_per_prefix
                        .unwrap_or(defaults.rate_limits.handshakes_burst_per_prefix),
                    streams_per_sec: streams_per_sec
                        .unwrap_or(defaults.rate_limits.streams_per_sec),
                    streams_burst: streams_burst.unwrap_or(defaults.rate_limits.streams_burst),
                    datagrams_per_sec: datagrams_per_sec
                        .unwrap_or(defaults.rate_limits.datagrams_per_sec),
                    datagrams_burst: datagrams_burst
                        .unwrap_or(defaults.rate_limits.datagrams_burst),
                },
            },
            phase_path,
            summary_json,
            ready_path,
        })
    }
}

fn parse_string_arg(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("g6-server: {flag} requires a value"))
}

fn parse_arg<T>(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<T, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    parse_string_arg(args, flag)?
        .parse()
        .map_err(|e| format!("g6-server: invalid {flag}: {e}"))
}

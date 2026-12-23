//! What the library needs from the process it runs in: the values of its
//! unsupported tuning knobs, and somewhere to write a report nobody else
//! hears. The host supplies both; without a host every knob is unset and
//! nothing is written.

use std::fmt;
use std::sync::OnceLock;

type Knob = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;
type Report = Box<dyn Fn(fmt::Arguments<'_>) + Send + Sync>;

pub struct ProcessConfig {
    /// The raw value of a knob, by its `WEBTRANSPORT_*` name. Most knobs are
    /// asked for once and remembered; the ones documented as read again are
    /// asked for each time, from any thread.
    pub knob: Knob,
    /// Writes one line, without its line ending. Called from any thread,
    /// panic handlers included, so it must not panic.
    pub report: Report,
}

static CONFIG: OnceLock<ProcessConfig> = OnceLock::new();

/// Installs the process's configuration. The first one stays: a later one is
/// handed back. Call it before anything else, or a knob may already have been
/// taken as unset.
pub fn configure(config: ProcessConfig) -> Result<(), ProcessConfig> {
    CONFIG.set(config)
}

#[cfg(not(test))]
fn config() -> Option<&'static ProcessConfig> {
    CONFIG.get()
}

/// The library's own tests have no host, and stand in for one that passes on
/// its environment and stderr.
#[cfg(test)]
#[expect(clippy::unnecessary_wraps, reason = "matches the function it replaces")]
fn config() -> Option<&'static ProcessConfig> {
    Some(CONFIG.get_or_init(|| ProcessConfig {
        knob: Box::new(|name| {
            assert!(KNOBS.contains(&name), "{name} is missing from KNOBS");
            std::env::var(name).ok()
        }),
        report: Box::new(|line| {
            let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("{line}\n"));
        }),
    }))
}

/// Every knob the library asks for.
pub const KNOBS: &[&str] = &[
    "WEBTRANSPORT_CLIENT_DATAGRAM_RETAIN",
    "WEBTRANSPORT_LOG_EXPECTED_CHANNEL_CLOSES",
    "WEBTRANSPORT_NATIVE_ACK_CADENCE",
    "WEBTRANSPORT_NATIVE_REFLECT_RING_BYPASS",
    "WEBTRANSPORT_NATIVE_SEND_PATH_DIAGNOSTICS",
    "WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME",
    "WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES",
    "WEBTRANSPORT_NATIVE_SERVER_WORKERS",
    "WEBTRANSPORT_NATIVE_STDERR_WARNINGS",
    "WEBTRANSPORT_NATIVE_UDP_SEND_BATCH",
    "WEBTRANSPORT_NATIVE_UDP_SEND_BATCH_WAIT_US",
    "WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE",
    "WEBTRANSPORT_PACER_CLUMP",
    "WEBTRANSPORT_PACER_NICE",
    "WEBTRANSPORT_PACER_PPS",
    "WEBTRANSPORT_PACER_QUEUE_MS",
    "WEBTRANSPORT_PACER_SCHED",
    "WEBTRANSPORT_VERBOSE_PANICS",
];

pub fn knob(name: &str) -> Option<String> {
    (config()?.knob)(name)
}

pub fn write_report(line: fmt::Arguments<'_>) {
    if let Some(config) = config() {
        (config.report)(line);
    }
}

/// [`write_report`] with the arguments of `println!`.
#[macro_export]
macro_rules! report {
    ($($arg:tt)*) => { $crate::process::write_report(format_args!($($arg)*)) };
}
pub use report;

/// Reports an invalid value of an unsupported tuning knob.
pub(crate) fn warn_invalid_knob(message: &str, default: &str) {
    report!(
        "webtransport-native: warning: {message}; ignoring it and using the default ({default})"
    );
}

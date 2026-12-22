//! Native log events: their level, whether their text may be shown, and
//! where they go (a JavaScript listener, and stderr in diagnostic runs).

use crate::close_info::LogEvent;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

impl LogLevel {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }

    /// What a listener without `debug` sees instead of the text.
    fn redacted_text(self) -> &'static str {
        match self {
            Self::Error => "native error (redacted)",
            Self::Warn => "native warning (redacted)",
            Self::Info => "native info",
            Self::Debug => "native debug",
        }
    }

    fn reaches_stderr(self) -> bool {
        match self {
            Self::Error | Self::Warn => true,
            Self::Info | Self::Debug => false,
        }
    }
}

/// Whether a JavaScript listener gets the text, the session and the peer of
/// an event, or only its level's fixed text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogText {
    Verbatim,
    Redacted,
}

impl LogText {
    /// The server's `debug` log option.
    pub(crate) fn for_debug(debug: bool) -> Self {
        if debug {
            Self::Verbatim
        } else {
            Self::Redacted
        }
    }
}

/// `WEBTRANSPORT_NATIVE_STDERR_WARNINGS=1`, resolved once per process.
fn stderr_warnings_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        parse_stderr_warnings(
            crate::process::knob("WEBTRANSPORT_NATIVE_STDERR_WARNINGS").as_deref(),
        )
    })
}

pub(crate) fn parse_stderr_warnings(raw: Option<&str>) -> bool {
    matches!(raw.map(str::trim), Some("1"))
}

/// Whether anyone can read the text of an event at `level`: a listener that
/// gets text verbatim, or stderr in a diagnostic run. Text, and the peer and
/// session fields, that only such a line would show are built after asking.
pub(crate) fn renders_text(
    tx: &Option<tokio::sync::mpsc::Sender<LogEvent>>,
    text: LogText,
    level: LogLevel,
) -> bool {
    (tx.is_some() && text == LogText::Verbatim)
        || (level.reaches_stderr() && stderr_warnings_enabled())
}

pub(crate) fn emit_log(
    tx: &Option<tokio::sync::mpsc::Sender<LogEvent>>,
    text: LogText,
    level: LogLevel,
    msg: std::fmt::Arguments<'_>,
    session_id: Option<&str>,
    peer_ip: Option<&str>,
    peer_port: Option<u32>,
) {
    // Keep stderr quiet by default to avoid log floods during load/soak runs.
    // Full structured details still go through the optional JS log callback.
    // WEBTRANSPORT_NATIVE_STDERR_WARNINGS=1 (diagnostic runs) writes warn and
    // error events verbatim to stderr from this thread, bypassing the bounded
    // channel, the N-API batcher and the JS loop, so the one warning a run
    // exists to capture can neither be dropped under a connect storm nor
    // perturb the server the way a JS log hook would.
    if level.reaches_stderr() && stderr_warnings_enabled() {
        crate::process::report!(
            "webtransport-native: [{}] {msg}{}{}",
            level.as_str(),
            session_id
                .map(|id| format!(" session={id}"))
                .unwrap_or_default(),
            peer_ip
                .map(|ip| format!(" peer={ip}:{}", peer_port.unwrap_or(0)))
                .unwrap_or_default()
        );
    } else if level == LogLevel::Error {
        report_bare_error();
    }
    // Without a JS listener nothing below is observable; build nothing.
    let Some(tx) = tx else { return };
    let event = match text {
        LogText::Verbatim => LogEvent {
            level,
            msg: msg.to_string(),
            session_id: session_id.map(String::from),
            peer_ip: peer_ip.map(String::from),
            peer_port,
        },
        LogText::Redacted => LogEvent {
            level,
            msg: level.redacted_text().to_string(),
            session_id: None,
            peer_ip: None,
            peer_port: None,
        },
    };
    if tx.try_send(event).is_err() {
        report_dropped_event();
    }
}

/// Nanoseconds since the first throttled report of the process.
fn process_clock_ns() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let elapsed = EPOCH.get_or_init(std::time::Instant::now).elapsed();
    u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
}

/// A full log channel under a connect storm drops an event per handshake,
/// and each stderr write blocks the runtime worker that made it. The first
/// drop prints as it always did; later ones print at most one summary per
/// second. Drops in the last second before the storm ends stay counted but
/// unprinted until the next drop: there is no timer to flush them.
fn report_dropped_event() {
    static DROPS: LineThrottle = LineThrottle::new();
    match DROPS.record(process_clock_ns()) {
        Some(ThrottledLine::First) => {
            crate::process::report!(
                "webtransport-native: log event dropped (queue full or closed)"
            );
        }
        Some(ThrottledLine::Summary(n)) => {
            crate::process::report!(
                "webtransport-native: {n} log events dropped (queue full or closed)"
            );
        }
        None => {}
    }
}

/// A handshake that fails at the WebTransport layer logs one error event, so
/// a peer that opens QUIC connections and abandons them can make a bare line
/// per attempt. Throttled like dropped events: the first prints as it always
/// did, later ones at most one counted summary per second.
fn report_bare_error() {
    static ERRORS: LineThrottle = LineThrottle::new();
    if let Some(line) = ERRORS.record(process_clock_ns()) {
        crate::process::report!("{}", bare_error_line(line));
    }
}

fn bare_error_line(line: ThrottledLine) -> String {
    match line {
        ThrottledLine::First => "webtransport-native: [error]".to_string(),
        ThrottledLine::Summary(n) => {
            format!("webtransport-native: [error] x{n} (error events since the last line)")
        }
    }
}

const SUMMARY_INTERVAL_NS: u64 = 1_000_000_000;

#[derive(Debug, PartialEq, Eq)]
enum ThrottledLine {
    First,
    /// Occurrences since the last printed line, this one included.
    Summary(u64),
}

/// Lock-free occurrence counter: `last_print_ns` is 0 until the first
/// occurrence, then the clock reading (plus one, so it is never 0) of the
/// last printed line.
struct LineThrottle {
    unprinted: AtomicU64,
    last_print_ns: AtomicU64,
}

impl LineThrottle {
    const fn new() -> Self {
        Self {
            unprinted: AtomicU64::new(0),
            last_print_ns: AtomicU64::new(0),
        }
    }

    /// The line an occurrence at `now_ns` prints, if any. A racing one that
    /// loses the claim is counted toward the next summary.
    fn record(&self, now_ns: u64) -> Option<ThrottledLine> {
        let stamp = now_ns.saturating_add(1);
        let last = self.last_print_ns.load(Ordering::Relaxed);
        let first = last == 0;
        let due = first || stamp.saturating_sub(last) >= SUMMARY_INTERVAL_NS;
        if !due
            || self
                .last_print_ns
                .compare_exchange(last, stamp, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            self.unprinted.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        Some(if first {
            ThrottledLine::First
        } else {
            ThrottledLine::Summary(self.unprinted.swap(0, Ordering::Relaxed) + 1)
        })
    }

    #[cfg(test)]
    fn unprinted(&self) -> u64 {
        self.unprinted.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
#[path = "log_tests.rs"]
mod tests;

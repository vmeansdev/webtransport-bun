//! Native log events: their level, whether their text may be shown, and
//! where they go (a JavaScript listener, and stderr in diagnostic runs).

use crate::close_info::LogEvent;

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
            std::env::var("WEBTRANSPORT_NATIVE_STDERR_WARNINGS")
                .ok()
                .as_deref(),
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
        report_stderr!(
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
        report_stderr!("webtransport-native: [error]");
    }
    // Without a JS listener nothing below is observable; build nothing.
    let Some(tx) = tx else { return };
    let event = match text {
        LogText::Verbatim => LogEvent {
            level: level.as_str().to_string(),
            msg: msg.to_string(),
            session_id: session_id.map(String::from),
            peer_ip: peer_ip.map(String::from),
            peer_port,
        },
        LogText::Redacted => LogEvent {
            level: level.as_str().to_string(),
            msg: level.redacted_text().to_string(),
            session_id: None,
            peer_ip: None,
            peer_port: None,
        },
    };
    if tx.try_send(event).is_err() {
        report_stderr!("webtransport-native: log event dropped (queue full or closed)");
    }
}

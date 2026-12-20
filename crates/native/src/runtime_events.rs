//! Runtime logging, TSFN event batching, startup reporting, and UDP buffer knob.

use crate::warn_invalid_knob;
use once_cell::sync::Lazy;
use std::sync::atomic::AtomicU64;

/// `eprintln!` that ignores a failed write. The host may have closed stderr,
/// and a report must not panic inside a panic handler or a session's teardown.
macro_rules! report_stderr {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}
pub(crate) use report_stderr;

mod log;
#[cfg(test)]
pub(crate) use log::parse_stderr_warnings;
pub(crate) use log::{LogLevel, LogText, emit_log, renders_text};

pub(crate) static SESSION_ID_COUNTER: AtomicU64 = AtomicU64::new(0);
pub(crate) static SESSION_ID_SEED: Lazy<u64> = Lazy::new(|| {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .hash(&mut h);
    std::process::id().hash(&mut h);
    h.finish()
});
pub(crate) static RATE_LIMIT_CLEANUP_ONCE: std::sync::Once = std::sync::Once::new();
#[cfg(test)]
pub(crate) static TSFN_DELIVERY_FAILURE_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
pub(crate) static CHANNEL_DELIVERY_FAILURE_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
// Per-kind completion counters for the create_* response paths. A Release
// increment happens only after the failure line's best-effort write has returned, so
// an Acquire reader can treat a delta as proof the write attempt finished.
#[cfg(test)]
pub(crate) static CREATE_BIDI_RESPONSE_COMPLETIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
pub(crate) static CREATE_UNI_RESPONSE_COMPLETIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub(crate) fn parse_server_udp_send_buffer_bytes(
    raw: Option<&str>,
) -> Result<Option<usize>, String> {
    const NAME: &str = "WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES";
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.is_empty() || raw == "0" {
        return Ok(None);
    }
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "{NAME} must be unset, empty, 0, or an integer 65536..=67108864, got '{}'",
            raw
        ));
    }
    match raw.parse::<usize>() {
        Ok(value) if (65_536..=67_108_864).contains(&value) => Ok(Some(value)),
        _ => Err(format!(
            "{NAME} must be unset, empty, 0, or an integer 65536..=67108864, got '{}'",
            raw
        )),
    }
}

pub(crate) fn server_udp_send_buffer_bytes() -> Option<usize> {
    static RESOLVED: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *RESOLVED.get_or_init(|| {
        let raw = std::env::var("WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES").ok();
        // Like every other unsupported knob, a malformed value warns once
        // and falls back to the default (the untouched bind path) instead
        // of failing every createServer in the process. A valid value the
        // OS will not honour is still a startup error, raised at bind.
        parse_server_udp_send_buffer_bytes(raw.as_deref()).unwrap_or_else(|msg| {
            warn_invalid_knob(&msg, "0, the default bind path");
            None
        })
    })
}

pub(crate) fn report_tsfn_status(context: &str, status: napi::Status) {
    if status == napi::Status::Ok {
        return;
    }
    #[cfg(test)]
    {
        TSFN_DELIVERY_FAILURE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(message) = tsfn_status_message(context, status, log_expected_closes()) {
        report_stderr!("{message}");
    }
}

/// What a failed callback delivery prints. `Closing` means the callback's
/// JavaScript environment is being torn down (a worker terminated with a live
/// session): expected, so it prints only when expected closes are asked for.
pub(crate) fn tsfn_status_message(
    context: &str,
    status: napi::Status,
    log_expected: bool,
) -> Option<String> {
    match status {
        napi::Status::Ok => None,
        napi::Status::Closing if !log_expected => None,
        napi::Status::Closing => Some(format!(
            "webtransport-native: {context} callback not delivered: environment closing (expected)"
        )),
        _ => Some(format!(
            "webtransport-native: {context} callback delivery failed: {status:?}"
        )),
    }
}

// Exception (A5, 4.9 sibling): read by whichever thread failed to deliver
// a callback, so it can race a JavaScript setenv. It runs only on that
// failure path, and memoizing it would change when the knob takes effect.
// Expiry: when the addon snapshots its environment knobs on the JavaScript
// thread at module load.
fn log_expected_closes() -> bool {
    std::env::var("WEBTRANSPORT_LOG_EXPECTED_CHANNEL_CLOSES")
        .ok()
        .as_deref()
        == Some("1")
}

pub(crate) fn report_channel_failure(context: &str) {
    #[cfg(test)]
    {
        CHANNEL_DELIVERY_FAILURE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    report_stderr!("webtransport-native: {} channel delivery failed", context);
    #[cfg(test)]
    match context {
        "create_bidi response" => {
            CREATE_BIDI_RESPONSE_COMPLETIONS.fetch_add(1, std::sync::atomic::Ordering::Release)
        }
        "create_uni response" => {
            CREATE_UNI_RESPONSE_COMPLETIONS.fetch_add(1, std::sync::atomic::Ordering::Release)
        }
        _ => 0,
    };
}

pub(crate) fn report_channel_closed(context: &str) {
    #[cfg(test)]
    {
        CHANNEL_DELIVERY_FAILURE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if log_expected_closes() {
        report_stderr!("webtransport-native: {} channel closed (expected)", context);
    }
}

pub(crate) fn send_startup_result(
    startup_tx: &mut Option<std::sync::mpsc::Sender<std::result::Result<u16, String>>>,
    res: std::result::Result<u16, String>,
) {
    if let Some(tx) = startup_tx.take()
        && tx.send(res).is_err()
    {
        report_channel_failure("startup result");
    }
}

//! Runtime logging, TSFN event batching, startup reporting, and UDP buffer knob.

use crate::close_info::LogEvent;
use crate::{warn_invalid_knob, RUNTIME};
use once_cell::sync::Lazy;
use std::sync::atomic::AtomicU64;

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

pub(crate) fn server_udp_send_buffer_bytes() -> Result<Option<usize>, String> {
    static RESOLVED: std::sync::OnceLock<Result<Option<usize>, String>> =
        std::sync::OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            let raw = std::env::var("WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES").ok();
            // Like every other unsupported knob, a malformed value warns once
            // and falls back to the default (the untouched bind path) instead
            // of failing every createServer in the process. A valid value the
            // OS will not honour is still a startup error, raised at bind.
            parse_server_udp_send_buffer_bytes(raw.as_deref()).or_else(|msg| {
                warn_invalid_knob(&msg, "0, the default bind path");
                Ok(None)
            })
        })
        .clone()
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

pub(crate) fn emit_log(
    tx: &Option<tokio::sync::mpsc::Sender<LogEvent>>,
    redact: bool,
    level: &str,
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
    if matches!(level, "warn" | "error") && stderr_warnings_enabled() {
        eprintln!(
            "webtransport-native: [{level}] {msg}{}{}",
            session_id
                .map(|id| format!(" session={id}"))
                .unwrap_or_default(),
            peer_ip
                .map(|ip| format!(" peer={ip}:{}", peer_port.unwrap_or(0)))
                .unwrap_or_default()
        );
    } else if matches!(level, "error") {
        eprintln!("webtransport-native: [{}]", level);
    }
    // Without a JS listener nothing below is observable; build nothing.
    let Some(tx) = tx else { return };
    let out_msg = if redact {
        match level {
            "error" => "native error (redacted)",
            "warn" => "native warning (redacted)",
            "info" => "native info",
            "debug" => "native debug",
            _ => "native event",
        }
        .to_string()
    } else {
        msg.to_string()
    };
    if tx
        .try_send(LogEvent {
            level: level.to_string(),
            msg: out_msg,
            session_id: if redact {
                None
            } else {
                session_id.map(String::from)
            },
            peer_ip: if redact {
                None
            } else {
                peer_ip.map(String::from)
            },
            peer_port: if redact { None } else { peer_port },
        })
        .is_err()
    {
        eprintln!("webtransport-native: log event dropped (queue full or closed)");
    }
}

pub(crate) fn report_tsfn_status(context: &str, status: napi::Status) {
    if status != napi::Status::Ok {
        #[cfg(test)]
        {
            TSFN_DELIVERY_FAILURE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        eprintln!(
            "webtransport-native: {} callback delivery failed: {:?}",
            context, status
        );
    }
}

pub(crate) fn report_channel_failure(context: &str) {
    #[cfg(test)]
    {
        CHANNEL_DELIVERY_FAILURE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    eprintln!("webtransport-native: {} channel delivery failed", context);
}

pub(crate) fn report_channel_closed(context: &str) {
    #[cfg(test)]
    {
        CHANNEL_DELIVERY_FAILURE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if std::env::var("WEBTRANSPORT_LOG_EXPECTED_CHANNEL_CLOSES")
        .ok()
        .as_deref()
        == Some("1")
    {
        eprintln!("webtransport-native: {} channel closed (expected)", context);
    }
}

pub(crate) fn send_startup_result(
    startup_tx: &mut Option<std::sync::mpsc::Sender<std::result::Result<u16, String>>>,
    res: std::result::Result<u16, String>,
) {
    if let Some(tx) = startup_tx.take() {
        if tx.send(res).is_err() {
            report_channel_failure("startup result");
        }
    }
}

/// Spawn a background task that batches events from a channel and delivers
/// them to a ThreadsafeFunction in groups (max_batch items or every flush_ms).
pub(crate) fn spawn_event_batcher<T: Send + 'static>(
    tsfn: napi::threadsafe_function::ThreadsafeFunction<
        Vec<T>,
        napi::threadsafe_function::ErrorStrategy::Fatal,
    >,
    max_batch: usize,
    flush_ms: u64,
) -> tokio::sync::mpsc::Sender<T> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<T>(512);
    RUNTIME.spawn(async move {
        let mut batch = Vec::with_capacity(max_batch);
        loop {
            if batch.is_empty() {
                match rx.recv().await {
                    Some(e) => batch.push(e),
                    None => break,
                }
            }
            let deadline =
                tokio::time::Instant::now() + tokio::time::Duration::from_millis(flush_ms);
            loop {
                if batch.len() >= max_batch {
                    break;
                }
                tokio::select! {
                    event = rx.recv() => {
                        match event {
                            Some(e) => batch.push(e),
                            None => {
                                let status = tsfn.call(
                                    std::mem::take(&mut batch),
                                    napi::threadsafe_function::ThreadsafeFunctionCallMode::NonBlocking,
                                );
                                report_tsfn_status("event batch", status);
                                return;
                            }
                        }
                    }
                    _ = tokio::time::sleep_until(deadline) => break,
                }
            }
            if !batch.is_empty() {
                let status = tsfn.call(
                    std::mem::take(&mut batch),
                    napi::threadsafe_function::ThreadsafeFunctionCallMode::NonBlocking,
                );
                report_tsfn_status("event batch", status);
                batch = Vec::with_capacity(max_batch);
            }
        }
        if !batch.is_empty() {
            let status = tsfn.call(
                batch,
                napi::threadsafe_function::ThreadsafeFunctionCallMode::NonBlocking,
            );
            report_tsfn_status("event batch", status);
        }
    });
    tx
}

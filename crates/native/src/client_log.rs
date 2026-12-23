//! Client log events: what a native client reports to `ClientOptions.log`,
//! how each event is redacted, and the latches that keep a misbehaving peer
//! from turning one condition into a callback per packet or per stream.
//!
//! One channel per `connect()` call. Only the connect future and the session
//! task hold the sending half; everything that lives longer (the JS session
//! handle, stream guards, budgets) holds a [`ClientLog`], which keeps a weak
//! sender. When the session task ends, the batcher flushes and releases the
//! JS callback, so a logging client never keeps the process alive past its
//! session.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use tokio::sync::mpsc::{Sender, WeakSender};

use crate::server_metrics::ABANDONED_STREAM_WARNING;
use crate::{LogEvent, LogLevel, LogText};

/// Events one client connect can have queued before new ones are dropped.
pub(crate) const CLIENT_LOG_CAPACITY: usize = 64;
pub(crate) const CLIENT_LOG_MAX_BATCH: usize = 32;
pub(crate) const CLIENT_LOG_FLUSH_MS: u64 = 10;

/// Start the per-connect log channel on `runtime`, or nothing at all when the
/// application passed no log callback.
pub(crate) fn open_client_log_channel(
    runtime: &tokio::runtime::Handle,
    deliver: Option<impl crate::EventSink<LogEvent>>,
    debug: bool,
) -> Option<ClientLogChannel> {
    let deliver = deliver?;
    Some(ClientLogChannel {
        tx: crate::event_batcher::spawn_event_batcher(
            runtime,
            CLIENT_LOG_CAPACITY,
            CLIENT_LOG_MAX_BATCH,
            CLIENT_LOG_FLUSH_MS,
            deliver,
        ),
        debug,
    })
}

/// The strong end of a connect's log channel. Held by the connect future and
/// then by the session task only.
pub(crate) struct ClientLogChannel {
    tx: Sender<LogEvent>,
    debug: bool,
}

impl ClientLogChannel {
    #[cfg(test)]
    pub(crate) fn for_tests(tx: Sender<LogEvent>, debug: bool) -> Self {
        Self { tx, debug }
    }

    /// A logger for the connect attempt itself. `target` is the URL's
    /// `host:port`, shown only with `debug`.
    pub(crate) fn for_connect(&self, target: &str) -> ClientLog {
        ClientLog {
            tx: self.tx.downgrade(),
            debug: self.debug,
            target: self.debug.then(|| target.to_string()),
            session: None,
            fired: AtomicU8::new(0),
        }
    }

    /// A logger for an established session, shared by everything that can
    /// outlive the session task.
    pub(crate) fn for_session(&self, id: &str, peer_ip: &str, peer_port: u32) -> Arc<ClientLog> {
        Arc::new(ClientLog {
            tx: self.tx.downgrade(),
            debug: self.debug,
            target: None,
            session: self.debug.then(|| SessionFields {
                id: id.to_string(),
                peer_ip: peer_ip.to_string(),
                peer_port,
            }),
            fired: AtomicU8::new(0),
        })
    }
}

/// Which operation gave up waiting for queue room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackpressureOp {
    DatagramSend,
    StreamWrite,
    StreamRead,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ClientLogEvent<'a> {
    /// The connect failed; `message` is the `E_CODE: detail` the connect
    /// promise rejects with.
    ConnectFailed {
        message: &'a str,
    },
    /// A local stream open was refused at the session's stream cap.
    StreamLimit(crate::client_stream::StreamKind),
    BackpressureTimeout(BackpressureOp),
    /// The session ended without a local close; `reason` is the close reason.
    SessionEnded {
        reason: Option<&'a str>,
    },
    /// The first stream of the session released by garbage collection.
    StreamAbandoned,
}

impl ClientLogEvent<'_> {
    /// The latch bit: each kind is reported at most once per logger.
    fn latch(self) -> u8 {
        match self {
            Self::ConnectFailed { .. } => 1,
            Self::StreamLimit(crate::client_stream::StreamKind::Bidi) => 1 << 1,
            Self::StreamLimit(crate::client_stream::StreamKind::Uni) => 1 << 2,
            Self::BackpressureTimeout(BackpressureOp::DatagramSend) => 1 << 3,
            Self::BackpressureTimeout(BackpressureOp::StreamWrite) => 1 << 4,
            Self::BackpressureTimeout(BackpressureOp::StreamRead) => 1 << 5,
            Self::SessionEnded { .. } => 1 << 6,
            Self::StreamAbandoned => 1 << 7,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SessionFields {
    id: String,
    peer_ip: String,
    peer_port: u32,
}

/// A weak handle on a connect's log channel plus its redaction mode and
/// latches. Sending is a latch check, an upgrade and a `try_send`: no task is
/// spawned, so it is safe on per-datagram paths.
pub(crate) struct ClientLog {
    tx: WeakSender<LogEvent>,
    debug: bool,
    target: Option<String>,
    session: Option<SessionFields>,
    fired: AtomicU8,
}

impl ClientLog {
    pub(crate) fn emit(&self, event: ClientLogEvent<'_>) {
        let bit = event.latch();
        if self.fired.load(Ordering::Relaxed) & bit != 0 {
            return;
        }
        let Some((level, msg)) = render(event, self.debug, self.target.as_deref()) else {
            return;
        };
        if self.fired.fetch_or(bit, Ordering::Relaxed) & bit != 0 {
            return;
        }
        // Gone once the session task has ended: nothing will deliver it.
        let Some(tx) = self.tx.upgrade() else { return };
        let session = self.session.as_ref();
        crate::emit_log(
            &Some(tx),
            LogText::Verbatim,
            level,
            format_args!("{msg}"),
            session.map(|s| s.id.as_str()),
            session.map(|s| s.peer_ip.as_str()),
            session.map(|s| s.peer_port),
        );
    }
}

/// Level and text of an event. Without `debug` the text is static plus a
/// stable code; with it, connect failures carry the full error and the
/// target. `None` for a session end that is not worth reporting.
fn render(
    event: ClientLogEvent<'_>,
    debug: bool,
    target: Option<&str>,
) -> Option<(LogLevel, String)> {
    let rendered = match event {
        ClientLogEvent::ConnectFailed { message } => {
            let code = crate::error::caller_visible_code(message);
            match (debug, target) {
                (true, Some(target)) => (
                    LogLevel::Warn,
                    format!("connect failed to {target}: {message}"),
                ),
                (true, None) => (LogLevel::Warn, format!("connect failed: {message}")),
                (false, _) => (LogLevel::Warn, format!("connect failed: {code}")),
            }
        }
        ClientLogEvent::StreamLimit(kind) => (
            LogLevel::Warn,
            format!(
                "limit exceeded: {} (E_LIMIT_EXCEEDED)",
                match kind {
                    crate::client_stream::StreamKind::Bidi => "maxStreamsPerSessionBidi",
                    crate::client_stream::StreamKind::Uni => "maxStreamsPerSessionUni",
                }
            ),
        ),
        ClientLogEvent::BackpressureTimeout(op) => (
            LogLevel::Warn,
            format!(
                "backpressure timeout: {} (E_BACKPRESSURE_TIMEOUT)",
                match op {
                    BackpressureOp::DatagramSend => "datagram send",
                    BackpressureOp::StreamWrite => "stream write",
                    BackpressureOp::StreamRead => "stream read",
                }
            ),
        ),
        ClientLogEvent::SessionEnded { reason } => match reason? {
            "E_SESSION_IDLE_TIMEOUT" => (
                LogLevel::Info,
                "session closed: idle timeout (E_SESSION_IDLE_TIMEOUT)".to_string(),
            ),
            code @ ("E_LIMIT_EXCEEDED" | "E_RATE_LIMITED") => (
                LogLevel::Warn,
                format!("session refused by the server: {code}"),
            ),
            "E_SERVER_CLOSING" => (
                LogLevel::Info,
                "session closed: the server is shutting down (E_SERVER_CLOSING)".to_string(),
            ),
            _ => return None,
        },
        ClientLogEvent::StreamAbandoned => (LogLevel::Warn, ABANDONED_STREAM_WARNING.to_string()),
    };
    Some(rendered)
}

/// `host:port` of a connect URL, for debug connect-failure messages. Path and
/// query are never included.
pub(crate) fn connect_target(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => format!(
            "{}:{}",
            parsed.host_str().unwrap_or(""),
            parsed.port_or_known_default().unwrap_or(443)
        ),
        Err(_) => String::new(),
    }
}

#[cfg(test)]
#[path = "client_log_tests.rs"]
mod tests;

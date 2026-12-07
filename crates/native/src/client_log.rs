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

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc::{Sender, WeakSender};

use crate::server_metrics::ABANDONED_STREAM_WARNING;
use crate::LogEvent;

/// Events one client connect can have queued before new ones are dropped.
pub(crate) const CLIENT_LOG_CAPACITY: usize = 64;
pub(crate) const CLIENT_LOG_MAX_BATCH: usize = 32;
pub(crate) const CLIENT_LOG_FLUSH_MS: u64 = 10;

/// Start the per-connect log channel on `runtime`, or nothing at all when the
/// application passed no log callback.
pub(crate) fn open_client_log_channel(
    runtime: &tokio::runtime::Handle,
    deliver: Option<impl FnMut(Vec<LogEvent>) + Send + 'static>,
    debug: bool,
) -> Option<ClientLogChannel> {
    let deliver = deliver?;
    Some(ClientLogChannel {
        tx: crate::spawn_event_batcher(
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
    StreamLimit {
        bidi: bool,
    },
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
            Self::StreamLimit { bidi: true } => 1 << 1,
            Self::StreamLimit { bidi: false } => 1 << 2,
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
            false,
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
) -> Option<(&'static str, String)> {
    let rendered = match event {
        ClientLogEvent::ConnectFailed { message } => {
            let code = crate::error::caller_visible_code(message);
            match (debug, target) {
                (true, Some(target)) => ("warn", format!("connect failed to {target}: {message}")),
                (true, None) => ("warn", format!("connect failed: {message}")),
                (false, _) => ("warn", format!("connect failed: {code}")),
            }
        }
        ClientLogEvent::StreamLimit { bidi } => (
            "warn",
            format!(
                "limit exceeded: {} (E_LIMIT_EXCEEDED)",
                if bidi {
                    "maxStreamsPerSessionBidi"
                } else {
                    "maxStreamsPerSessionUni"
                }
            ),
        ),
        ClientLogEvent::BackpressureTimeout(op) => (
            "warn",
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
                "info",
                "session closed: idle timeout (E_SESSION_IDLE_TIMEOUT)".to_string(),
            ),
            code @ ("E_LIMIT_EXCEEDED" | "E_RATE_LIMITED") => {
                ("warn", format!("session refused by the server: {code}"))
            }
            "E_SERVER_CLOSING" => (
                "info",
                "session closed: the server is shutting down (E_SERVER_CLOSING)".to_string(),
            ),
            _ => return None,
        },
        ClientLogEvent::StreamAbandoned => ("warn", ABANDONED_STREAM_WARNING.to_string()),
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
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    fn channel(debug: bool) -> (ClientLogChannel, mpsc::Receiver<LogEvent>) {
        let (tx, rx) = mpsc::channel(CLIENT_LOG_CAPACITY);
        (ClientLogChannel::for_tests(tx, debug), rx)
    }

    fn drain(rx: &mut mpsc::Receiver<LogEvent>) -> Vec<LogEvent> {
        let mut out = Vec::new();
        while let Ok(e) = rx.try_recv() {
            out.push(e);
        }
        out
    }

    const TLS_FAILURE: &str =
        "E_TLS: TLS handshake failed: invalid peer certificate: UnknownIssuer";

    #[test]
    fn a_connect_failure_is_reported_once_with_its_code_and_no_detail_without_debug() {
        let (chan, mut rx) = channel(false);
        let log = chan.for_connect("example.test:4433");
        log.emit(ClientLogEvent::ConnectFailed {
            message: TLS_FAILURE,
        });
        log.emit(ClientLogEvent::ConnectFailed {
            message: TLS_FAILURE,
        });
        let events = drain(&mut rx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].level, "warn");
        assert_eq!(events[0].msg, "connect failed: E_TLS");
        assert_eq!(
            (
                &events[0].session_id,
                &events[0].peer_ip,
                events[0].peer_port
            ),
            (&None, &None, None)
        );
    }

    #[test]
    fn a_connect_failure_with_debug_carries_the_target_and_the_full_error() {
        let (chan, mut rx) = channel(true);
        chan.for_connect("example.test:4433")
            .emit(ClientLogEvent::ConnectFailed {
                message: TLS_FAILURE,
            });
        let events = drain(&mut rx);
        assert_eq!(
            events[0].msg,
            format!("connect failed to example.test:4433: {TLS_FAILURE}")
        );
    }

    #[test]
    fn a_connect_failure_reports_the_code_the_connect_promise_rejects_with() {
        let (chan, mut rx) = channel(false);
        chan.for_connect("example.test:4433")
            .emit(ClientLogEvent::ConnectFailed {
                message:
                    "E_SESSION_CLOSED: connection closed by peer: E_LIMIT_EXCEEDED (code 3992)",
            });
        assert_eq!(drain(&mut rx)[0].msg, "connect failed: E_LIMIT_EXCEEDED");
    }

    #[test]
    fn session_events_name_the_session_and_peer_only_with_debug() {
        for debug in [false, true] {
            let (chan, mut rx) = channel(debug);
            let log = chan.for_session("client-1", "10.0.0.7", 4433);
            log.emit(ClientLogEvent::StreamLimit { bidi: true });
            let events = drain(&mut rx);
            assert_eq!(
                events[0].msg,
                "limit exceeded: maxStreamsPerSessionBidi (E_LIMIT_EXCEEDED)"
            );
            if debug {
                assert_eq!(events[0].session_id.as_deref(), Some("client-1"));
                assert_eq!(events[0].peer_ip.as_deref(), Some("10.0.0.7"));
                assert_eq!(events[0].peer_port, Some(4433));
            } else {
                assert_eq!(
                    (
                        &events[0].session_id,
                        &events[0].peer_ip,
                        events[0].peer_port
                    ),
                    (&None, &None, None)
                );
            }
        }
    }

    #[test]
    fn each_kind_is_latched_once_per_session_independently_of_the_others() {
        let (chan, mut rx) = channel(false);
        let log = chan.for_session("client-1", "10.0.0.7", 4433);
        for _ in 0..1000 {
            log.emit(ClientLogEvent::StreamLimit { bidi: true });
            log.emit(ClientLogEvent::StreamLimit { bidi: false });
            log.emit(ClientLogEvent::BackpressureTimeout(
                BackpressureOp::DatagramSend,
            ));
            log.emit(ClientLogEvent::BackpressureTimeout(
                BackpressureOp::StreamWrite,
            ));
            log.emit(ClientLogEvent::BackpressureTimeout(
                BackpressureOp::StreamRead,
            ));
            log.emit(ClientLogEvent::StreamAbandoned);
        }
        let msgs: Vec<String> = drain(&mut rx).into_iter().map(|e| e.msg).collect();
        assert_eq!(
            msgs,
            [
                "limit exceeded: maxStreamsPerSessionBidi (E_LIMIT_EXCEEDED)",
                "limit exceeded: maxStreamsPerSessionUni (E_LIMIT_EXCEEDED)",
                "backpressure timeout: datagram send (E_BACKPRESSURE_TIMEOUT)",
                "backpressure timeout: stream write (E_BACKPRESSURE_TIMEOUT)",
                "backpressure timeout: stream read (E_BACKPRESSURE_TIMEOUT)",
                ABANDONED_STREAM_WARNING,
            ]
        );
        // A second session has latches of its own.
        chan.for_session("client-2", "10.0.0.7", 4433)
            .emit(ClientLogEvent::StreamLimit { bidi: true });
        assert_eq!(drain(&mut rx).len(), 1);
    }

    #[test]
    fn only_idle_timeouts_and_server_refusals_end_a_session_with_an_event() {
        let ended = |reason| render(ClientLogEvent::SessionEnded { reason }, false, None);
        assert_eq!(
            ended(Some("E_SESSION_IDLE_TIMEOUT")),
            Some((
                "info",
                "session closed: idle timeout (E_SESSION_IDLE_TIMEOUT)".to_string()
            ))
        );
        assert_eq!(
            ended(Some("E_LIMIT_EXCEEDED")),
            Some((
                "warn",
                "session refused by the server: E_LIMIT_EXCEEDED".to_string()
            ))
        );
        assert_eq!(
            ended(Some("E_RATE_LIMITED")).map(|(_, m)| m),
            Some("session refused by the server: E_RATE_LIMITED".to_string())
        );
        assert_eq!(
            ended(Some("E_SERVER_CLOSING")).map(|(l, _)| l),
            Some("info")
        );
        // An application's own reason is peer-chosen text: never echoed.
        assert_eq!(ended(Some("bye, see https://x.test/?token=1")), None);
        assert_eq!(ended(None), None);
    }

    #[test]
    fn an_unreported_session_end_does_not_use_up_its_latch() {
        let (chan, mut rx) = channel(false);
        let log = chan.for_session("client-1", "10.0.0.7", 4433);
        log.emit(ClientLogEvent::SessionEnded {
            reason: Some("done"),
        });
        log.emit(ClientLogEvent::SessionEnded {
            reason: Some("E_SESSION_IDLE_TIMEOUT"),
        });
        assert_eq!(drain(&mut rx).len(), 1);
    }

    #[test]
    fn nothing_is_sent_once_the_strong_senders_are_gone() {
        let (chan, mut rx) = channel(false);
        let log = chan.for_session("client-1", "10.0.0.7", 4433);
        drop(chan);
        log.emit(ClientLogEvent::StreamAbandoned);
        assert!(drain(&mut rx).is_empty());
    }

    #[test]
    fn the_target_is_host_and_port_only() {
        assert_eq!(
            connect_target("https://example.test:4433/chat?token=secret#frag"),
            "example.test:4433"
        );
        assert_eq!(connect_target("https://example.test/x"), "example.test:443");
        assert_eq!(connect_target("https://[::1]:9/"), "[::1]:9");
        assert_eq!(connect_target("not a url"), "");
    }

    #[test]
    fn no_callback_opens_no_channel_and_starts_no_batcher() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let none: Option<fn(Vec<LogEvent>)> = None;
        assert!(open_client_log_channel(rt.handle(), none, true).is_none());
        assert_eq!(rt.metrics().num_alive_tasks(), 0);
        let chan = open_client_log_channel(rt.handle(), Some(|_: Vec<LogEvent>| {}), true);
        assert!(chan.is_some());
        assert_eq!(rt.metrics().num_alive_tasks(), 1);
    }

    #[test]
    fn the_batcher_ends_and_releases_the_callback_when_the_connect_and_session_drop_it() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let delivered = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (released_tx, released_rx) = std::sync::mpsc::channel::<()>();
        let sink = Arc::clone(&delivered);
        let deliver = move |batch: Vec<LogEvent>| {
            let _released_with_the_task = &released_tx;
            sink.lock()
                .unwrap()
                .extend(batch.into_iter().map(|e| e.msg));
        };
        let chan = open_client_log_channel(rt.handle(), Some(deliver), false).unwrap();
        let session = chan.for_session("client-1", "10.0.0.7", 4433);
        session.emit(ClientLogEvent::StreamAbandoned);
        // The session task ends; the handle's logger outlives it.
        drop(chan);
        rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while released_rx.try_recv() != Err(std::sync::mpsc::TryRecvError::Disconnected) {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the batcher released its callback");
        });
        assert_eq!(*delivered.lock().unwrap(), vec![ABANDONED_STREAM_WARNING]);
        session.emit(ClientLogEvent::StreamLimit { bidi: true });
        assert_eq!(delivered.lock().unwrap().len(), 1);
    }
}

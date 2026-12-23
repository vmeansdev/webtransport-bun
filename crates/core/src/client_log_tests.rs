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

const TLS_FAILURE: &str = "E_TLS: TLS handshake failed: invalid peer certificate: UnknownIssuer";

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
    assert_eq!(events[0].level, crate::LogLevel::Warn);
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
            message: "E_SESSION_CLOSED: connection closed by peer: E_LIMIT_EXCEEDED (code 3992)",
        });
    assert_eq!(drain(&mut rx)[0].msg, "connect failed: E_LIMIT_EXCEEDED");
}

#[test]
fn session_events_name_the_session_and_peer_only_with_debug() {
    for debug in [false, true] {
        let (chan, mut rx) = channel(debug);
        let log = chan.for_session("client-1", "10.0.0.7", 4433);
        log.emit(ClientLogEvent::StreamLimit(
            crate::client_stream::StreamKind::Bidi,
        ));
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
        log.emit(ClientLogEvent::StreamLimit(
            crate::client_stream::StreamKind::Bidi,
        ));
        log.emit(ClientLogEvent::StreamLimit(
            crate::client_stream::StreamKind::Uni,
        ));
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
        .emit(ClientLogEvent::StreamLimit(
            crate::client_stream::StreamKind::Bidi,
        ));
    assert_eq!(drain(&mut rx).len(), 1);
}

#[test]
fn only_idle_timeouts_and_server_refusals_end_a_session_with_an_event() {
    let ended = |reason| render(ClientLogEvent::SessionEnded { reason }, false, None);
    assert_eq!(
        ended(Some("E_SESSION_IDLE_TIMEOUT")),
        Some((
            LogLevel::Info,
            "session closed: idle timeout (E_SESSION_IDLE_TIMEOUT)".to_string()
        ))
    );
    assert_eq!(
        ended(Some("E_LIMIT_EXCEEDED")),
        Some((
            LogLevel::Warn,
            "session refused by the server: E_LIMIT_EXCEEDED".to_string()
        ))
    );
    assert_eq!(
        ended(Some("E_RATE_LIMITED")).map(|(_, m)| m),
        Some("session refused by the server: E_RATE_LIMITED".to_string())
    );
    assert_eq!(
        ended(Some("E_SERVER_CLOSING")).map(|(l, _)| l),
        Some(LogLevel::Info)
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
    assert!(drain(&mut rx).is_empty());
    log.emit(ClientLogEvent::SessionEnded {
        reason: Some("E_SESSION_IDLE_TIMEOUT"),
    });
    let events = drain(&mut rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].level, crate::LogLevel::Info);
    assert_eq!(
        events[0].msg,
        "session closed: idle timeout (E_SESSION_IDLE_TIMEOUT)"
    );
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
    session.emit(ClientLogEvent::StreamLimit(
        crate::client_stream::StreamKind::Bidi,
    ));
    assert_eq!(delivered.lock().unwrap().len(), 1);
}

#[test]
fn session_log_cannot_send_after_channel_owner_drops() {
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
    drop(chan);
    // The batcher is still alive and has not run on this current-thread runtime.
    session.emit(ClientLogEvent::SessionEnded {
        reason: Some("E_SESSION_IDLE_TIMEOUT"),
    });
    drop(session);
    rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while released_rx.try_recv() != Err(std::sync::mpsc::TryRecvError::Disconnected) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the batcher released its callback");
    });
    assert_eq!(
        *delivered.lock().unwrap(),
        Vec::<String>::new(),
        "no post-session-end event may reach the callback"
    );
}

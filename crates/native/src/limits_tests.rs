use super::*;

fn parse(json: &str) -> Limits {
    Limits::from_json(json).expect("valid limits")
}

fn reject(json: &str) -> String {
    Limits::from_json(json).expect_err("invalid limits")
}

#[test]
fn test_normal_values_pass_through() {
    let lim = parse(r#"{"maxSessions": 500, "maxDatagramSize": 1024}"#);
    assert_eq!(lim.max_sessions, 500);
    assert_eq!(lim.max_datagram_size, 1024);
}

#[test]
fn test_defaults_unchanged() {
    let lim = parse("{}");
    assert_eq!(lim.max_sessions, 2000);
    assert_eq!(lim.max_datagram_size, 1200);
    assert_eq!(lim.handshake_timeout_ms, 10_000);
}

#[test]
fn test_default_impl_and_clone_debug() {
    let lim = Limits::default();
    let cloned = lim.clone();
    assert_eq!(cloned.max_sessions, 2000);
    assert_eq!(cloned.max_handshakes_in_flight, 200);
    assert_eq!(cloned.max_streams_per_session_bidi, 200);
    assert_eq!(cloned.max_streams_per_session_uni, 200);
    assert_eq!(cloned.max_streams_global, 50_000);
    assert_eq!(cloned.max_datagram_size, 1200);
    assert_eq!(cloned.max_queued_bytes_global, 512 * 1024 * 1024);
    assert_eq!(cloned.max_queued_bytes_per_session, 2 * 1024 * 1024);
    assert_eq!(cloned.max_queued_bytes_per_stream, 256 * 1024);
    assert_eq!(cloned.backpressure_timeout_ms, 5000);
    assert_eq!(cloned.handshake_timeout_ms, 10_000);
    assert_eq!(cloned.idle_timeout_ms, 60_000);
    let debug = format!("{:?}", cloned);
    assert!(debug.contains("max_sessions"));
}

#[test]
fn stream_caps_and_timer_options_are_bounded() {
    for key in ["maxStreamsPerSessionBidi", "maxStreamsPerSessionUni"] {
        let lim = parse(&format!(r#"{{"{key}": 65536}}"#));
        let expected = if key == "maxStreamsPerSessionBidi" {
            (65_536, 200)
        } else {
            (200, 65_536)
        };
        assert_eq!(
            (
                lim.max_streams_per_session_bidi,
                lim.max_streams_per_session_uni
            ),
            expected
        );
        for bad in ["65537", "1000000000", "18446744073709551615"] {
            let err = reject(&format!(r#"{{"{key}": {bad}}}"#));
            assert!(
                err == format!("E_INVALID_ARGUMENT: limits.{key} must be <= 65536, got {bad}"),
                "{key} {bad}: {err}"
            );
        }
    }
    for key in [
        "backpressureTimeoutMs",
        "handshakeTimeoutMs",
        "idleTimeoutMs",
        "keepAliveIntervalMs",
    ] {
        let lim = parse(&format!(r#"{{"{key}": 2147483647}}"#));
        let actual = match key {
            "backpressureTimeoutMs" => lim.backpressure_timeout_ms,
            "handshakeTimeoutMs" => lim.handshake_timeout_ms,
            "idleTimeoutMs" => lim.idle_timeout_ms,
            "keepAliveIntervalMs" => lim.keep_alive_interval_ms.unwrap(),
            _ => unreachable!(),
        };
        assert_eq!(actual, 2_147_483_647, "{key}");
        let err = reject(&format!(r#"{{"{key}": 2147483648}}"#));
        assert!(
            err == format!(
                "E_INVALID_ARGUMENT: limits.{key} must be <= 2147483647, got 2147483648"
            ),
            "{key}: {err}"
        );
    }
    // Unbounded fields stay unbounded.
    assert_eq!(
        parse(r#"{"maxStreamsGlobal": 1000000000000}"#).max_streams_global,
        1_000_000_000_000
    );
}

#[test]
fn quinn_stream_cap_clamps_and_adds_headroom() {
    assert_eq!(quinn_stream_cap(0), 16);
    assert_eq!(quinn_stream_cap(200), 216);
    assert_eq!(quinn_stream_cap(65_536), 65_552);
    assert_eq!(quinn_stream_cap(65_537), 65_552);
    assert_eq!(quinn_stream_cap(u64::MAX), 65_552);
}

#[test]
fn invalid_json_or_a_non_object_is_rejected() {
    assert!(reject("not-json").starts_with("E_INVALID_ARGUMENT: "));
    assert!(reject("[]").starts_with("E_INVALID_ARGUMENT: "));
}

#[test]
fn non_integer_fields_are_rejected_not_ignored() {
    for (key, raw) in [
        ("maxSessions", r#""nope""#),
        ("maxHandshakesInFlight", "null"),
        ("maxStreamsPerSessionBidi", "true"),
        ("maxStreamsPerSessionUni", "[]"),
        ("maxStreamsGlobal", "{}"),
        ("maxDatagramSize", "-1"),
        ("maxQueuedBytesGlobal", r#""x""#),
        ("maxQueuedBytesPerSession", "false"),
        ("maxQueuedBytesPerStream", "1.5"),
        ("backpressureTimeoutMs", r#""slow""#),
        ("handshakeTimeoutMs", "{}"),
        ("idleTimeoutMs", "[]"),
        ("keepAliveIntervalMs", "-5"),
    ] {
        let err = reject(&format!(r#"{{"{key}": {raw}}}"#));
        assert!(
            err.starts_with(&format!("E_INVALID_ARGUMENT: limits.{key} must be")),
            "{key}: {err}"
        );
    }
}

#[test]
fn values_below_a_floor_are_rejected_not_clamped() {
    for (key, below) in [
        ("maxSessions", 0),
        ("maxHandshakesInFlight", 0),
        ("maxDatagramSize", 0),
        ("maxQueuedBytesPerStream", 0),
        ("backpressureTimeoutMs", 99),
        ("handshakeTimeoutMs", 99),
        ("idleTimeoutMs", 999),
    ] {
        let err = reject(&format!(r#"{{"{key}": {below}}}"#));
        let floor = below + 1;
        assert_eq!(
            err,
            format!("E_INVALID_ARGUMENT: limits.{key} must be an integer >= {floor}, got {below}")
        );
    }
}

#[test]
fn floors_themselves_are_accepted() {
    let lim = parse(
        r#"{
            "maxSessions": 1,
            "maxHandshakesInFlight": 1,
            "maxStreamsPerSessionBidi": 0,
            "maxStreamsPerSessionUni": 0,
            "maxStreamsGlobal": 0,
            "maxDatagramSize": 1,
            "maxQueuedBytesGlobal": 0,
            "maxQueuedBytesPerSession": 0,
            "maxQueuedBytesPerStream": 1,
            "backpressureTimeoutMs": 100,
            "handshakeTimeoutMs": 100,
            "idleTimeoutMs": 1000,
            "keepAliveIntervalMs": 0
        }"#,
    );
    assert_eq!(lim.max_sessions, 1);
    assert_eq!(lim.max_handshakes_in_flight, 1);
    assert_eq!(lim.max_streams_per_session_bidi, 0);
    assert_eq!(lim.max_streams_per_session_uni, 0);
    assert_eq!(lim.max_queued_bytes_global, 0);
    assert_eq!(lim.max_queued_bytes_per_session, 0);
    assert_eq!(lim.max_streams_global, 0);
    assert_eq!(lim.max_datagram_size, 1);
    assert_eq!(lim.max_queued_bytes_per_stream, 1);
    assert_eq!(lim.backpressure_timeout_ms, 100);
    assert_eq!(lim.handshake_timeout_ms, 100);
    assert_eq!(lim.idle_timeout_ms, 1000);
    assert_eq!(lim.keep_alive_interval_ms, None);
}

#[test]
fn test_all_fields_parsed() {
    let lim = parse(
        r#"{
            "maxSessions": 10,
            "maxHandshakesInFlight": 2,
            "maxStreamsPerSessionBidi": 3,
            "maxStreamsPerSessionUni": 4,
            "maxStreamsGlobal": 5,
            "maxDatagramSize": 64,
            "maxQueuedBytesGlobal": 1024,
            "maxQueuedBytesPerSession": 512,
            "maxQueuedBytesPerStream": 256,
            "backpressureTimeoutMs": 150,
            "handshakeTimeoutMs": 200,
            "idleTimeoutMs": 1500
        }"#,
    );
    assert_eq!(lim.max_sessions, 10);
    assert_eq!(lim.max_handshakes_in_flight, 2);
    assert_eq!(lim.max_streams_per_session_bidi, 3);
    assert_eq!(lim.max_streams_per_session_uni, 4);
    assert_eq!(lim.max_streams_global, 5);
    assert_eq!(lim.max_datagram_size, 64);
    assert_eq!(lim.max_queued_bytes_global, 1024);
    assert_eq!(lim.max_queued_bytes_per_session, 512);
    assert_eq!(lim.max_queued_bytes_per_stream, 256);
    assert_eq!(lim.backpressure_timeout_ms, 150);
    assert_eq!(lim.handshake_timeout_ms, 200);
    assert_eq!(lim.idle_timeout_ms, 1500);
}

#[test]
fn window_fields_default_to_derived() {
    let lim = parse("{}");
    assert_eq!(lim.stream_receive_window, None);
    assert_eq!(lim.receive_window, None);
    assert_eq!(lim.send_window, None);
}

#[test]
fn window_fields_parse_when_present() {
    let lim = parse(
        r#"{"streamReceiveWindow": 8388608, "receiveWindow": 33554432, "sendWindow": 4194304}"#,
    );
    assert_eq!(lim.stream_receive_window, Some(8 * 1024 * 1024));
    assert_eq!(lim.receive_window, Some(32 * 1024 * 1024));
    assert_eq!(lim.send_window, Some(4 * 1024 * 1024));
    // The governors they decouple from are untouched.
    assert_eq!(lim.max_queued_bytes_per_session, 2 * 1024 * 1024);
    assert_eq!(lim.max_queued_bytes_per_stream, 256 * 1024);
}

#[test]
fn zero_or_malformed_windows_are_rejected() {
    for key in ["streamReceiveWindow", "receiveWindow", "sendWindow"] {
        for raw in ["0", "-1", r#""big""#] {
            let error = reject(&format!(r#"{{"{key}": {raw}}}"#));
            assert_eq!(
                error,
                format!("E_INVALID_ARGUMENT: limits.{key} must be an integer >= 1, got {raw}")
            );
        }
    }
    let one = parse(r#"{"streamReceiveWindow":1,"receiveWindow":1,"sendWindow":1}"#);
    assert_eq!(
        (
            one.stream_receive_window,
            one.receive_window,
            one.send_window
        ),
        (Some(1), Some(1), Some(1))
    );
}

#[test]
fn keep_alive_disabled_by_default_and_on_zero() {
    assert_eq!(Limits::default().effective_keep_alive_interval_ms(), None);
    let lim = parse(r#"{"keepAliveIntervalMs":0}"#);
    assert_eq!(lim.effective_keep_alive_interval_ms(), None);
}

#[test]
fn keep_alive_clamped_to_third_of_idle_timeout() {
    let lim = parse(r#"{"idleTimeoutMs":3000,"keepAliveIntervalMs":5000}"#);
    assert_eq!(lim.effective_keep_alive_interval_ms(), Some(1000));

    let lim = parse(r#"{"idleTimeoutMs":3000,"keepAliveIntervalMs":200}"#);
    assert_eq!(lim.effective_keep_alive_interval_ms(), Some(200));

    // The parser refuses idle timeouts below 1000 ms, so a degenerate one
    // only reaches the clamp when set directly. It still yields a nonzero
    // interval rather than 0 (which would read as "keep-alive disabled").
    let lim = Limits {
        idle_timeout_ms: 2,
        keep_alive_interval_ms: Some(100),
        ..Limits::default()
    };
    assert_eq!(lim.effective_keep_alive_interval_ms(), Some(1));
}

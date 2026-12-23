use super::*;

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
fn quinn_stream_cap_clamps_and_adds_headroom() {
    assert_eq!(quinn_stream_cap(0), 16);
    assert_eq!(quinn_stream_cap(200), 216);
    assert_eq!(quinn_stream_cap(65_536), 65_552);
    assert_eq!(quinn_stream_cap(65_537), 65_552);
    assert_eq!(quinn_stream_cap(u64::MAX), 65_552);
}

#[test]
fn validate_refuses_each_field_outside_its_range() {
    fn refusal(set: impl Fn(&mut Limits)) -> String {
        let mut limits = Limits::default();
        set(&mut limits);
        limits
            .validate()
            .expect_err("an out-of-range limit was accepted")
            .to_string()
    }
    assert!(Limits::default().validate().is_ok());
    for (got, expected) in [
        (
            refusal(|l| l.max_sessions = 0),
            "limits.maxSessions must be an integer >= 1, got 0",
        ),
        (
            refusal(|l| l.max_datagram_size = 0),
            "limits.maxDatagramSize must be an integer >= 1, got 0",
        ),
        (
            refusal(|l| l.max_streams_per_session_uni = 65_537),
            "limits.maxStreamsPerSessionUni must be <= 65536, got 65537",
        ),
        (
            refusal(|l| l.idle_timeout_ms = 999),
            "limits.idleTimeoutMs must be an integer >= 1000, got 999",
        ),
        (
            refusal(|l| l.send_window = Some(0)),
            "limits.sendWindow must be an integer >= 1, got 0",
        ),
        (
            refusal(|l| l.keep_alive_interval_ms = Some(MAX_TIMER_MS + 1)),
            "limits.keepAliveIntervalMs must be <= 2147483647, got 2147483648",
        ),
    ] {
        assert_eq!(got, format!("E_INVALID_ARGUMENT: {expected}"));
    }
}

#[test]
fn keep_alive_clamped_to_third_of_idle_timeout() {
    let effective = |idle_timeout_ms, keep_alive_interval_ms| {
        Limits {
            idle_timeout_ms,
            keep_alive_interval_ms,
            ..Limits::default()
        }
        .effective_keep_alive_interval_ms()
    };
    assert_eq!(effective(60_000, None), None);
    assert_eq!(effective(60_000, Some(0)), None);
    assert_eq!(effective(3000, Some(5000)), Some(1000));
    assert_eq!(effective(3000, Some(200)), Some(200));
    // Below the idle floor the clamp still yields a nonzero interval rather
    // than 0, which would read as "keep-alive disabled".
    assert_eq!(effective(2, Some(100)), Some(1));
}

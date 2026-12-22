use super::*;
use wtransport::error::{ConnectionError, StreamOpeningError};

fn assert_clean(msg: &str) {
    assert!(!msg.contains("GenericFailure"), "{msg}");
    let detail = &msg[msg.find(": ").expect("code prefix") + 2..];
    assert!(WtCode::parse(detail).is_none(), "nested code in {msg}");
    assert!(msg.matches("codeless").count() <= 1, "{msg}");
}

#[test]
fn the_caller_visible_code_looks_through_a_wrapper_to_its_cause() {
    assert_eq!(
        caller_visible_code(
            "E_SESSION_CLOSED: connection closed by peer: E_LIMIT_EXCEEDED (code 3992)"
        ),
        "E_LIMIT_EXCEEDED"
    );
    assert_eq!(
        caller_visible_code("E_TLS: TLS handshake failed: E_SESSION_CLOSED"),
        "E_TLS"
    );
    assert_eq!(
        caller_visible_code("E_SESSION_CLOSED: connection closed by peer"),
        "E_SESSION_CLOSED"
    );
    assert_eq!(
        caller_visible_code("E_HANDSHAKE_TIMEOUT"),
        "E_HANDSHAKE_TIMEOUT"
    );
    assert_eq!(
        caller_visible_code("socket gone, E_RATE_LIMITED"),
        "E_RATE_LIMITED"
    );
    assert_eq!(caller_visible_code("E_NOT_A_CODE: x"), "E_INTERNAL");
    assert_eq!(caller_visible_code(""), "E_INTERNAL");
}

#[test]
fn timed_out_connection_is_an_idle_timeout() {
    let msg = connection_error_message(&ConnectionError::TimedOut);
    assert!(msg.starts_with("E_SESSION_IDLE_TIMEOUT: "), "{msg}");
    assert_eq!(
        AcceptRefusal::from_connection(&ConnectionError::TimedOut),
        AcceptRefusal::Ended
    );
    assert_clean(&msg);
}

#[test]
fn locally_closed_connection_is_session_closed() {
    let msg = connection_error_message(&ConnectionError::LocallyClosed);
    assert!(msg.starts_with("E_SESSION_CLOSED: "), "{msg}");
    assert_eq!(
        AcceptRefusal::from_connection(&ConnectionError::LocallyClosed),
        AcceptRefusal::Ended
    );
    assert_clean(&msg);
}

#[test]
fn unexpected_connection_failure_is_one_clean_internal_error() {
    let msg = connection_error_message(&ConnectionError::CidsExhausted);
    assert_eq!(msg, "E_INTERNAL: codeless: CIDs exhausted");
    assert_eq!(
        AcceptRefusal::from_connection(&ConnectionError::CidsExhausted),
        AcceptRefusal::Failed(msg)
    );
}

#[test]
fn stream_opening_errors_map_to_stable_codes() {
    let closed = stream_opening_error(&StreamOpeningError::NotConnected).to_string();
    assert!(closed.starts_with("E_SESSION_CLOSED: "), "{closed}");
    let refused = stream_opening_error(&StreamOpeningError::Refused).to_string();
    assert!(refused.starts_with("E_LIMIT_EXCEEDED: "), "{refused}");
    assert_clean(&closed);
    assert_clean(&refused);
}

#[test]
fn string_inputs_map_to_the_same_codes() {
    let cases = [
        (
            "connection timed out",
            "E_SESSION_IDLE_TIMEOUT: connection timed out",
        ),
        (
            "connection locally closed",
            "E_SESSION_CLOSED: connection locally closed",
        ),
        (
            "connection closed by peer: code 7",
            "E_SESSION_CLOSED: connection closed by peer: code 7",
        ),
        ("E_LIMIT_EXCEEDED", "E_LIMIT_EXCEEDED"),
        ("something odd", "E_INTERNAL: codeless: something odd"),
    ];
    for (input, expected) in cases {
        assert_eq!(upstream_error_message(input), expected);
    }
}

#[test]
fn mapping_is_idempotent_and_strips_a_status_prefix() {
    for input in [
        "connection timed out",
        "connection locally closed",
        "connection closed by peer: x",
        "E_LIMIT_EXCEEDED",
        "something odd",
    ] {
        let once = upstream_error_message(input);
        assert_eq!(upstream_error_message(&once), once, "input {input}");
        let prefixed = format!("GenericFailure, {once}");
        assert_eq!(upstream_error_message(prefixed), once, "input {input}");
    }
}

#[test]
fn mapped_messages_are_never_reclassified_as_codeless() {
    let mapped = connection_error_message(&ConnectionError::TimedOut);
    let again = upstream_error_message(&mapped);
    assert_eq!(again, mapped);
    assert!(!again.contains("codeless"));
}

#[test]
fn all_lists_every_code_once_at_its_ordinal() {
    assert_eq!(WtCode::ALL.len(), code::VARIANTS, "ALL misses a variant");
    for (index, code) in WtCode::ALL.into_iter().enumerate() {
        assert_eq!(code::ordinal(code), index, "ALL[{index}] is {code:?}");
    }
}

#[test]
fn only_the_internal_code_is_codeless() {
    for code in WtCode::ALL {
        let codeless = WtError::with_code(code, "x".to_string())
            .detail
            .starts_with(INTERNAL_MESSAGE_PREFIX);
        assert_eq!(codeless, code == WtCode::EInternal, "{code:?}");
    }
}

/// Every code as JavaScript receives it, with and without a detail.
#[test]
fn each_code_crosses_to_napi_as_its_wire_string() {
    use crate::napi_error::IntoNapi;
    let wire = [
        (WtCode::EInvalidArgument, "E_INVALID_ARGUMENT"),
        (WtCode::EUnsupportedArgument, "E_UNSUPPORTED_ARGUMENT"),
        (WtCode::ETls, "E_TLS"),
        (WtCode::EHandshakeTimeout, "E_HANDSHAKE_TIMEOUT"),
        (WtCode::ESessionClosed, "E_SESSION_CLOSED"),
        (WtCode::ESessionIdleTimeout, "E_SESSION_IDLE_TIMEOUT"),
        (WtCode::EStreamReset, "E_STREAM_RESET"),
        (WtCode::EStopSending, "E_STOP_SENDING"),
        (WtCode::EQueueFull, "E_QUEUE_FULL"),
        (WtCode::EBackpressureTimeout, "E_BACKPRESSURE_TIMEOUT"),
        (WtCode::ELimitExceeded, "E_LIMIT_EXCEEDED"),
        (WtCode::ERateLimited, "E_RATE_LIMITED"),
        (WtCode::EInternal, "E_INTERNAL"),
    ];
    assert_eq!(wire.map(|(code, _)| code), WtCode::ALL);
    for (code, text) in wire {
        let bare = WtError::bare(code).into_napi();
        assert_eq!(bare.status, napi::Status::GenericFailure);
        assert_eq!(bare.reason, text);
        let detailed = WtError::new(code, "why".to_string()).into_napi();
        assert_eq!(detailed.reason, format!("{text}: why"));
        assert_eq!(from_static_code(text).into_napi().reason, text);
    }
}

#[test]
fn an_exact_message_prints_unchanged() {
    for (text, code) in [
        ("E_SINK_ACTIVE", WtCode::EInternal),
        ("no code at all", WtCode::EInternal),
        ("E_INTERNAL: lock poisoned", WtCode::EInternal),
        ("E_STREAM_RESET", WtCode::EStreamReset),
        ("E_TLS:tight", WtCode::ETls),
        ("E_TLS: E_TLS", WtCode::ETls),
    ] {
        let error = WtError::exact(text);
        assert_eq!(error.to_string(), text);
        assert_eq!(error.code, code, "{text}");
    }
}

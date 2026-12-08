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
    assert!(is_session_end_message(&msg));
    assert_clean(&msg);
}

#[test]
fn locally_closed_connection_is_session_closed() {
    let msg = connection_error_message(&ConnectionError::LocallyClosed);
    assert!(msg.starts_with("E_SESSION_CLOSED: "), "{msg}");
    assert!(is_session_end_message(&msg));
    assert_clean(&msg);
}

#[test]
fn unexpected_connection_failure_is_one_clean_internal_error() {
    let msg = connection_error_message(&ConnectionError::CidsExhausted);
    assert_eq!(msg, "E_INTERNAL: codeless: CIDs exhausted");
    assert!(!is_session_end_message(&msg));
}

#[test]
fn stream_opening_errors_map_to_stable_codes() {
    let closed = stream_opening_error_message(&StreamOpeningError::NotConnected);
    assert!(closed.starts_with("E_SESSION_CLOSED: "), "{closed}");
    let refused = stream_opening_error_message(&StreamOpeningError::Refused);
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
fn session_end_detection_only_matches_session_codes() {
    assert!(is_session_end_message("E_SESSION_CLOSED"));
    assert!(is_session_end_message("E_SESSION_IDLE_TIMEOUT: x"));
    assert!(!is_session_end_message("E_LIMIT_EXCEEDED"));
    assert!(!is_session_end_message("E_INTERNAL: codeless: x"));
}

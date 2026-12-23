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

#[test]
fn a_caller_decides_by_fields_not_by_the_message() {
    let reset = WtError::exact("E_STREAM_RESET: stream reset by peer (code 7)")
        .caused_by(PeerCause::Reset(7));
    assert_eq!(reset.visible_code(), "E_STREAM_RESET");
    assert_eq!(reset.stream_code(), Some(7));
    let stopped = WtError::bare(WtCode::EStopSending).caused_by(PeerCause::Stopped(0));
    assert_eq!(stopped.stream_code(), Some(0));
    let no_credit = WtError::bare(WtCode::ELimitExceeded).caused_by(PeerCause::NoStreamCredit);
    assert_eq!(no_credit.visible_code(), "E_LIMIT_EXCEEDED");
    assert_eq!(no_credit.stream_code(), None);
    // A code in the text alone is not the peer's.
    let local = WtError::exact("E_STREAM_RESET: closed locally (code 7)");
    assert_eq!(local.stream_code(), None);
}

#[test]
fn the_visible_code_is_the_cause_inside_a_wrapper() {
    for (text, code) in [
        (
            "E_SESSION_CLOSED: connection closed by peer: E_LIMIT_EXCEEDED (code 3992)",
            "E_LIMIT_EXCEEDED",
        ),
        ("E_RATE_LIMITED: E_INTERNAL", "E_RATE_LIMITED"),
        ("E_HANDSHAKE_TIMEOUTX: not a code", "E_INTERNAL"),
        ("E_SINK_ACTIVE", "E_SINK_ACTIVE"),
        ("E_SINK_BAD_OPTIONS: ringBytes", "E_SINK_BAD_OPTIONS"),
    ] {
        assert_eq!(WtError::exact(text).visible_code(), code, "{text}");
    }
}

use super::*;

#[test]
fn peer_app_code_unmaps_the_wt_application_range() {
    for app in [0u32, 1, 29, 30, 42, 44, 0xffff, u32::MAX] {
        assert_eq!(peer_app_code(application_error::remap(app)), app);
    }
}

#[test]
fn peer_app_code_leaves_already_unmapped_codes_alone() {
    assert_eq!(peer_app_code(VarInt::from_u32(42)), 42);
    assert_eq!(peer_app_code(VarInt::from_u32(u32::MAX)), u32::MAX);
}

#[test]
fn peer_app_code_clamps_codes_outside_the_range() {
    let below_range = application_error::WT_APPLICATION_ERROR_FIRST - 1;
    let below_range = VarInt::try_from_u64(below_range).expect("a varint");
    assert_eq!(peer_app_code(below_range), u32::MAX);
    assert_eq!(peer_app_code(VarInt::from_u32(0x100)), 0x100);
}

#[test]
fn a_quinn_code_keeps_its_value_as_a_wire_code() {
    for raw in [
        0,
        42,
        application_error::remap(7).into_inner(),
        (1 << 62) - 1,
    ] {
        let quinn = wtransport::quinn::VarInt::from_u64(raw).expect("a varint");
        assert_eq!(wire_code(quinn).into_inner(), raw);
    }
}

#[test]
fn quic_reset_carries_the_unmapped_peer_code() {
    let mapped = application_error::remap(42).into_inner();
    let err = wtransport::quinn::ReadError::Reset(
        wtransport::quinn::VarInt::from_u64(mapped).expect("mapped code is a varint"),
    );
    let fault = StreamFault::from_quic_read(&err);
    assert_eq!(fault, StreamFault::PeerReset(42));
    assert_eq!(fault.code(), "E_STREAM_RESET");
    assert_eq!(
        fault.message(),
        "E_STREAM_RESET: stream reset by peer (code 42)"
    );
}

#[test]
fn session_gone_reset_reads_as_the_session_closing() {
    let gone = wtransport::quinn::VarInt::from_u32(WT_SESSION_GONE);
    assert_eq!(
        StreamFault::from_quic_read(&wtransport::quinn::ReadError::Reset(gone)),
        StreamFault::Code("E_SESSION_CLOSED")
    );
    assert_eq!(
        StreamFault::from_read(&StreamReadError::Reset(VarInt::from_u32(WT_SESSION_GONE))),
        StreamFault::Code("E_SESSION_CLOSED")
    );
    // An application code that merely looks similar stays a stream reset.
    assert_eq!(
        StreamFault::from_read(&StreamReadError::Reset(VarInt::from_u32(0x170d_7b69))),
        StreamFault::PeerReset(0x170d_7b69)
    );
}

#[test]
fn quic_connection_errors_have_no_peer_code() {
    let fault = StreamFault::from_quic_read(&wtransport::quinn::ReadError::ClosedStream);
    assert_eq!(fault, StreamFault::Code("E_SESSION_CLOSED"));
    assert_eq!(fault.message(), "E_SESSION_CLOSED");
}

#[test]
fn wtransport_reset_carries_the_peer_code() {
    let fault = StreamFault::from_read(&StreamReadError::Reset(VarInt::from_u32(42)));
    assert_eq!(fault, StreamFault::PeerReset(42));
    assert_eq!(
        StreamFault::from_read(&StreamReadError::NotConnected),
        StreamFault::Code("E_SESSION_CLOSED")
    );
}

#[test]
fn write_stopped_carries_the_unmapped_peer_code() {
    let fault = StreamFault::from_write(&StreamWriteError::Stopped(application_error::remap(44)));
    assert_eq!(fault, StreamFault::PeerStopped(44));
    assert_eq!(fault.code(), "E_STOP_SENDING");
    assert_eq!(
        fault.message(),
        "E_STOP_SENDING: stream stopped by peer (code 44)"
    );
    assert_eq!(
        StreamFault::from_write(&StreamWriteError::Stopped(VarInt::from_u32(0x170d_7b69))),
        StreamFault::PeerStopped(0x170d_7b69)
    );
}

#[test]
fn write_cut_off_by_the_session_ending_reads_as_the_session_closing() {
    assert_eq!(
        StreamFault::from_write(&StreamWriteError::NotConnected),
        StreamFault::Code("E_SESSION_CLOSED")
    );
    let gone = StreamFault::from_write(&StreamWriteError::Stopped(VarInt::from_u32(
        WT_SESSION_GONE,
    )));
    assert_eq!(gone, StreamFault::Code("E_SESSION_CLOSED"));
    assert_eq!(gone.message(), "E_SESSION_CLOSED");
    assert_eq!(
        StreamFault::peer_stopped(VarInt::from_u32(WT_SESSION_GONE)),
        StreamFault::Code("E_SESSION_CLOSED")
    );
}

#[test]
fn local_stream_closure_stays_a_stream_reset() {
    for err in [StreamWriteError::Closed, StreamWriteError::QuicProto] {
        assert_eq!(
            StreamFault::from_write(&err),
            StreamFault::Code("E_STREAM_RESET")
        );
    }
}

#[test]
fn peer_fault_messages_keep_the_code_prefix_the_parsers_read() {
    // `E_CODE:` is what WtCode::parse, the TS `E_CODE_RE` and the
    // `starts_with("E_STREAM_RESET")` checks in session.rs key on.
    for fault in [StreamFault::PeerReset(7), StreamFault::PeerStopped(7)] {
        assert!(fault.message().starts_with(&format!("{}: ", fault.code())));
    }
}

#[test]
fn into_napi_preserves_the_bare_code_message() {
    assert_eq!(
        StreamFault::Code("E_STREAM_RESET").into_error().to_string(),
        "E_STREAM_RESET"
    );
    assert_eq!(
        StreamFault::PeerReset(42).into_error().to_string(),
        "E_STREAM_RESET: stream reset by peer (code 42)"
    );
}

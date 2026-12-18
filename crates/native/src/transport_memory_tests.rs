use super::{
    TransportMemoryPolicy, H1B_DATAGRAM_RECEIVE_BUFFER_BYTES, H1B_DATAGRAM_SEND_BUFFER_BYTES,
};
use crate::limits::Limits;

#[test]
fn derives_default_flow_control_and_slot_snapshot() {
    let policy = TransportMemoryPolicy::from_limits(&Limits::default());

    assert_eq!(policy.stream_receive_window.get(), 256 * 1024);
    assert_eq!(policy.receive_window.get(), 2 * 1024 * 1024);
    assert_eq!(policy.send_window.get(), 2 * 1024 * 1024);
    assert_eq!(policy.datagram_receive_buffer_size, None);
    assert_eq!(policy.datagram_send_buffer_size, None);
    assert_eq!(policy.datagram_channel_capacity, 1748);
}

#[test]
fn malformed_relational_limits_stay_nonzero() {
    let limits = Limits {
        max_datagram_size: 0,
        max_queued_bytes_per_session: 0,
        max_queued_bytes_per_stream: 0,
        ..Limits::default()
    };

    let policy = TransportMemoryPolicy::from_limits(&limits);

    assert_eq!(policy.stream_receive_window.get(), 1);
    assert_eq!(policy.receive_window.get(), 1);
    assert_eq!(policy.send_window.get(), 1);
    assert_eq!(policy.datagram_channel_capacity, 1);
}

#[test]
fn payload_floor_wins_when_datagram_exceeds_stream_budgets() {
    let limits = Limits {
        max_datagram_size: 4096,
        max_queued_bytes_per_session: 1,
        max_queued_bytes_per_stream: 1,
        ..Limits::default()
    };

    let policy = TransportMemoryPolicy::from_limits(&limits);

    assert_eq!(policy.stream_receive_window.get(), 4096);
    assert_eq!(policy.receive_window.get(), 4096);
    assert_eq!(policy.send_window.get(), 4096);
    assert_eq!(policy.datagram_channel_capacity, 1);
}

#[test]
fn saturates_windows_at_quic_varint_limit() {
    let limits = Limits {
        max_queued_bytes_per_session: u64::MAX,
        max_queued_bytes_per_stream: u64::MAX,
        ..Limits::default()
    };

    let policy = TransportMemoryPolicy::from_limits(&limits);

    assert_eq!(policy.stream_receive_window.get(), (1_u64 << 62) - 1);
    assert_eq!(policy.receive_window.get(), (1_u64 << 62) - 1);
    assert_eq!(policy.send_window.get(), (1_u64 << 62) - 1);
    assert_eq!(policy.datagram_channel_capacity, 2048);
}

#[test]
fn applies_snapshot_to_real_quic_transport_config() {
    let policy = TransportMemoryPolicy::from_limits(&Limits {
        stream_receive_window: Some(111_111),
        receive_window: Some(222_222),
        send_window: Some(333_333),
        ..Limits::default()
    });
    let mut config = wtransport::config::QuicTransportConfig::default();

    policy.apply_flow_control(&mut config);
    let actual = format!("{config:?}");
    for (key, value) in [
        ("stream_receive_window", policy.stream_receive_window.get()),
        ("receive_window", policy.receive_window.get()),
        ("send_window", policy.send_window.get()),
    ] {
        assert!(actual.contains(&format!(" {key}: {value},")), "{actual}");
    }
}

#[test]
fn clamps_datagram_buffers_to_the_configured_payload_floor() {
    let limits = Limits {
        max_datagram_size: 1200,
        ..Limits::default()
    };
    let policy = TransportMemoryPolicy::from_limits(&limits).with_datagram_buffers(&limits, 64, 32);

    assert_eq!(policy.datagram_receive_buffer_size, Some(1200));
    assert_eq!(policy.datagram_send_buffer_size, Some(1200));
}

#[test]
fn applies_h1b_datagram_snapshot_to_real_quic_transport_config() {
    let limits = Limits::default();
    let policy = TransportMemoryPolicy::from_limits(&limits).with_h1b_datagram_buffers(&limits);
    assert_eq!(
        policy.datagram_receive_buffer_size,
        Some(H1B_DATAGRAM_RECEIVE_BUFFER_BYTES)
    );
    assert_eq!(policy.datagram_receive_buffer_size, Some(256 * 1024));
    assert_eq!(
        policy.datagram_send_buffer_size,
        Some(H1B_DATAGRAM_SEND_BUFFER_BYTES)
    );
    assert_eq!(policy.datagram_send_buffer_size, Some(64 * 1024));
    let mut config = wtransport::config::QuicTransportConfig::default();

    policy.apply_datagram_buffers(&mut config);
    let actual = format!("{config:?}");
    assert!(
        actual.contains("datagram_receive_buffer_size: Some(262144)"),
        "{actual}"
    );
    assert!(
        actual.contains("datagram_send_buffer_size: 65536,"),
        "{actual}"
    );
}

#[test]
fn explicit_windows_replace_the_derived_ones_and_leave_the_governors_alone() {
    let limits = Limits {
        stream_receive_window: Some(8 * 1024 * 1024),
        receive_window: Some(32 * 1024 * 1024),
        send_window: Some(4 * 1024 * 1024),
        ..Limits::default()
    };

    let policy = TransportMemoryPolicy::from_limits(&limits);

    assert_eq!(policy.stream_receive_window.get(), 8 * 1024 * 1024);
    assert_eq!(policy.receive_window.get(), 32 * 1024 * 1024);
    assert_eq!(policy.send_window.get(), 4 * 1024 * 1024);
    // The datagram channel is sized off the per-session governor, which the
    // window fields do not touch: same 1748 slots as the shipped default.
    assert_eq!(policy.datagram_channel_capacity, 1748);
}

#[test]
fn explicit_stream_window_still_lifts_the_derived_connection_windows() {
    let limits = Limits {
        stream_receive_window: Some(8 * 1024 * 1024),
        ..Limits::default()
    };

    let policy = TransportMemoryPolicy::from_limits(&limits);

    assert_eq!(policy.stream_receive_window.get(), 8 * 1024 * 1024);
    assert_eq!(policy.receive_window.get(), 8 * 1024 * 1024);
    assert_eq!(policy.send_window.get(), 8 * 1024 * 1024);
}

#[test]
fn explicit_connection_windows_may_sit_below_the_stream_window() {
    let limits = Limits {
        stream_receive_window: Some(8 * 1024 * 1024),
        receive_window: Some(1024 * 1024),
        send_window: Some(1024 * 1024),
        ..Limits::default()
    };

    let policy = TransportMemoryPolicy::from_limits(&limits);

    assert_eq!(policy.stream_receive_window.get(), 8 * 1024 * 1024);
    assert_eq!(policy.receive_window.get(), 1024 * 1024);
    assert_eq!(policy.send_window.get(), 1024 * 1024);
}

#[test]
fn explicit_windows_keep_the_payload_floor_and_the_varint_ceiling() {
    let limits = Limits {
        stream_receive_window: Some(1),
        receive_window: Some(u64::MAX),
        send_window: Some(u64::MAX),
        ..Limits::default()
    };

    let policy = TransportMemoryPolicy::from_limits(&limits);

    assert_eq!(policy.stream_receive_window.get(), 1200);
    assert_eq!(policy.receive_window.get(), (1_u64 << 62) - 1);
    assert_eq!(policy.send_window.get(), (1_u64 << 62) - 1);
}

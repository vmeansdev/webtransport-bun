use super::constructors_endpoint::wt_new_endpoint_with_options;
use super::constructors_peer::{wt_new_client_with_options, wt_new_server_with_options};
use super::session_io::{push_transmit_record, wt_recv_packet, wt_take_last_error};
use super::stream_tls_ops::wt_close_endpoint;
use super::{REGISTRY, parse_qpack_settings};
use crate::h3;

/// The explicit capacity is the more specific request, so it wins over the
/// boolean in both directions. Native resolves the same pair the same way;
/// a divergence here would give one backend a dynamic table the other
/// refuses on identical options.
#[test]
fn an_explicit_qpack_capacity_wins_over_the_boolean() {
    assert_eq!(
        parse_qpack_settings(&serde_json::json!({
            "enableDynamicQpack": true,
            "qpackMaxTableCapacity": 8192,
        })),
        h3::QpackLocalSettings {
            max_table_capacity: 8192,
            max_blocked_streams: 16,
        }
    );

    // Zero is a request, not an absent value: it asks for static-only even
    // though the boolean asks for a table.
    assert_eq!(
        parse_qpack_settings(&serde_json::json!({
            "enableDynamicQpack": true,
            "qpackMaxTableCapacity": 0,
        })),
        h3::QpackLocalSettings {
            max_table_capacity: 0,
            max_blocked_streams: 0
        }
    );

    assert_eq!(
        parse_qpack_settings(&serde_json::json!({ "enableDynamicQpack": true })),
        h3::QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 16
        }
    );

    assert_eq!(
        parse_qpack_settings(&serde_json::json!({})),
        h3::QpackLocalSettings {
            max_table_capacity: 0,
            max_blocked_streams: 0
        }
    );
}

/// The public options validator rejects oversized settings. This exercises
/// the internal bridge's defensive bounds if that validation is bypassed.
#[test]
fn qpack_settings_stay_within_the_hard_caps() {
    assert_eq!(
        parse_qpack_settings(&serde_json::json!({
            "qpackMaxTableCapacity": u64::MAX,
            "qpackBlockedStreams": u64::MAX,
        })),
        h3::QpackLocalSettings {
            max_table_capacity: 65_536,
            max_blocked_streams: 128,
        }
    );
}

#[test]
fn half_specified_server_cert_is_an_invalid_argument() {
    for field in ["certPem", "keyPem"] {
        let config = serde_json::json!({
            "isServer": true,
            "addr": "127.0.0.1:4433",
            "peerAddr": "127.0.0.1:5544",
            field: "pem",
        })
        .to_string();
        let created: serde_json::Value =
            serde_json::from_str(&wt_new_endpoint_with_options(&config)).expect("json");
        let error = created["error"].as_str().expect("error string");
        assert!(error.starts_with("E_INVALID_ARGUMENT:"), "{field}: {error}");
    }
}

/// `shareProcess0RttTicketStore` only chooses where 0-RTT tickets live, so
/// every bindgen constructor refuses it without `enable0Rtt`, with the
/// facade's text, as native refuses `allowEarlySession` without it.
#[test]
fn sharing_the_ticket_store_without_0rtt_is_refused_by_every_constructor() {
    type Constructor = fn(&str) -> String;
    let constructors: [(&str, Constructor, serde_json::Value); 3] = [
        (
            "wt_new_endpoint_with_options",
            wt_new_endpoint_with_options,
            serde_json::json!({ "isServer": true, "addr": "127.0.0.1:4433" }),
        ),
        (
            "wt_new_server_with_options",
            wt_new_server_with_options,
            serde_json::json!({
                "notBeforeUnix": time::OffsetDateTime::now_utc().unix_timestamp() - 60
            }),
        ),
        (
            "wt_new_client_with_options",
            wt_new_client_with_options,
            serde_json::json!({ "certHashesBase64": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" }),
        ),
    ];
    for (name, construct, base) in constructors {
        let config = |share: bool| {
            let mut config = base.clone();
            config["peerAddr"] = "127.0.0.1:5544".into();
            config["limits"] = serde_json::json!({
                "maxSessions": 16,
                "maxHandshakesInFlight": 16,
                "maxStreamsPerSessionBidi": 16,
                "maxStreamsPerSessionUni": 16,
                "maxStreamsGlobal": 64,
                "maxDatagramSize": 1200,
                "maxQueuedBytesGlobal": 1 << 20,
                "maxQueuedBytesPerSession": 1 << 18,
                "maxQueuedBytesPerStream": 1 << 16,
                "backpressureTimeoutMs": 5000,
                "handshakeTimeoutMs": 10000,
                "idleTimeoutMs": 60000
            });
            config["rateLimits"] = serde_json::json!({
                "handshakesPerSec": 20,
                "handshakesBurst": 40,
                "streamOpensPerSec": 200,
                "streamOpensBurst": 400,
                "datagramsIngressPerSec": 2000,
                "datagramsIngressBurst": 5000
            });
            config["enable0Rtt"] = (!share).into();
            config["shareProcess0RttTicketStore"] = share.into();
            config.to_string()
        };
        let refused: serde_json::Value =
            serde_json::from_str(&construct(&config(true))).expect("json");
        assert_eq!(
            refused["error"].as_str(),
            Some("E_INVALID_ARGUMENT: shareProcess0RttTicketStore requires enable0Rtt: true"),
            "{name} must refuse sharing without 0-RTT"
        );
        let created: serde_json::Value =
            serde_json::from_str(&construct(&config(false))).expect("json");
        let eid = created["eid"]
            .as_u64()
            .and_then(|eid| u32::try_from(eid).ok());
        let eid = eid.unwrap_or_else(|| panic!("{name} must accept enable0Rtt alone: {created}"));
        wt_close_endpoint(eid);
    }
}

#[test]
fn recv_packet_rejects_invalid_source_without_peer_fallback() {
    let config = serde_json::json!({
        "isServer": true,
        "addr": "127.0.0.1:4433",
        "peerAddr": "127.0.0.1:5544",
        "limits": {
            "maxSessions": 2000,
            "maxHandshakesInFlight": 200,
            "maxStreamsPerSessionBidi": 200,
            "maxStreamsPerSessionUni": 200,
            "maxStreamsGlobal": 50000,
            "maxDatagramSize": 1200,
            "maxQueuedBytesGlobal": 512 * 1024 * 1024,
            "maxQueuedBytesPerSession": 2 * 1024 * 1024,
            "maxQueuedBytesPerStream": 256 * 1024,
            "backpressureTimeoutMs": 5000,
            "handshakeTimeoutMs": 10000,
            "idleTimeoutMs": 60000
        },
        "rateLimits": {
            "handshakesPerSec": 20,
            "handshakesBurst": 40,
            "streamOpensPerSec": 200,
            "streamOpensBurst": 400,
            "datagramsIngressPerSec": 2000,
            "datagramsIngressBurst": 5000
        }
    })
    .to_string();
    let created: serde_json::Value =
        serde_json::from_str(&wt_new_endpoint_with_options(&config)).expect("endpoint json");
    let eid = created
        .get("eid")
        .and_then(|value| value.as_u64())
        .and_then(|value| u32::try_from(value).ok())
        .expect("endpoint id");

    wt_recv_packet(eid, b"ignored", "not-a-socket-address");

    let error = wt_take_last_error(eid);
    assert_eq!(error, "E_INTERNAL: invalid source address");
    assert!(!error.contains("127.0.0.1"));
    assert!(!error.contains("5544"));

    REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        let endpoint = registry.get_mut(&eid).expect("endpoint still registered");
        let snapshot: serde_json::Value =
            serde_json::from_str(&endpoint.governor_snapshot_json()).expect("snapshot json");
        assert_eq!(
            snapshot,
            serde_json::json!({
                "sessionsActive": 0,
                "wtSessionsActive": 0,
                "handshakesInFlight": 0,
                "streamsActiveGlobal": 0,
                "queuedBytesGlobal": 0,
                "hostTokensActive": 0,
                "rateLimitBucketCount": 0,
                "rateLimitPrefixBucketCount": 0,
                "rateLimitedHandshakeCount": 0,
                "rateLimitedByPrefixCount": 0,
                "rateLimitedStreamOpenCount": 0,
                "rateLimitedDatagramIngressCount": 0,
                "datagramsDroppedCount": 0,
                "datagramsDroppedTooLargeCount": 0,
                "datagramsDroppedTransportBufferCount": 0,
                "limitExceededCount": 0,
                "sessionClosedCount": 0,
                "handshakeTimeoutMs": 10000,
                "idleTimeoutMs": 60000,
            })
        );
    });

    wt_close_endpoint(eid);
}

#[test]
fn bridge_timestamp_requires_finite_exact_signed_seconds() {
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            super::parse_unix_seconds(value).unwrap_err(),
            "E_INTERNAL: notBeforeUnix must be finite"
        );
    }
    for value in [-0.5, 1.25, 2f64.powi(63), -2f64.powi(64)] {
        assert_eq!(
            super::parse_unix_seconds(value).unwrap_err(),
            "E_INTERNAL: notBeforeUnix must be an integer"
        );
    }
    for value in [i64::MIN, -1, 0, 1, i64::MAX - 1023] {
        assert_eq!(super::parse_unix_seconds(value as f64), Ok(value));
    }
}

#[test]
fn bridge_constructor_keeps_server_available_and_gates_unpinned_client() {
    for server in [true, false] {
        let id = super::constructors_endpoint::wt_new_endpoint(
            server,
            "127.0.0.1:4433",
            "127.0.0.1:5544",
        );
        if id != 0 {
            wt_close_endpoint(id);
        }
        assert_eq!(id != 0, server || cfg!(feature = "dev-insecure"));
    }
}

/// The record layout the TypeScript pump parses:
/// `[dest_len:u8 | dest:utf8 | pkt_len:u32-le | pkt]`.
#[test]
fn transmit_records_carry_the_destination_text_before_the_packet() {
    use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};
    let longest = SocketAddr::V6(SocketAddrV6::new(
        Ipv6Addr::from([0xffff; 8]),
        65535,
        0,
        u32::MAX,
    ));
    let destinations: [SocketAddr; 3] = [
        "192.0.2.7:4433".parse().unwrap(),
        "[2001:db8::1]:443".parse().unwrap(),
        longest,
    ];
    let mut out = Vec::new();
    let mut want = Vec::new();
    for (i, destination) in destinations.into_iter().enumerate() {
        let packet = vec![i as u8; 3 + i];
        push_transmit_record(&mut out, &packet, destination);
        let text = destination.to_string();
        want.push(text.len() as u8);
        want.extend_from_slice(text.as_bytes());
        want.extend_from_slice(&(packet.len() as u32).to_le_bytes());
        want.extend_from_slice(&packet);
    }
    assert_eq!(longest.to_string().len(), 58);
    assert_eq!(out, want, "transmit records differ from the wire layout");
}

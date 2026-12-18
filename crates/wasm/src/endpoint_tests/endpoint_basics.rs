use super::*;

#[test]
fn configured_handshake_and_idle_deadlines_drive_the_endpoint() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits {
        handshake_timeout_ms: 17,
        idle_timeout_ms: 29,
        ..WasmLimits::default()
    };
    let mut client = WtEndpoint::new_with_limits(Side::Client, caddr, saddr, limits).unwrap();
    assert_eq!(client.idle_timeout_ms, 29);

    let before = Instant::now();
    let conn = client.connect("localhost") as u32;
    let after = Instant::now();
    let handle = client.id_to_handle[&conn];
    let deadline = client.sessions[&handle]
        .connect_deadline
        .expect("connect deadline");
    assert!(deadline >= before + std::time::Duration::from_millis(17));
    assert!(deadline <= after + std::time::Duration::from_millis(17));
    assert!((0.0..=17.0).contains(&client.next_timeout_ms()));
}

#[test]
fn connection_peer_json_reports_each_side_remote_address() {
    let caddr: SocketAddr = "192.0.2.11:5544".parse().unwrap();
    let saddr: SocketAddr = "192.0.2.22:4433".parse().unwrap();
    let fallback: SocketAddr = "192.0.2.33:9999".parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, fallback).unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let cid = u32::try_from(client.connect("localhost")).unwrap();
    let mut server_conn: Option<u32> = None;
    let mut client_est = false;

    for _ in 0..400 {
        let a = relay_step_addr(&mut client, &mut server, caddr);
        let b = relay_step_addr(&mut server, &mut client, saddr);
        while let Some(ev) = server.poll_event() {
            if let WtEvent::SessionEstablished { conn, .. } = ev {
                server_conn = Some(conn);
            }
        }
        while let Some(ev) = client.poll_event() {
            if let WtEvent::SessionEstablished { .. } = ev {
                client_est = true;
            }
        }
        if server_conn.is_some() && client_est {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }

    let server_conn = server_conn.expect("server session established");
    assert!(client_est);

    // Each side reports the *other* side's address, matching native `peer`.

    let seen_by_server: serde_json::Value =
        serde_json::from_str(&server.connection_peer_json(server_conn)).unwrap();
    assert_eq!(
        seen_by_server["ip"],
        caddr.ip().to_string(),
        "server peer must use the live client IP"
    );
    assert_eq!(seen_by_server["port"], caddr.port());

    let seen_by_client: serde_json::Value =
        serde_json::from_str(&client.connection_peer_json(cid)).unwrap();
    assert_eq!(
        seen_by_client["ip"],
        saddr.ip().to_string(),
        "client peer must use the live server IP"
    );
    assert_eq!(seen_by_client["port"], saddr.port());
}

#[test]
fn connection_peer_json_fails_closed_for_an_unknown_connection() {
    let (server, _client, _cid) = endpoints();
    let parsed: serde_json::Value =
        serde_json::from_str(&server.connection_peer_json(9999)).unwrap();
    assert_eq!(parsed["error"], "E_SESSION_CLOSED: unknown connection");
    assert!(parsed.get("ip").is_none());
    assert!(
        parsed.get("port").is_none(),
        "unknown connection must not leak a port"
    );
}

#[test]
fn session_helpers_count_connect_streams_and_resolve_qsids() {
    use quinn_proto::{Dir, Side};

    let primary = StreamId::new(Side::Client, Dir::Bi, 0);
    let extra = StreamId::new(Side::Client, Dir::Bi, 1);
    let mut session = Session {
        primary: Primary::live_accepted(primary),
        ..Session::default()
    };
    session.extra_sessions.insert(extra);

    assert_eq!(session.active_wt_count(), 2);
    assert!(session.is_wt_connect(primary));
    assert!(session.is_wt_connect(extra));
    assert!(!session.is_wt_connect(StreamId::new(Side::Client, Dir::Bi, 9)));
    assert_eq!(session.all_connect_streams().count(), 2);
    assert_eq!(
        session.session_for_qsid(u64::from(primary) / 4),
        Some(primary)
    );
    assert_eq!(session.session_for_qsid(u64::from(extra) / 4), Some(extra));
    assert_eq!(session.session_for_qsid(999_999), None);

    set_closed(&mut session.primary, true);
    assert_eq!(
        session.active_wt_count(),
        1,
        "closed primary still counts extras"
    );
    set_established(&mut session.primary, false);
    assert_eq!(session.active_wt_count(), 1);
}

#[test]
fn endpoint_surface_helpers_and_constructor_variants() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;

    let (mut server, hash) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");
    assert_eq!(server.peer_addr(), caddr);
    assert!(!server.enable_0rtt());
    let snap: serde_json::Value = serde_json::from_str(&server.governor_snapshot_json()).unwrap();
    assert_eq!(snap["sessionsActive"], 0);
    assert_eq!(snap["handshakeTimeoutMs"], 10_000);
    assert_eq!(snap["wtSessionsActive"], 0);
    assert_eq!(snap["sessionClosedCount"], 0);

    let hashes = crate::verify::PinnedCertVerifier::parse_hashes(&hash).unwrap();
    let client =
        WtEndpoint::new_client_pinned_with_limits(saddr, hashes.clone(), WasmLimits::default())
            .expect("pinned client with limits");
    assert_eq!(client.peer_addr(), saddr);
    assert!(!client.conn_has_0rtt(999));
    assert!(!client.conn_accepted_0rtt(999));

    let client_0rtt = WtEndpoint::new_client_pinned_with_options(
        saddr,
        hashes,
        EndpointOptions {
            zero_rtt: ZeroRttMode::Private,
            ..EndpointOptions::default()
        },
    )
    .expect("0rtt pinned client");
    assert!(client_0rtt.enable_0rtt());

    let mut server_mut = server;
    server_mut.set_wt_max_sessions(0);
    assert_eq!(server_mut.wt_max_sessions(), 1);
    server_mut.set_wt_max_sessions(10_000);
    assert_eq!(server_mut.wt_max_sessions(), 256);
}

#[test]
fn release_unknown_host_token_is_false_and_open_stream_unknown_fails() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    assert!(!endpoint.release_host_token(123));
    assert_eq!(endpoint.open_stream(7, 0, StreamKind::Bidi), -1);
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: unknown connection")
    );
    assert!(endpoint.max_datagram_size(7, 0).is_none());
}

#[test]
fn new_generated_cert_0rtt_and_rate_limit_variants_construct() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, hash) = WtEndpoint::new_with_generated_cert_with_options(
        caddr,
        "localhost",
        7,
        now_unix,
        EndpointOptions {
            zero_rtt: ZeroRttMode::Private,
            ..EndpointOptions::default()
        },
    )
    .expect("0rtt generated cert server");
    assert!(server.enable_0rtt());
    use base64::{engine::general_purpose::STANDARD, Engine};
    assert_eq!(STANDARD.decode(&hash).unwrap().len(), 32);
    let snapshot: serde_json::Value = serde_json::from_str(&server.tls_snapshot_json()).unwrap();
    assert_eq!(snapshot["defaultCertHashBase64"], hash);

    let (server2, _) = WtEndpoint::new_with_generated_cert_with_options(
        caddr,
        "localhost",
        7,
        now_unix,
        EndpointOptions::default(),
    )
    .expect("rate-limit generated cert server");
    assert!(!server2.enable_0rtt());
}

/// The endpoint builder leaves validation to the governor and the rate
/// limiter, and still refuses each invalid input with its own text, limits
/// first.
#[test]
fn invalid_limits_and_rate_limits_refuse_endpoint_construction() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let bad_limits = WasmLimits {
        max_sessions: 0,
        ..WasmLimits::default()
    };
    let bad_rates = WasmRateLimits {
        handshakes_per_sec: 0,
        ..WasmRateLimits::default()
    };
    let build = |limits: &WasmLimits, rate_limits: &WasmRateLimits| {
        WtEndpoint::with_options(
            Side::Server,
            saddr,
            caddr,
            EndpointOptions {
                limits: limits.clone(),
                rate_limits: rate_limits.clone(),
                ..EndpointOptions::default()
            },
        )
        .err()
    };
    let limits_error = "E_INTERNAL: maxSessions must be a positive integer";
    let rates_error = "E_INTERNAL: rateLimits.handshakesPerSec must be a positive integer";
    assert_eq!(
        build(&bad_limits, &WasmRateLimits::default()).as_deref(),
        Some(limits_error),
        "invalid limits must refuse construction"
    );
    assert_eq!(
        build(&WasmLimits::default(), &bad_rates).as_deref(),
        Some(rates_error),
        "invalid rate limits must refuse construction"
    );
    assert_eq!(
        build(&bad_limits, &bad_rates).as_deref(),
        Some(limits_error),
        "limits are checked before rate limits"
    );
}

#[test]
fn sooner_deadline_and_active_wt_count_edges() {
    use quinn_proto::{Dir, Side};
    let now = Instant::now();
    let later = now + std::time::Duration::from_millis(10);
    assert_eq!(sooner_deadline(None, later), Some(later));
    assert_eq!(sooner_deadline(Some(now), later), Some(now));
    assert_eq!(sooner_deadline(Some(later), now), Some(now));

    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    let accepted = PrimaryConnect {
        stream: sid,
        origin: ConnectOrigin::PeerOpened,
    };
    let sess = Session {
        primary: primary_state(Some(accepted), true, true),
        ..Session::default()
    };
    assert_eq!(sess.active_wt_count(), 0);
    let sess2 = Session {
        primary: primary_state(Some(accepted), false, false),
        ..Session::default()
    };
    assert_eq!(sess2.active_wt_count(), 0);
}

#[test]
fn endpoint_branch_helpers_cover_remaining_edges() {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    let dest = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433);
    let mut out = Vec::new();
    push_transmit_if_ready(&mut out, Vec::new(), Some(dest));
    assert!(out.is_empty());
    push_transmit_if_ready(&mut out, b"pkt".to_vec(), None);
    assert!(out.is_empty());
    push_transmit_if_ready(&mut out, b"pkt".to_vec(), Some(dest));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0], (b"pkt".to_vec(), dest));

    assert!(should_backpressure_zero_progress_read(0, false, true));
    assert!(!should_backpressure_zero_progress_read(1, false, true));
    assert!(!should_backpressure_zero_progress_read(0, true, true));
    assert!(!should_backpressure_zero_progress_read(0, false, false));

    assert!(should_emit_stream_payload(false, false));
    assert!(should_emit_stream_payload(true, true));
    assert!(!should_emit_stream_payload(true, false));

    assert!(should_emit_self_bidi_chunk(true, false));
    assert!(should_emit_self_bidi_chunk(false, true));
    assert!(!should_emit_self_bidi_chunk(false, false));

    let now = Instant::now();
    let later = now + std::time::Duration::from_millis(50);
    let earlier = now - std::time::Duration::from_millis(5);
    assert_eq!(
        next_timeout_value(now, Some(later)),
        50.0,
        "future timer must report milliseconds"
    );
    assert_eq!(
        next_timeout_value(now, Some(now)),
        0.0,
        "deadline equality is due"
    );
    let connect = Some(PrimaryConnect {
        stream: StreamId::new(Side::Client, Dir::Bi, 0),
        origin: ConnectOrigin::SelfOpened,
    });
    let pending = primary_state(connect, false, false);
    let live = primary_state(connect, true, false);
    let refused = primary_state(connect, false, true);
    let ended = primary_state(connect, true, true);
    assert!(
        connect_deadline_expired(pending, Some(now), now),
        "CONNECT expires at equality"
    );
    assert_eq!(next_timeout_value(now, Some(earlier)), 0.0);
    assert_eq!(next_timeout_value(now, None), -1.0);

    assert!(connect_deadline_expired(pending, Some(earlier), now));
    assert!(connect_deadline_expired(
        Primary::Unopened,
        Some(earlier),
        now
    ));
    assert!(!connect_deadline_expired(live, Some(earlier), now));
    assert!(!connect_deadline_expired(refused, Some(earlier), now));
    assert!(!connect_deadline_expired(pending, Some(later), now));
    assert!(!connect_deadline_expired(pending, None, now));

    assert!(datagram_payload_exceeds_caps(100, 50, None));
    assert!(datagram_payload_exceeds_caps(40, 100, Some(30)));
    assert!(!datagram_payload_exceeds_caps(40, 100, Some(50)));
    assert!(!datagram_payload_exceeds_caps(40, 100, None));

    assert!(live.live_stream().is_some());
    assert!(ended.live_stream().is_none());
    assert!(pending.live_stream().is_none());
    assert!(Primary::Unopened.live_stream().is_none());

    assert!(pending.awaiting_establish());
    assert!(Primary::Unopened.awaiting_establish());
    assert!(!live.awaiting_establish());
    assert!(!refused.awaiting_establish());
    assert!(!ended.awaiting_establish());

    assert!(should_stop_read_batch(false, true));
    assert!(should_stop_read_batch(true, false));
    assert!(!should_stop_read_batch(true, true));

    assert!(!should_wait_for_event_slots(0, false));
    assert!(!should_wait_for_event_slots(2, true));
    assert!(should_wait_for_event_slots(2, false));

    assert!(should_reset_send_on_wt_reject(true));
    assert!(!should_reset_send_on_wt_reject(false));

    assert!(qpack_blocking_forbidden(0));
    assert!(!qpack_blocking_forbidden(1));
    assert!(!qpack_blocking_forbidden(16));

    assert!(!chunk_carries_payload(0));
    assert!(chunk_carries_payload(1));
    assert!(chunk_carries_payload(64));
}

#[test]
fn each_side_sees_the_peers_max_sessions_and_no_flow_limits_by_default() {
    let (server, client, _cid) = establish_pair_with(3, |_, client| client.set_wt_max_sessions(7));
    for (peer, remote_limit) in [
        (peer_settings_of(&client), 3),
        (peer_settings_of(&server), 7),
    ] {
        assert_eq!(
            peer.max_sessions, remote_limit,
            "max sessions must come from the remote peer"
        );
        assert_eq!(
            (
                peer.wt_initial_max_streams_uni,
                peer.wt_initial_max_streams_bidi,
                peer.wt_initial_max_data
            ),
            (0, 0, 0)
        );
    }
}

#[test]
fn extra_settings_reach_the_peer() {
    let (_server, client, _cid) = establish_pair_with(2, |server, _| {
        server.set_test_extra_settings(vec![
            (h3::setting::WT_INITIAL_MAX_STREAMS_UNI, 1u64 << 60),
            (h3::setting::WT_INITIAL_MAX_STREAMS_BIDI, 1u64 << 59),
            (h3::setting::WT_INITIAL_MAX_DATA, (1u64 << 62) - 1),
        ]);
    });
    let peer = peer_settings_of(&client);
    assert_eq!(peer.wt_initial_max_streams_uni, 1 << 60);
    assert_eq!(peer.wt_initial_max_streams_bidi, 1 << 59);
    assert_eq!(peer.wt_initial_max_data, (1 << 62) - 1);
    assert_eq!(peer.max_sessions, 2);
}

#[test]
fn next_timeout_tracks_pending_client_connect_deadline() {
    use quinn_proto::{Dir, Side};
    let (mut client, h, _conn_id) = client_with_established_peer(2);
    let pending_sid = StreamId::new(Side::Client, Dir::Bi, 4);
    let deadline = Instant::now() + std::time::Duration::from_millis(40);
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(
            pending_sid,
            PendingClientConnect {
                rx: Vec::new().into(),
                deadline: Some(deadline),
            },
        );
    let ms = client.next_timeout_ms();
    assert!(
        (0.0..=40.0).contains(&ms),
        "pending CONNECT deadline must contribute to next_timeout_ms (got {ms})"
    );
}

#[test]
fn handle_timeout_fires_quic_timer_and_pending_with_conn() {
    let (mut server, mut client, cid) = establish_pair(2);
    let secondary = client.open_wt_session(cid);
    assert!(secondary > 0, "{:?}", client.take_last_error());
    let h = *client.id_to_handle.get(&cid).unwrap();
    let pending_sid = *client
        .sessions
        .get(&h)
        .unwrap()
        .pending_client_connects
        .keys()
        .next()
        .expect("pending secondary");
    let t0 = Instant::now();
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .get_mut(&pending_sid)
        .unwrap()
        .deadline = Some(t0);
    // Far-future `now` forces poll_timeout() <= now; same tick also expires pending.
    let later = t0 + std::time::Duration::from_secs(3_600);
    client.handle_timeout(later);
    server.handle_timeout(later);
    assert!(client.events.iter().any(|e| matches!(
        e,
        WtEvent::SessionClosed { session_id, .. } if *session_id == u64::from(pending_sid)
    )));
}

#[test]
fn datagram_admission_requires_establishment_before_checking_capacity_on_both_roles() {
    let (mut server, mut client, cid) = endpoints();
    assert!(relay_client_to_server(&mut client, &mut server));
    let scid = *server
        .id_to_handle
        .keys()
        .next()
        .expect("server accepted initial");
    for (peer, id) in [(&mut server, scid), (&mut client, cid)] {
        let limit = peer.governor.limits().max_queued_bytes_per_session;
        let held = peer
            .governor
            .reserve_event_bytes(id, 0, None, limit)
            .unwrap();
        for reservation in [Some(held), None] {
            assert!(!peer.send_datagram(id, 0, b"x"));
            assert_eq!(
                peer.take_last_error().as_deref(),
                Some("E_SESSION_CLOSED: session not established")
            );
            drop(reservation);
        }
    }

    let (mut server, mut client, cid) = establish_pair(1);
    let scid = *server.id_to_handle.keys().next().unwrap();
    for (peer, id) in [(&mut server, scid), (&mut client, cid)] {
        let limit = peer.governor.limits().max_queued_bytes_per_session;
        let held = peer
            .governor
            .reserve_event_bytes(id, 0, None, limit)
            .unwrap();
        assert!(!peer.send_datagram(id, 0, b"x"));
        assert_eq!(
            peer.take_last_error().as_deref(),
            Some("E_WOULD_BLOCK: datagram byte budget full")
        );
        drop(held);
        assert!(peer.send_datagram(id, 0, b"x"));
    }
}

/// `getStats()` must report live quinn counters for a connected peer and fail
/// closed with a stable error for a connection id the endpoint never issued.
#[test]
fn connection_stats_json_reports_live_counters_and_fails_closed_when_unknown() {
    let (mut server, mut client, cid) = endpoints();

    let unknown: serde_json::Value =
        serde_json::from_str(&client.connection_stats_json(4242, 0)).expect("unknown stats json");
    assert_eq!(unknown["error"], "E_SESSION_CLOSED: unknown connection");
    assert!(unknown.get("bytesSent").is_none());

    let mut established = false;
    for _ in 0..400 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if let WtEvent::SessionEstablished { .. } = ev {
                established = true;
            }
        }
        while server.poll_event().is_some() {}
        if established {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(established, "session must establish");

    // Advance only the transmit side until both byte and packet counts
    // are asymmetric. Use the live QUIC snapshot as the serialization oracle.
    let handle = client.id_to_handle[&cid];
    let mut out = Vec::new();
    for _ in 0..8 {
        assert!(client.send_datagram(cid, 0, &[7; 900]));
        client.poll_transmits(Instant::now(), &mut out);
        let wire = client.conns[&handle].stats();
        if wire.udp_tx.datagrams != wire.udp_rx.datagrams && wire.udp_tx.bytes != wire.udp_rx.bytes
        {
            break;
        }
    }
    let wire = client.conns[&handle].stats();
    assert_ne!(wire.udp_tx.datagrams, wire.udp_rx.datagrams);
    assert_ne!(wire.udp_tx.bytes, wire.udp_rx.bytes);
    let stats: serde_json::Value =
        serde_json::from_str(&client.connection_stats_json(cid, 0)).expect("live stats json");
    assert_eq!(
        stats["bytesSent"], wire.udp_tx.bytes,
        "bytesSent must match QUIC TX bytes"
    );
    assert_eq!(
        stats["bytesReceived"], wire.udp_rx.bytes,
        "bytesReceived must match QUIC RX bytes"
    );
    assert_eq!(
        stats["packetsSent"], wire.udp_tx.datagrams,
        "packetsSent must match QUIC TX datagrams"
    );
    assert_eq!(
        stats["packetsReceived"], wire.udp_rx.datagrams,
        "packetsReceived must match QUIC RX datagrams"
    );
    let rtt_ms = wire.path.rtt.as_secs_f64() * 1000.0;
    assert!(
        (stats["smoothedRttMs"].as_f64().unwrap() - rtt_ms).abs() <= 1e-9,
        "raw RTT must be in milliseconds"
    );
    assert!(stats.get("error").is_none());
    assert!(stats["bytesSent"].as_u64().expect("bytesSent") > 0);
    assert!(stats["bytesReceived"].as_u64().expect("bytesReceived") > 0);
    assert!(stats["packetsSent"].as_u64().expect("packetsSent") > 0);
    assert!(stats["packetsReceived"].as_u64().expect("packetsReceived") > 0);
    assert!(stats["smoothedRttMs"].as_f64().expect("smoothedRttMs") >= 0.0);
    // W3C requires the datagrams member; quinn-proto counts no lost or
    // expired datagrams, so only the endpoint's own drops are reported.
    assert_eq!(
        stats["datagrams"],
        serde_json::json!({ "droppedIncoming": 0 })
    );
}

/// An authority with no host cannot key a TLS server name, so `connect()` must
/// reject it up front instead of handing an empty SNI to quinn.
#[test]
fn connect_with_a_host_less_authority_fails_closed() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).expect("client endpoint");

    assert_eq!(client.connect(":4433"), -1);
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_INVALID_ARGUMENT: empty authority host")
    );
    assert!(
        client.connect("localhost") == 1,
        "a real authority still connects"
    );
}

#[test]
fn next_timeout_includes_only_connect_and_sessionless_deadlines() {
    let (mut client, h, _) = client_with_established_peer(2);
    // No transport timers in this synthetic session. A past deadline is
    // immediately due (zero), distinct from no deadline (-1).
    for (established, closed, expected) in [
        (false, false, 0.0),
        (false, true, -1.0),
        (true, false, -1.0),
        (true, true, 0.0),
    ] {
        let session = client.sessions.get_mut(&h).unwrap();
        session.primary = primary_state(session.primary.connect(), established, closed);
        session.connect_deadline = Some(Instant::now());
        assert_eq!(
            client.next_timeout_ms(),
            expected,
            "established={established}, closed={closed}"
        );
    }
}

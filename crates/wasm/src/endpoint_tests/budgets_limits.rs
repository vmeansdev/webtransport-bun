use super::*;

#[test]
fn rust_event_bytes_stay_reserved_through_bridge_transfer_and_teardown() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits {
        max_datagram_size: 4,
        max_queued_bytes_global: 4,
        max_queued_bytes_per_session: 4,
        max_queued_bytes_per_stream: 4,
        ..WasmLimits::default()
    };
    let mut endpoint = WtEndpoint::new_with_limits(Side::Server, saddr, caddr, limits).unwrap();

    endpoint.push_event(WtEvent::Datagram {
        conn: 7,
        session_id: 0,
        data: vec![1; 4],
    });
    assert_eq!(endpoint.governor.snapshot(7, None).queued_bytes_global, 4);
    endpoint.push_event(WtEvent::Datagram {
        conn: 7,
        session_id: 0,
        data: vec![2],
    });
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_QUEUE_FULL: maxQueuedBytesGlobal reached")
    );
    assert_eq!(endpoint.events.len(), 1, "limit+1 event is not retained");

    let encoded = endpoint.poll_event_encoded().expect("encoded event");
    assert_eq!(encoded, [3, 7, 0, 4, 1, 1, 1, 1, 1]);
    let transferred = endpoint.governor.snapshot(7, None);
    assert_eq!(transferred.queued_bytes_global, 4);
    assert_eq!(transferred.host_tokens_active, 1);

    assert_eq!(endpoint.governor.release_all_host_tokens(), 1);
    assert_eq!(
        endpoint.governor.snapshot(7, None),
        crate::governor::GovernorSnapshot::default()
    );
}

#[test]
fn bridge_transfer_failure_fails_closed_instead_of_encoding_token_zero() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits {
        max_queued_bytes_global: 2,
        max_queued_bytes_per_session: 2,
        max_queued_bytes_per_stream: 2,
        ..WasmLimits::default()
    };
    let mut endpoint = WtEndpoint::new_with_limits(Side::Server, saddr, caddr, limits).unwrap();
    endpoint.governor.set_host_token_ceiling_for_test(1);
    endpoint.push_event(WtEvent::Datagram {
        conn: 1,
        session_id: 0,
        data: vec![1],
    });
    endpoint.push_event(WtEvent::Datagram {
        conn: 1,
        session_id: 0,
        data: vec![2],
    });

    assert_eq!(endpoint.poll_event_encoded().unwrap(), [3, 1, 0, 1, 1, 1]);
    // The second transfer fails: the payload must never be delivered with
    // an unaccounted token-0, and the failure must be observable — the
    // affected connection fails closed with a Closed event instead of the
    // payload silently vanishing.
    let closed = endpoint
        .poll_event_encoded()
        .expect("failed transfer surfaces a Closed event");
    assert_eq!(closed[0], crate::event::tag::CLOSED);
    assert_eq!(
        crate::varint::decode(&closed[1..]).map(|(conn, _)| conn),
        Some(1),
        "Closed event targets the connection whose payload was dropped"
    );
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: host reservation token space exhausted")
    );
    assert!(
        endpoint.poll_event_encoded().is_none(),
        "queue is drained after the fail-closed teardown"
    );
    let snapshot = endpoint.governor.snapshot(1, None);
    assert_eq!(snapshot.host_tokens_active, 1);
    assert_eq!(snapshot.queued_bytes_global, 1);
    assert_eq!(endpoint.governor.release_all_host_tokens(), 1);
    assert_eq!(
        endpoint.governor.snapshot(1, None),
        crate::governor::GovernorSnapshot::default()
    );
}

#[test]
fn event_item_cap_accepts_exact_boundary_and_rejects_limit_plus_one() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    endpoint.events = std::iter::repeat_n(WtEvent::Connected { conn: 1 }, 65_535).collect();
    endpoint.event_reservations = std::iter::repeat_with(|| None).take(65_535).collect();

    endpoint.push_event(WtEvent::Connected { conn: 2 });
    assert_eq!(
        endpoint.events.len(),
        65_536,
        "event 65536 must be admitted"
    );
    assert_eq!(endpoint.event_reservations.len(), 65_536);
    assert!(matches!(
        endpoint.events.back(),
        Some(WtEvent::Connected { conn: 2 })
    ));
    assert_eq!(endpoint.take_last_error(), None);

    endpoint.push_event(WtEvent::Connected { conn: 3 });
    assert!(
        matches!(endpoint.events.back(), Some(WtEvent::Connected { conn: 2 })),
        "overflow must preserve the admitted tail"
    );
    assert_eq!(endpoint.events.len(), 65_536);
    assert_eq!(endpoint.event_reservations.len(), 65_536);
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_QUEUE_FULL: event queue item cap reached")
    );
}

#[test]
fn error_close_releases_governor_budget_before_connection_lost() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let conn = client.connect("localhost") as u32;
    let mut established = false;
    for _ in 0..400 {
        relay_client_to_server(&mut client, &mut server);
        relay_server_to_client(&mut server, &mut client);
        while let Some(event) = client.poll_event() {
            if matches!(event, WtEvent::SessionEstablished { .. }) {
                established = true;
            }
        }
        while server.poll_event().is_some() {}
        if established {
            break;
        }
    }
    assert!(established, "session establishes before budget assertions");
    assert!(client.open_stream(conn, 0, StreamKind::Bidi) > 0);
    let h = *client.id_to_handle.get(&conn).unwrap();
    assert!(
        client.session_reservations.contains_key(&h),
        "established session carries a session reservation"
    );
    assert_eq!(client.stream_reservations.len(), 1);

    // The budget must free at the close site itself — BEFORE any further
    // drive/pump surfaces ConnectionLost and runs cleanup_connection.
    client.close_conn_protocol_error(h, 0x0102, b"test");
    assert!(!client.handshake_reservations.contains_key(&h));
    assert!(!client.session_reservations.contains_key(&h));
    assert!(client.stream_reservations.is_empty());
    // Connection state stays with quinn's lifecycle (not torn down here);
    // the eventual cleanup_connection is a budget no-op.
    assert!(client.conns.contains_key(&h));
}

#[test]
fn reliable_stream_data_larger_than_event_budget_is_backpressured_not_dropped() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits {
        max_queued_bytes_global: 16 * 1024,
        max_queued_bytes_per_session: 8 * 1024,
        max_queued_bytes_per_stream: 4 * 1024,
        ..WasmLimits::default()
    };
    let mut server =
        WtEndpoint::new_with_limits(Side::Server, saddr, caddr, limits.clone()).unwrap();
    let mut client = WtEndpoint::new_with_limits(Side::Client, caddr, saddr, limits).unwrap();
    let conn = client.connect("localhost") as u32;
    let mut server_established = false;
    let mut client_established = false;

    for _ in 0..600 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(event) = server.poll_event() {
            if matches!(event, WtEvent::SessionEstablished { .. }) {
                server_established = true;
            }
        }
        while let Some(event) = client.poll_event() {
            if matches!(event, WtEvent::SessionEstablished { .. }) {
                client_established = true;
            }
        }
        if server_established && client_established {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(server_established && client_established);

    let stream = client.open_stream(conn, 0, StreamKind::Bidi);
    assert!(stream >= 0);
    let stream = stream as u32;
    let payload: Vec<u8> = (0..64 * 1024).map(|index| (index % 251) as u8).collect();
    let mut sent = 0usize;
    let mut received = Vec::with_capacity(payload.len());

    for _ in 0..10_000 {
        if sent < payload.len() {
            let accepted = client.stream_write(stream, &payload[sent..]);
            assert!(accepted >= 0, "stream write should not fail");
            sent += accepted as usize;
        }
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(event) = server.poll_event() {
            match event {
                WtEvent::StreamOpened { stream, .. } => server.stream_resume(stream),
                WtEvent::StreamData { data, .. } => received.extend_from_slice(&data),
                _ => {}
            }
        }
        while client.poll_event().is_some() {}
        if sent == payload.len() && received.len() == payload.len() {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }

    assert_eq!(sent, payload.len(), "the sender accepted the full payload");
    assert_eq!(
        received, payload,
        "reliable stream bytes must never be dropped"
    );
    assert_eq!(server.take_last_error(), None);
}

#[test]
fn full_event_queue_backpressures_reliable_stream_reads_without_losing_bytes() {
    let (mut server, mut client, _cid) = endpoints();
    let mut server_conn = None;
    let mut client_established = false;
    let mut client_stream = None;

    for _ in 0..2_000 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(event) = server.poll_event() {
            if let WtEvent::SessionEstablished { conn, .. } = event {
                server_conn = Some(conn);
            }
        }
        while let Some(event) = client.poll_event() {
            match event {
                WtEvent::SessionEstablished { .. } => client_established = true,
                WtEvent::StreamOpened { stream, .. } => client_stream = Some(stream),
                _ => {}
            }
        }
        if client_established && client_stream.is_none() {
            let stream = server.open_stream(server_conn.expect("server conn"), 0, StreamKind::Bidi);
            assert!(stream >= 0);
        }
        if client_established && client_stream.is_some() {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }

    let client_stream = client_stream.expect("client observed opened stream");
    server.events =
        std::iter::repeat_n(WtEvent::Connected { conn: 9 }, MAX_PENDING_EVENTS).collect();
    server.event_reservations = std::iter::repeat_with(|| None)
        .take(MAX_PENDING_EVENTS)
        .collect();

    assert_eq!(client.stream_write(client_stream, b"queued-data"), 11);

    for _ in 0..10 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while client.poll_event().is_some() {}
        if !moved {
            break;
        }
    }

    assert_eq!(server.events.len(), MAX_PENDING_EVENTS);
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_QUEUE_FULL: event queue item cap reached")
    );

    assert!(matches!(
        server.poll_event(),
        Some(WtEvent::Connected { conn: 9 })
    ));
    assert!(matches!(
        server.events.back(),
        Some(WtEvent::StreamData { data, .. }) if data == b"queued-data"
    ));
}

#[test]
fn releasing_one_host_token_resumes_other_connections_blocked_by_global_capacity() {
    let limits = WasmLimits {
        max_queued_bytes_global: 4,
        max_queued_bytes_per_session: 4,
        max_queued_bytes_per_stream: 4,
        ..WasmLimits::default()
    };
    let saddr: SocketAddr = "127.0.0.1:443".parse().unwrap();
    let a_addr: SocketAddr = "127.0.0.1:1001".parse().unwrap();
    let b_addr: SocketAddr = "127.0.0.1:1002".parse().unwrap();

    let mut server =
        WtEndpoint::new_with_limits(Side::Server, saddr, a_addr, limits.clone()).unwrap();
    let mut client_a =
        WtEndpoint::new_with_limits(Side::Client, a_addr, saddr, limits.clone()).unwrap();
    let mut client_b = WtEndpoint::new_with_limits(Side::Client, b_addr, saddr, limits).unwrap();
    client_a.connect("localhost");
    client_b.connect("localhost");

    fn drain2(from: &mut WtEndpoint) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut pkts = Vec::new();
        from.poll_transmits(Instant::now(), &mut pkts);
        pkts.into_iter().map(|(p, dest)| (dest, p)).collect()
    }

    let mut conn_a = None;
    let mut conn_b = None;
    let mut client_a_established = false;
    let mut client_b_established = false;
    let mut stream_a = None;
    let mut stream_b = None;
    let mut opened = false;

    for _ in 0..3_000 {
        let mut wire: Vec<(SocketAddr, SocketAddr, Vec<u8>)> = Vec::new();
        for (dest, p) in drain2(&mut client_a) {
            wire.push((a_addr, dest, p));
        }
        for (dest, p) in drain2(&mut client_b) {
            wire.push((b_addr, dest, p));
        }
        for (dest, p) in drain2(&mut server) {
            wire.push((saddr, dest, p));
        }
        let moved = !wire.is_empty();
        for (src, dest, p) in wire {
            let now = Instant::now();
            if dest == saddr {
                server.recv(now, src, &p);
            } else if dest == a_addr {
                client_a.recv(now, src, &p);
            } else if dest == b_addr {
                client_b.recv(now, src, &p);
            }
        }
        while let Some(event) = server.poll_event() {
            if let WtEvent::SessionEstablished { conn, .. } = event {
                if conn_a.is_none() {
                    conn_a = Some(conn);
                } else if Some(conn) != conn_a {
                    conn_b = Some(conn);
                }
            }
        }
        while let Some(event) = client_a.poll_event() {
            match event {
                WtEvent::SessionEstablished { .. } => client_a_established = true,
                WtEvent::StreamOpened { stream, .. } => stream_a = Some(stream),
                _ => {}
            }
        }
        while let Some(event) = client_b.poll_event() {
            match event {
                WtEvent::SessionEstablished { .. } => client_b_established = true,
                WtEvent::StreamOpened { stream, .. } => stream_b = Some(stream),
                _ => {}
            }
        }
        if conn_a.is_some()
            && conn_b.is_some()
            && client_a_established
            && client_b_established
            && !opened
            && let (Some(conn_a), Some(conn_b)) = (conn_a, conn_b)
        {
            assert!(server.open_stream(conn_a, 0, StreamKind::Bidi) >= 0);
            assert!(server.open_stream(conn_b, 0, StreamKind::Bidi) >= 0);
            opened = true;
        }
        if stream_a.is_some() && stream_b.is_some() {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client_a.handle_timeout(now);
            client_b.handle_timeout(now);
        }
    }

    let stream_a = stream_a.expect("client a stream");
    let stream_b = stream_b.expect("client b stream");
    assert_eq!(client_a.stream_write(stream_a, b"aaaa"), 4);

    let (first_conn, token_a) = 'token_a: {
        for _ in 0..3000 {
            let mut wire: Vec<(SocketAddr, SocketAddr, Vec<u8>)> = Vec::new();
            for (dest, p) in drain2(&mut client_a) {
                wire.push((a_addr, dest, p));
            }
            for (dest, p) in drain2(&mut client_b) {
                wire.push((b_addr, dest, p));
            }
            for (dest, p) in drain2(&mut server) {
                wire.push((saddr, dest, p));
            }
            let moved = !wire.is_empty();
            for (src, dest, p) in wire {
                let now = Instant::now();
                if dest == saddr {
                    server.recv(now, src, &p);
                } else if dest == a_addr {
                    client_a.recv(now, src, &p);
                } else if dest == b_addr {
                    client_b.recv(now, src, &p);
                }
            }
            if let Some(encoded) = server.poll_event_encoded()
                && let Some((conn, _stream, _fin, data, token)) = decode_stream_data_event(&encoded)
            {
                assert_eq!(data, b"aaaa");
                break 'token_a (conn, token);
            }
            if !moved {
                let now = Instant::now();
                server.handle_timeout(now);
                client_a.handle_timeout(now);
            }
        }
        panic!("first client payload was never delivered");
    };
    assert!(token_a > 0, "first payload must retain a host token");

    assert_eq!(client_b.stream_write(stream_b, b"bbbb"), 4);
    for _ in 0..20 {
        let mut wire: Vec<(SocketAddr, SocketAddr, Vec<u8>)> = Vec::new();
        for (dest, p) in drain2(&mut client_a) {
            wire.push((a_addr, dest, p));
        }
        for (dest, p) in drain2(&mut client_b) {
            wire.push((b_addr, dest, p));
        }
        for (dest, p) in drain2(&mut server) {
            wire.push((saddr, dest, p));
        }
        let moved = !wire.is_empty();
        for (src, dest, p) in wire {
            let now = Instant::now();
            if dest == saddr {
                server.recv(now, src, &p);
            } else if dest == a_addr {
                client_a.recv(now, src, &p);
            } else if dest == b_addr {
                client_b.recv(now, src, &p);
            }
        }
        assert!(
            server.poll_event_encoded().is_none(),
            "global capacity should block the second connection until release"
        );
        if !moved {
            break;
        }
    }

    assert!(server.release_host_token(token_a));
    let encoded = server
        .poll_event_encoded()
        .expect("releasing one token should immediately resume the other connection");
    let (conn, _stream, _fin, data, token_b) =
        decode_stream_data_event(&encoded).expect("stream data event");
    assert_ne!(conn, first_conn);
    assert_eq!(data, b"bbbb");
    assert!(token_b > 0);
    assert!(server.release_host_token(token_b));
    assert_eq!(server.governor.snapshot(conn, None).queued_bytes_global, 0);
}

#[test]
fn capacity_wait_queue_deduplicates_and_round_robins_50k_waiters() {
    let mut queue = CapacityWaitQueue::default();
    for conn in 1..=50_000 {
        queue.enqueue(conn);
        queue.enqueue(conn);
    }

    assert_eq!(queue.len(), 50_000, "duplicates must collapse");
    assert_eq!(queue.pop_front(), Some(1));
    queue.enqueue(1);
    assert_eq!(queue.pop_front(), Some(2));
    assert_eq!(queue.pop_front(), Some(3));
    assert_eq!(queue.len(), 49_998);
    for conn in 4..=50_000 {
        assert_eq!(queue.pop_front(), Some(conn));
    }
    assert_eq!(queue.pop_front(), Some(1));
    assert_eq!(queue.pop_front(), None);
}

#[test]
fn clamp_and_charge_helpers_cover_boundary_branches() {
    assert_eq!(clamp_varint_to_u32(0), 0);
    assert_eq!(clamp_varint_to_u32(u32::MAX as u64), u32::MAX);
    assert_eq!(
        clamp_varint_to_u32(u64::from(u32::MAX) + 1),
        u32::MAX,
        "first overflow must saturate instead of wrapping"
    );
    assert_eq!(clamp_varint_to_u32(u64::MAX), u32::MAX);

    assert_eq!(clamp_wt_max_sessions(0), 1);
    assert_eq!(clamp_wt_max_sessions(WT_MAX_SESSIONS_DEFAULT), 2);
    assert_eq!(clamp_wt_max_sessions(WT_MAX_SESSIONS_HARD_CAP + 10), 256);

    assert_eq!(WtEndpoint::datagram_event_charge(&[]), 1);
    assert_eq!(WtEndpoint::datagram_event_charge(&[1, 2]), 2);
    assert_eq!(WtEndpoint::stream_event_charge(&[], true), 0);
    assert_eq!(WtEndpoint::stream_event_charge(&[], false), 1);
    assert_eq!(WtEndpoint::stream_event_charge(&[9], true), 1);
}

#[test]
fn connect_on_server_and_limit_exhaustion_fail_closed() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    assert_eq!(server.connect("localhost"), -1);
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_INTERNAL: client config unavailable")
    );

    let limits = WasmLimits {
        max_handshakes_in_flight: 1,
        max_sessions: 1,
        ..WasmLimits::default()
    };
    let mut client = WtEndpoint::new_with_limits(Side::Client, caddr, saddr, limits).unwrap();
    assert!(client.connect("localhost") >= 0);
    assert_eq!(client.connect("localhost"), -1);
    assert!(
        client
            .take_last_error()
            .unwrap_or_default()
            .contains("E_LIMIT_EXCEEDED")
    );
}

// Native answers a CONNECT over the handshake rate with 429 after the QUIC
// handshake, which a client reports as E_RATE_LIMITED. wasm refused the QUIC
// connection (CONNECTION_REFUSED), which clients read as the admission limit
// E_LIMIT_EXCEEDED.
#[test]
fn server_handshake_rate_limit_answers_the_connect_with_429() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits::default();
    let rate = WasmRateLimits {
        handshakes_per_sec: 1,
        handshakes_burst: 1,
        ..WasmRateLimits::default()
    };
    let mut server = WtEndpoint::with_options(
        Side::Server,
        saddr,
        caddr,
        EndpointOptions {
            limits: limits.clone(),
            rate_limits: rate,
            ..EndpointOptions::default()
        },
    )
    .unwrap();
    let mut client = WtEndpoint::new_with_limits(Side::Client, caddr, saddr, limits).unwrap();
    // Exhaust the handshake burst for the client's address.
    let _ = server
        .rate_limiter
        .check(Instant::now(), caddr, RateLimitDimension::Handshake);
    client.connect("localhost");
    let mut closed_detail = None;
    let mut established = false;
    for _ in 0..200 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => established = true,
                WtEvent::SessionClosed { detail, .. }
                | WtEvent::ConnectionClosed { detail, .. }
                    if closed_detail.is_none() =>
                {
                    closed_detail = Some(detail)
                }
                _ => {}
            }
        }
        if closed_detail.is_some() {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(!established);
    let detail = closed_detail.expect("the client's connect must fail");
    assert_eq!(
        detail,
        "E_RATE_LIMITED: server rejected WebTransport session request (status 429)"
    );
    assert_eq!(
        server.rate_limiter.snapshot().rate_limited_handshake_count,
        1
    );
}

// The per-peer bucket table is bounded, and buckets pinned by live
// connections cannot be evicted. A peer that arrives while every slot is
// pinned is closed at accept with E_RATE_LIMITED and leaves no connection,
// session or handshake reservation behind.
#[test]
fn server_closes_a_new_peer_when_the_rate_limit_table_is_pinned_full() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let now = Instant::now();
    let mut pinned = 0u32;
    let full = (0..1_000_000u32).any(|i| {
        let peer = SocketAddr::from((std::net::Ipv4Addr::from(0x0a00_0000 + (i << 8)), 9));
        let attached = server
            .rate_limiter
            .attach_connection(100_000 + i, peer, now)
            .is_ok();
        pinned += u32::from(attached);
        !attached
    });
    assert!(full, "the bucket table must be bounded");
    assert_eq!(pinned, 4_000, "twice the default session cap");
    while server.poll_event().is_some() {}

    client.connect("localhost");
    let mut client_established = false;
    let mut client_closed = false;
    let mut server_close_detail = None;
    for _ in 0..200 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            if let WtEvent::ConnectionClosed { detail, .. } = ev {
                server_close_detail = Some(detail);
            }
        }
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => client_established = true,
                WtEvent::ConnectionClosed { .. } => client_closed = true,
                _ => {}
            }
        }
        if client_closed {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    let detail = server_close_detail.expect("the server must report the refusal");
    assert!(detail.starts_with("E_RATE_LIMITED"), "{detail}");
    assert!(
        server
            .take_last_error()
            .is_some_and(|e| e.starts_with("E_RATE_LIMITED"))
    );
    assert!(!client_established);
    assert!(
        client_closed,
        "the client must be told, not left to time out"
    );
    assert!(server.conns.is_empty());
    assert!(server.sessions.is_empty());
    assert!(server.handle_to_id.is_empty());
    assert!(server.handshake_reservations.is_empty());
    assert!(server.session_reservations.is_empty());
}

#[test]
fn process_in_stream_rejects_when_handle_space_exhausted() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let h = ConnectionHandle(0);
    let connect = StreamId::new(Side::Client, Dir::Bi, 0);

    let mut server2 = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    server2.handle_to_id.insert(h, 2);
    server2.id_to_handle.insert(2, h);
    server2.next_stream = i32::MAX as u32 + 1;
    let _ = server2
        .rate_limiter
        .attach_connection(2, caddr, Instant::now());
    let wt2 = StreamId::new(Side::Client, Dir::Uni, 1);
    let mut sess2 = Session {
        primary: Primary::live_accepted(connect),
        ..Session::default()
    };
    sess2.in_streams.insert(
        wt2,
        InStream {
            kind: None,
            is_bidi: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    server2.sessions.insert(h, sess2);
    let mut bytes2 = Vec::new();
    crate::varint::encode(h3::stream_type::WT_UNI, &mut bytes2);
    crate::varint::encode(u64::from(connect), &mut bytes2);
    bytes2.extend_from_slice(b"y");
    server2.process_in_stream(h, wt2, &bytes2, false, Instant::now());
    assert_eq!(
        server2.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: stream handle space exhausted")
    );
    assert!(server2.stream_index.is_empty());
    assert!(server2.stream_reservations.is_empty());
    assert!(!server2.sessions[&h].in_streams.contains_key(&wt2));
}

#[test]
fn admit_new_connection_covers_handshake_and_session_limits() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server2 = WtEndpoint::new_with_limits(
        Side::Server,
        saddr,
        caddr,
        WasmLimits {
            max_handshakes_in_flight: 1,
            max_sessions: 1,
            ..WasmLimits::default()
        },
    )
    .unwrap();
    let hold = server2.admit_new_connection().expect("client-style admit");
    assert!(match server2.admit_new_connection() {
        Err(err) => err.contains("maxHandshakesInFlight"),
        Ok(_) => false,
    });
    drop(hold);

    let mut server3 = WtEndpoint::new_with_limits(
        Side::Server,
        saddr,
        caddr,
        WasmLimits {
            max_handshakes_in_flight: 2,
            max_sessions: 1,
            ..WasmLimits::default()
        },
    )
    .unwrap();
    let hold_session = server3.governor.reserve_session(9).unwrap();
    assert!(match server3.admit_new_connection() {
        Err(err) => err.contains("maxSessions"),
        Ok(_) => false,
    });
    drop(hold_session);
}

#[test]
fn process_in_stream_rate_limits_server_stream_opens() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let now = Instant::now();
    let mut server = WtEndpoint::with_options(
        Side::Server,
        saddr,
        caddr,
        EndpointOptions {
            rate_limits: WasmRateLimits {
                stream_opens_per_sec: 1,
                stream_opens_burst: 1,
                ..WasmRateLimits::default()
            },
            ..EndpointOptions::default()
        },
    )
    .unwrap();
    let h = ConnectionHandle(0);
    let connect = StreamId::new(Side::Client, Dir::Bi, 0);
    let wt = StreamId::new(Side::Client, Dir::Uni, 0);
    server.handle_to_id.insert(h, 1);
    server.id_to_handle.insert(1, h);
    server
        .rate_limiter
        .attach_connection(1, caddr, now)
        .unwrap();
    // Exhaust stream-open burst.
    server
        .rate_limiter
        .check_connection(now, 1, RateLimitDimension::StreamOpen)
        .unwrap();
    let mut sess = Session {
        primary: Primary::live_accepted(connect),
        ..Session::default()
    };
    sess.in_streams.insert(
        wt,
        InStream {
            kind: None,
            is_bidi: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    server.sessions.insert(h, sess);
    let mut bytes = Vec::new();
    crate::varint::encode(h3::stream_type::WT_UNI, &mut bytes);
    crate::varint::encode(u64::from(connect), &mut bytes);
    bytes.extend_from_slice(b"z");
    server.process_in_stream(h, wt, &bytes, false, now);
    assert!(
        server
            .take_last_error()
            .unwrap_or_default()
            .contains("E_RATE_LIMITED")
    );
}

#[test]
fn poll_event_encoded_closes_registered_connection_on_token_exhaustion() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new_with_limits(
        Side::Server,
        saddr,
        caddr,
        WasmLimits {
            max_queued_bytes_global: 4,
            max_queued_bytes_per_session: 4,
            max_queued_bytes_per_stream: 4,
            ..WasmLimits::default()
        },
    )
    .unwrap();
    let h = ConnectionHandle(0);
    endpoint.handle_to_id.insert(h, 7);
    endpoint.id_to_handle.insert(7, h);
    endpoint.sessions.insert(h, Session::default());
    endpoint.governor.set_host_token_ceiling_for_test(1);
    endpoint.push_event(WtEvent::Datagram {
        conn: 7,
        session_id: 0,
        data: vec![1],
    });
    endpoint.push_event(WtEvent::Datagram {
        conn: 7,
        session_id: 0,
        data: vec![2],
    });
    assert_eq!(endpoint.poll_event_encoded().unwrap(), [3, 7, 0, 1, 1, 1]);
    let encoded = endpoint
        .poll_event_encoded()
        .expect("closed via close_conn");
    assert_eq!(&encoded[..2], &[4, 7]);
    assert!(
        !endpoint.id_to_handle.contains_key(&7),
        "registered conn must be torn down via close_conn path"
    );
}

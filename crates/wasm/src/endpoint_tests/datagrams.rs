use super::*;

#[test]
fn datagram_size_accepts_exact_limit_and_rejects_limit_plus_one_stably() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let server_limits = WasmLimits {
        max_datagram_size: 4,
        ..WasmLimits::default()
    };
    let client_limits = server_limits.clone();
    let mut server =
        WtEndpoint::new_with_limits(Side::Server, saddr, caddr, server_limits).unwrap();
    let mut client =
        WtEndpoint::new_with_limits(Side::Client, caddr, saddr, client_limits).unwrap();
    let conn = client.connect("localhost") as u32;
    let mut established = false;

    for _ in 0..400 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(event) = client.poll_event() {
            if matches!(event, WtEvent::SessionEstablished { .. }) {
                established = true;
            }
        }
        while server.poll_event().is_some() {}
        if established {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }

    assert!(
        established,
        "session establishes before boundary assertions"
    );
    assert!(
        client.send_datagram(conn, 0, b"1234"),
        "exact limit succeeds"
    );
    assert!(!client.send_datagram(conn, 0, b"12345"), "limit+1 fails");
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: maxDatagramSize exceeded")
    );
}

#[test]
fn datagram_size_respects_negotiated_transport_capacity_stably() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits {
        max_datagram_size: 100_000,
        ..WasmLimits::default()
    };
    let mut server =
        WtEndpoint::new_with_limits(Side::Server, saddr, caddr, limits.clone()).unwrap();
    let mut client = WtEndpoint::new_with_limits(Side::Client, caddr, saddr, limits).unwrap();
    let conn = client.connect("localhost") as u32;
    let mut established = false;

    for _ in 0..400 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(event) = client.poll_event() {
            if matches!(event, WtEvent::SessionEstablished { .. }) {
                established = true;
            }
        }
        while server.poll_event().is_some() {}
        if established {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }

    assert!(established, "session establishes before size assertions");
    let effective = client
        .max_datagram_size(conn, 0)
        .expect("established connection supports datagrams");
    let h = client.id_to_handle[&conn];
    let transport = client
        .conns
        .get_mut(&h)
        .unwrap()
        .datagrams()
        .max_size()
        .unwrap();
    // CONNECT stream zero has a one-byte quarter stream ID.
    assert_eq!(
        effective + 1,
        transport,
        "advertised payload must use all QUIC capacity except the quarter ID"
    );
    assert!(effective > 0);
    assert!(effective < 64 * 1024);
    assert!(client.send_datagram(conn, 0, &vec![0; effective]));
    assert!(!client.send_datagram(conn, 0, &vec![0; effective + 1]));
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: maxDatagramSize exceeded")
    );
}

#[test]
fn wt_session_and_datagram_echo() {
    let (mut server, mut client, cid) = endpoints();
    let mut server_est = false;
    let mut client_est = false;
    let mut echoed = false;

    for _ in 0..400 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => server_est = true,
                WtEvent::Datagram { conn, data, .. } => {
                    server.send_datagram(conn, 0, &data);
                }
                _ => {}
            }
        }
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => client_est = true,
                WtEvent::Datagram { data, .. } => {
                    assert_eq!(data, b"ping");
                    echoed = true;
                }
                _ => {}
            }
        }
        if server_est && client_est && !echoed {
            client.send_datagram(cid, 0, b"ping");
        }
        if echoed {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(server_est && client_est && echoed);
}

/// Two clients at distinct source addresses share one server endpoint. Each
/// must complete its own handshake + WT session, get ITS OWN datagram echoed
/// back, and never observe the other client's payload (routing isolation).
#[test]
fn multi_client_datagram_isolation() {
    let saddr: SocketAddr = "127.0.0.1:443".parse().unwrap();
    let a_addr: SocketAddr = "127.0.0.1:1001".parse().unwrap();
    let b_addr: SocketAddr = "127.0.0.1:1002".parse().unwrap();

    let mut server = WtEndpoint::new(Side::Server, saddr, a_addr).unwrap();
    let mut client_a = WtEndpoint::new(Side::Client, a_addr, saddr).unwrap();
    let mut client_b = WtEndpoint::new(Side::Client, b_addr, saddr).unwrap();
    let cid_a = client_a.connect("localhost") as u32;
    let cid_b = client_b.connect("localhost") as u32;

    // Drain one endpoint (located at `from_addr`) into `(from_addr, dest, pkt)`
    // records so the switch below can route by destination without overlapping
    // mutable borrows of the endpoints.
    fn drain(from: &mut WtEndpoint, _from_addr: SocketAddr) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut pkts = Vec::new();
        from.poll_transmits(Instant::now(), &mut pkts);
        pkts.into_iter().map(|(p, dest)| (dest, p)).collect()
    }

    let mut a_est = false;
    let mut b_est = false;
    let mut a_got: Vec<Vec<u8>> = Vec::new();
    let mut b_got: Vec<Vec<u8>> = Vec::new();
    let mut a_sent = false;
    let mut b_sent = false;
    // Keep pumping a while after both echoes arrive to catch LATE cross-talk.
    let mut linger = 0u32;

    for _ in 0..1200 {
        // Collect everything emitted this tick, then deliver by destination.
        let mut wire: Vec<(SocketAddr, SocketAddr, Vec<u8>)> = Vec::new();
        for (dest, p) in drain(&mut client_a, a_addr) {
            wire.push((a_addr, dest, p));
        }
        for (dest, p) in drain(&mut client_b, b_addr) {
            wire.push((b_addr, dest, p));
        }
        for (dest, p) in drain(&mut server, saddr) {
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

        // Server echoes each datagram back to the connection it arrived on.
        while let Some(ev) = server.poll_event() {
            if let WtEvent::Datagram { conn, data, .. } = ev {
                server.send_datagram(conn, 0, &data);
            }
        }
        while let Some(ev) = client_a.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => a_est = true,
                WtEvent::Datagram { data, .. } => {
                    // Isolation must hold on EVERY delivery, not just the last.
                    assert_ne!(
                        data.as_slice(),
                        &b"bravo-payload"[..],
                        "client A must never see client B's payload"
                    );
                    a_got.push(data);
                }
                _ => {}
            }
        }
        while let Some(ev) = client_b.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => b_est = true,
                WtEvent::Datagram { data, .. } => {
                    assert_ne!(
                        data.as_slice(),
                        &b"alpha-payload"[..],
                        "client B must never see client A's payload"
                    );
                    b_got.push(data);
                }
                _ => {}
            }
        }

        if a_est && !a_sent {
            client_a.send_datagram(cid_a, 0, b"alpha-payload");
            a_sent = true;
        }
        if b_est && !b_sent {
            client_b.send_datagram(cid_b, 0, b"bravo-payload");
            b_sent = true;
        }

        if !a_got.is_empty() && !b_got.is_empty() {
            linger += 1;
            if linger > 40 {
                break;
            }
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client_a.handle_timeout(now);
            client_b.handle_timeout(now);
        }
    }

    assert!(a_est, "client A session should establish");
    assert!(b_est, "client B session should establish");
    // Each client got exactly its own payload echoed — nothing else, ever.
    assert_eq!(
        a_got,
        vec![b"alpha-payload".to_vec()],
        "client A gets exactly its own payload echoed"
    );
    assert_eq!(
        b_got,
        vec![b"bravo-payload".to_vec()],
        "client B gets exactly its own payload echoed"
    );
}

/// Datagram quarter-session-ids demux to the matching CONNECT session;
/// unknown qsids do not resolve (isolation).
#[test]
fn datagram_session_id_demux_isolates_sessions() {
    use quinn_proto::{Dir, Side};
    let (mut server, h, first) = server_with_request(h3::encode_connect_request("localhost", "/a"));
    server.set_wt_max_sessions(2);
    let second = StreamId::new(Side::Client, Dir::Bi, 4);
    server.sessions.get_mut(&h).unwrap().in_streams.insert(
        second,
        InStream {
            kind: Some(h3::frame::HEADERS),
            is_bidi: true,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: h3::encode_connect_request("localhost", "/b").into(),
        },
    );
    server.parse_server_connect(h, first);
    server.parse_server_connect(h, second);

    let s = server.sessions.get(&h).unwrap();
    let qsid_a = u64::from(first) / 4;
    let qsid_b = u64::from(second) / 4;
    assert_ne!(qsid_a, qsid_b, "distinct CONNECT streams => distinct qsids");
    assert_eq!(s.session_for_qsid(qsid_a), Some(first));
    assert_eq!(s.session_for_qsid(qsid_b), Some(second));
    assert_eq!(s.session_for_qsid(qsid_a.max(qsid_b) + 1), None);

    // Framed payloads for each session must unwrap to the matching qsid.
    let framed_a = h3::wrap_datagram(u64::from(first), b"alpha");
    let framed_b = h3::wrap_datagram(u64::from(second), b"beta");
    let (qa, pa) = h3::unwrap_datagram(&framed_a).expect("a");
    let (qb, pb) = h3::unwrap_datagram(&framed_b).expect("b");
    assert_eq!(qa, qsid_a);
    assert_eq!(pa, b"alpha");
    assert_eq!(qb, qsid_b);
    assert_eq!(pb, b"beta");
    assert_eq!(s.session_for_qsid(qa), Some(first));
    assert_eq!(s.session_for_qsid(qb), Some(second));
}

#[test]
fn send_datagram_error_paths_are_stable() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new_with_limits(
        Side::Server,
        saddr,
        caddr,
        WasmLimits {
            max_datagram_size: 4,
            ..WasmLimits::default()
        },
    )
    .unwrap();
    assert!(!endpoint.send_datagram(1, 0, &[0; 8]));
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: maxDatagramSize exceeded")
    );
    assert!(!endpoint.send_datagram(99, 0, b"hi"));
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: unknown connection")
    );

    let h = ConnectionHandle(0);
    endpoint.handle_to_id.insert(h, 5);
    endpoint.id_to_handle.insert(5, h);
    endpoint.sessions.insert(h, Session::default());
    assert!(!endpoint.send_datagram(5, 0, b"hi"));
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: session not established")
    );
}

#[test]
fn drain_datagrams_skips_unknown_session_and_respects_capacity() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    // No handle mapping → early return.
    endpoint.drain_datagrams(h, Instant::now());
    assert_eq!(endpoint.capacity_waiters.len(), 0);

    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let connect = StreamId::new(Side::Client, Dir::Bi, 0);
    endpoint.sessions.insert(
        h,
        Session {
            primary: Primary::live_accepted(connect),
            ..Session::default()
        },
    );
    // No live quinn conn → returns after lookup.
    endpoint.drain_datagrams(h, Instant::now());
    assert_eq!(endpoint.capacity_waiters.len(), 0);

    // Fill event queue so capacity gate trips.
    endpoint.events =
        std::iter::repeat_n(WtEvent::Connected { conn: 1 }, MAX_PENDING_EVENTS).collect();
    endpoint.event_reservations = std::iter::repeat_with(|| None)
        .take(MAX_PENDING_EVENTS)
        .collect();
    endpoint.drain_datagrams(h, Instant::now());
    assert_eq!(endpoint.capacity_waiters.len(), 1);
    assert_eq!(endpoint.capacity_waiters.pop_front(), Some(1));
}

#[test]
fn send_datagram_connection_missing_arm() {
    let (mut client, _h, conn_id) = client_with_established_peer(1);
    assert!(!client.send_datagram(conn_id, 0, b"x"));
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: connection missing")
    );
}

// Native's server send reserves its payload against the session and global
// queued-byte budgets before handing it to quinn; one that does not fit parks
// until capacity frees. The engine reports that case apart from every other
// refusal so the host can wait (server) or fail fast (client) the same way.
#[test]
fn send_datagram_reports_would_block_while_the_session_byte_budget_is_full() {
    let (_server, mut client, cid) = establish_pair(1);
    let per_session = client.governor.limits().max_queued_bytes_per_session;
    let held = client
        .governor
        .reserve_event_bytes(cid, 0, None, per_session - 10)
        .unwrap();
    assert!(client.send_datagram(cid, 0, &[0u8; 10]));
    assert!(!client.send_datagram(cid, 0, &[0u8; 11]));
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_WOULD_BLOCK: datagram byte budget full")
    );
    // A send reserves nothing that outlives it: the budget is unchanged.
    assert_eq!(
        client.governor.session_queued_bytes(cid, 0),
        per_session - 10
    );
    drop(held);
    assert!(client.send_datagram(cid, 0, &[0u8; 11]));
}

#[test]
fn send_datagram_reports_would_block_while_the_global_byte_budget_is_full() {
    let (_server, mut client, cid) = establish_pair_with(1, |_, client| {
        client.governor = Governor::new(WasmLimits {
            max_queued_bytes_global: 100,
            max_queued_bytes_per_session: 100,
            max_queued_bytes_per_stream: 100,
            ..WasmLimits::default()
        })
        .unwrap();
    });
    let held = client
        .governor
        .reserve_event_bytes(cid + 1, 0, None, 95)
        .unwrap();
    assert!(client.send_datagram(cid, 0, &[0u8; 5]));
    assert!(!client.send_datagram(cid, 0, &[0u8; 6]));
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_WOULD_BLOCK: datagram byte budget full")
    );
    drop(held);
    assert!(client.send_datagram(cid, 0, &[0u8; 6]));
}

#[test]
fn send_datagram_toolarge_arm() {
    let (_server, mut client, cid) = establish_pair(2);
    let h = *client.id_to_handle.get(&cid).unwrap();
    let transport = client
        .conns
        .get_mut(&h)
        .unwrap()
        .datagrams()
        .max_size()
        .expect("transport datagram size");
    // Skip pre-check so framed size can exceed quinn's DATAGRAM cap.
    assert!(!client.send_datagram_unchecked_size(cid, 0, &vec![0u8; transport]));
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: maxDatagramSize exceeded")
    );
}

#[test]
fn server_datagram_ingress_checks_rate_before_event_budget() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits {
        max_queued_bytes_global: 8,
        max_queued_bytes_per_session: 8,
        max_queued_bytes_per_stream: 8,
        max_datagram_size: 64,
        ..WasmLimits::default()
    };
    let rate = WasmRateLimits {
        datagrams_ingress_per_sec: 1,
        datagrams_ingress_burst: 1,
        ..WasmRateLimits::default()
    };
    let mut server = WtEndpoint::with_options(
        Side::Server,
        saddr,
        caddr,
        EndpointOptions {
            limits,
            rate_limits: rate,
            ..EndpointOptions::default()
        },
    )
    .unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let cid = client.connect("localhost") as u32;
    let mut established = false;
    for _ in 0..600 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                established = true;
            }
        }
        while server.poll_event().is_some() {}
        if established {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(established);
    let now = Instant::now();
    let server_conn = *server.id_to_handle.keys().next().expect("server conn");
    server
        .rate_limiter
        .check_connection(now, server_conn, RateLimitDimension::DatagramIngress)
        .expect("consume the single token");
    assert!(client.send_datagram(cid, 0, b"rate-me-too"));
    let mut closed = false;
    for _ in 0..80 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            closed |= matches!(ev, WtEvent::ConnectionClosed { .. });
        }
        while let Some(ev) = client.poll_event() {
            closed |= matches!(ev, WtEvent::ConnectionClosed { .. });
        }
    }
    let err = server.take_last_error().unwrap_or_default();
    assert_eq!(err, "E_RATE_LIMITED: datagramsIngress rate limit reached");
    assert_eq!(
        server
            .rate_limiter
            .snapshot()
            .rate_limited_datagram_ingress_count,
        1
    );
    let stats: serde_json::Value =
        serde_json::from_str(&server.connection_stats_json(server_conn, 0)).expect("stats json");
    assert_eq!(stats["datagrams"]["droppedIncoming"], 1);
    // Was: the budget arm closed the connection. M2: drop, keep the connection.
    assert!(
        !closed,
        "an over-limit datagram must not close the connection"
    );
    assert_eq!(server.conns.len(), 1);
}

// Native drops a datagram over the per-IP ingress rate and counts it; the
// session lives on. wasm used to close the whole connection instead.
#[test]
fn server_datagram_ingress_rate_limit_drops_and_keeps_the_connection() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let rate = WasmRateLimits {
        datagrams_ingress_per_sec: 1,
        datagrams_ingress_burst: 1,
        ..WasmRateLimits::default()
    };
    let mut server = WtEndpoint::with_options(
        Side::Server,
        saddr,
        caddr,
        EndpointOptions {
            rate_limits: rate,
            ..EndpointOptions::default()
        },
    )
    .unwrap();
    let mut client =
        WtEndpoint::new_with_limits(Side::Client, caddr, saddr, WasmLimits::default()).unwrap();
    let cid = client.connect("localhost") as u32;
    let mut established = false;
    for _ in 0..600 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                established = true;
            }
        }
        while server.poll_event().is_some() {}
        if established {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(established);

    let pump = |client: &mut WtEndpoint, server: &mut WtEndpoint| {
        let mut datagrams = Vec::new();
        let mut client_closed = false;
        for _ in 0..80 {
            let _ = relay_client_to_server(client, server);
            let _ = relay_server_to_client(server, client);
            while let Some(ev) = server.poll_event() {
                if let WtEvent::Datagram { data, .. } = ev {
                    datagrams.push(data);
                }
            }
            while let Some(ev) = client.poll_event() {
                if matches!(ev, WtEvent::ConnectionClosed { .. }) {
                    client_closed = true;
                }
            }
        }
        (datagrams, client_closed)
    };

    // The burst admits one datagram; the next is over the rate.
    assert!(client.send_datagram(cid, 0, b"first"));
    assert!(client.send_datagram(cid, 0, b"over-rate"));
    let (datagrams, client_closed) = pump(&mut client, &mut server);
    assert_eq!(datagrams, vec![b"first".to_vec()]);
    assert!(
        !client_closed,
        "a rate-limited datagram must not close the connection"
    );
    assert_eq!(server.conns.len(), 1);
    assert_eq!(
        server
            .rate_limiter
            .snapshot()
            .rate_limited_datagram_ingress_count,
        1
    );
    assert!(server
        .take_last_error()
        .is_some_and(|err| err == "E_RATE_LIMITED: datagramsIngress rate limit reached"));

    // Once the bucket refills the same connection delivers again.
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    assert!(client.send_datagram(cid, 0, b"after-refill"));
    let (datagrams, client_closed) = pump(&mut client, &mut server);
    assert_eq!(datagrams, vec![b"after-refill".to_vec()]);
    assert!(!client_closed);
}

// M2: a datagram that does not fit the byte budget is dropped and counted; the
// connection and every session on it survive, and delivery resumes once the
// application releases budget.
#[test]
fn inbound_datagram_over_byte_budget_is_dropped_and_the_connection_survives() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits {
        max_queued_bytes_global: 1500,
        max_queued_bytes_per_session: 1500,
        max_queued_bytes_per_stream: 1500,
        max_datagram_size: 1200,
        ..WasmLimits::default()
    };
    let mut server =
        WtEndpoint::new_with_limits(Side::Server, saddr, caddr, limits.clone()).unwrap();
    let mut client = WtEndpoint::new_with_limits(Side::Client, caddr, saddr, limits).unwrap();
    server.set_wt_max_sessions(2);
    client.set_wt_max_sessions(2);
    let cid = client.connect("localhost") as u32;
    let mut client_est = Vec::new();
    let mut secondary: Option<i64> = None;
    let mut client_closed = false;
    let mut server_events: Vec<WtEvent> = Vec::new();
    for _ in 0..800 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::SessionEstablished { conn, session_id } => {
                    assert_eq!(conn, cid);
                    client_est.push(session_id);
                }
                WtEvent::ConnectionClosed { .. } => client_closed = true,
                _ => {}
            }
        }
        while let Some(ev) = server.poll_event() {
            server_events.push(ev);
        }
        if client_est == [0] && secondary.is_none() {
            let sid = client.open_wt_session(cid);
            assert!(sid > 0, "secondary session: {:?}", client.take_last_error());
            secondary = Some(sid);
        }
        if client_est.len() >= 2 {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    let secondary = secondary.expect("secondary session") as u64;
    assert_eq!(client_est, [0, secondary]);
    server_events.clear();

    let one = vec![1u8; 1000];
    let two = vec![2u8; 1000];
    assert!(client.send_datagram(cid, 0, &one));
    assert!(client.send_datagram(cid, 0, &two));
    for _ in 0..80 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            client_closed |= matches!(ev, WtEvent::ConnectionClosed { .. });
        }
    }
    // The application has not polled yet: exactly one fit, one was dropped.
    let queued: Vec<&WtEvent> = server
        .events
        .iter()
        .filter(|e| matches!(e, WtEvent::Datagram { .. }))
        .collect();
    assert_eq!(
        queued.len(),
        1,
        "exactly one datagram fits the 1500 B budget"
    );
    assert!(
        !server
            .events
            .iter()
            .any(|e| matches!(e, WtEvent::ConnectionClosed { .. })),
        "overflow must not close the connection"
    );
    assert!(!client_closed, "peer must not see a connection close");
    assert_eq!(server.conns.len(), 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&server.governor_snapshot_json()).unwrap()
            ["datagramsDroppedCount"],
        1
    );
    // getStats() reports the drop on the session it was for, and only there.
    let server_conn = *server.handle_to_id.values().next().expect("server conn");
    let dropped = |server: &WtEndpoint, session_id: u64| {
        let stats: serde_json::Value =
            serde_json::from_str(&server.connection_stats_json(server_conn, session_id))
                .expect("stats json");
        stats["datagrams"].clone()
    };
    assert_eq!(
        dropped(&server, 0),
        serde_json::json!({ "droppedIncoming": 1 })
    );
    assert_eq!(
        dropped(&server, secondary),
        serde_json::json!({ "droppedIncoming": 0 })
    );

    // The app releases the first datagram; a later one on the primary session
    // and one on the sibling session both arrive.
    while let Some(ev) = server.poll_event() {
        server_events.push(ev);
    }
    let first: Vec<&WtEvent> = server_events
        .iter()
        .filter(|e| matches!(e, WtEvent::Datagram { .. }))
        .collect();
    assert!(
        matches!(first.as_slice(), [WtEvent::Datagram { session_id: 0, data, .. }] if data == &one)
    );
    server_events.clear();
    assert!(client.send_datagram(cid, 0, b"later-primary"));
    assert!(client.send_datagram(cid, secondary, b"later-sibling"));
    for _ in 0..80 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            server_events.push(ev);
        }
        while let Some(ev) = client.poll_event() {
            client_closed |= matches!(ev, WtEvent::ConnectionClosed { .. });
        }
    }
    let mut got: Vec<(u64, Vec<u8>)> = server_events
        .iter()
        .filter_map(|e| match e {
            WtEvent::Datagram {
                session_id, data, ..
            } => Some((*session_id, data.clone())),
            _ => None,
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            (0, b"later-primary".to_vec()),
            (secondary, b"later-sibling".to_vec())
        ]
    );
    assert!(!client_closed);
    assert_eq!(server.conns.len(), 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&server.governor_snapshot_json()).unwrap()
            ["datagramsDroppedCount"],
        1
    );
}

#[test]
fn unattributed_datagram_does_not_drive_any_connection() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, "127.0.0.1:1".parse().unwrap()).unwrap();
    server.set_wt_max_sessions(2);
    let mut clients = Vec::new();
    for i in 0..50 {
        let addr: SocketAddr = format!("10.1.0.{}:5000", i + 1).parse().unwrap();
        clients.push((addr, establish_client_at(&mut server, addr, saddr)));
    }
    assert_eq!(server.conns.len(), 50);
    let drives = |s: &WtEndpoint| s.drive_counts.values().sum::<u64>();
    let before = drives(&server);

    let junk_src: SocketAddr = "203.0.113.9:9".parse().unwrap();
    // Short header with an unknown CID (stateless reset path), a long-header
    // garbage packet, and a tiny datagram.
    for junk in [&[0x40u8; 30][..], &[0xc0u8; 40][..], &[0x01u8][..]] {
        server.recv(Instant::now(), junk_src, junk);
    }
    assert_eq!(
        drives(&server),
        before,
        "unattributable datagrams must not drive any connection"
    );

    // A valid packet for one connection still drives exactly that connection.
    let (addr, (client, cconn, sid)) = &mut clients[7];
    let addr = *addr;
    assert!(client.send_datagram(*cconn, *sid, b"ping"));
    let snapshot = server.drive_counts.clone();
    assert!(relay_step_addr(client, &mut server, addr));
    let changed: Vec<_> = server
        .drive_counts
        .iter()
        .filter(|(h, n)| snapshot.get(h) != Some(n))
        .collect();
    assert_eq!(changed.len(), 1, "exactly the owning connection is driven");

    assert_eq!(server.conns[changed[0].0].remote_address(), addr);
    // A new legitimate handshake still completes after junk.
    let late: SocketAddr = "10.1.9.9:5000".parse().unwrap();
    let _late = establish_client_at(&mut server, late, saddr);
    assert_eq!(server.conns.len(), 51);
}

// An Initial-sized packet for a version the server does not speak is answered
// statelessly with Version Negotiation to its source (RFC 9000 §6), and
// creates no connection, event or error.
#[test]
fn unsupported_version_gets_a_version_negotiation_reply_and_no_connection() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, "127.0.0.1:1".parse().unwrap()).unwrap();
    let src: SocketAddr = "203.0.113.7:4242".parse().unwrap();
    let dcid = [0xd1u8; 8];
    let scid = [0x5cu8; 5];
    let mut packet = vec![0xc0];
    // 0x?a?a?a?a versions are reserved to force Version Negotiation.
    packet.extend_from_slice(&0x0a0a_0a0au32.to_be_bytes());
    packet.push(dcid.len() as u8);
    packet.extend_from_slice(&dcid);
    packet.push(scid.len() as u8);
    packet.extend_from_slice(&scid);
    packet.resize(1200, 0);

    server.recv(Instant::now(), src, &packet);

    let mut out = Vec::new();
    server.poll_transmits(Instant::now(), &mut out);
    assert_eq!(out.len(), 1, "exactly one stateless reply");
    let (reply, dest) = &out[0];
    assert_eq!(*dest, src, "the reply goes back to the sender");
    assert_eq!(reply[0] & 0x80, 0x80, "long header");
    assert_eq!(
        reply[1..5],
        [0, 0, 0, 0],
        "version 0 marks Version Negotiation"
    );
    // The reply swaps the connection ids: our source id is its destination.
    assert_eq!(
        reply[5] as usize,
        scid.len(),
        "reply destination length must use incoming source ID"
    );
    assert_eq!(reply[6..11], scid);
    assert_eq!(
        reply[11] as usize,
        dcid.len(),
        "reply source length must use incoming destination ID"
    );
    assert_eq!(reply[12..20], dcid);
    let versions = &reply[20..];
    assert_eq!(versions.len() % 4, 0);
    assert!(versions.as_chunks::<4>().0.contains(&1u32.to_be_bytes()));
    assert!(server.conns.is_empty());
    assert!(server.id_to_handle.is_empty());
    assert!(server.handle_to_id.is_empty());
    assert!(server.poll_event().is_none());
    assert!(server.take_last_error().is_none());
}

// Native drops an inbound datagram larger than the server's maxDatagramSize
// and counts it in datagramsDropped and datagramsDroppedTooLarge; the session
// lives on. wasm used to deliver it.
#[test]
fn server_drops_and_counts_an_inbound_datagram_over_max_datagram_size() {
    let server_limits = WasmLimits {
        max_datagram_size: 500,
        ..WasmLimits::default()
    };
    let (mut server, mut client, cid) =
        establish_pair_with_limits(server_limits, WasmLimits::default(), 1);
    for (size, marker) in [(500usize, 7), (501, 8), (900, 9)] {
        assert!(client.send_datagram(cid, 0, &vec![marker; size]));
    }
    let mut delivered = Vec::new();
    let mut client_closed = false;
    for _ in 0..80 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            if let WtEvent::Datagram { data, .. } = ev {
                delivered.push(data);
            }
        }
        while let Some(ev) = client.poll_event() {
            client_closed |= matches!(ev, WtEvent::ConnectionClosed { .. });
        }
    }
    assert_eq!(
        delivered,
        vec![vec![7; 500]],
        "only the exact-limit datagram survives intact"
    );
    assert!(
        !client_closed,
        "an oversize datagram must not close the connection"
    );
    let snapshot: serde_json::Value =
        serde_json::from_str(&server.governor_snapshot_json()).expect("snapshot json");
    assert_eq!(snapshot["datagramsDroppedCount"], 2, "{snapshot}");
    assert_eq!(snapshot["datagramsDroppedTooLargeCount"], 2, "{snapshot}");
    let server_conn = *server.handle_to_id.values().next().expect("server conn");
    let stats: serde_json::Value =
        serde_json::from_str(&server.connection_stats_json(server_conn, 0)).expect("stats json");
    assert_eq!(stats["datagrams"]["droppedIncoming"], 2, "{stats}");
}

// Datagrams still in quinn's receive buffer when the connection's last session
// ends are for that session and will never be delivered: dropped uncounted, as
// native drops them with the connection. A wasm server counted them in
// datagramsDropped until 1.0.0.
#[test]
fn datagrams_left_in_the_transport_at_session_end_are_not_counted() {
    let server_limits = WasmLimits {
        max_queued_bytes_per_session: 4096,
        max_queued_bytes_per_stream: 4096,
        max_datagram_size: 1000,
        ..WasmLimits::default()
    };
    let (mut server, mut client, cid) =
        establish_pair_with_limits(server_limits, WasmLimits::default(), 1);
    let sid = server_primary_session(&server);
    for _ in 0..10 {
        assert!(client.send_datagram(cid, sid, &[7u8; 900]));
    }
    // The host never reads: the queued events keep the session budget full.
    for _ in 0..40 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while client.poll_event().is_some() {}
    }
    let queued = server
        .events
        .iter()
        .filter(|ev| matches!(ev, WtEvent::Datagram { .. }))
        .count();
    assert_eq!(queued, 4, "four 900-byte events fit before parking");
    let sconn = *server.handle_to_id.values().next().expect("server conn");
    let handle = server.id_to_handle[&sconn];
    let before = server.conns[&handle].stats();
    assert_eq!(
        before.frame_rx.datagram, 10,
        "all ten datagrams reached QUIC"
    );
    assert_eq!(before.datagrams_dropped, 0);
    assert!(server.close_wt_session(sconn, sid, 0, b"bye"));
    assert!(
        server
            .conns
            .get_mut(&handle)
            .unwrap()
            .datagrams()
            .recv()
            .is_none(),
        "last-session close must discard the queued QUIC tail immediately"
    );
    let mut delivered = 0;
    let mut closed = 0;
    for _ in 0..40 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(event) = server.poll_event() {
            match event {
                WtEvent::Datagram { .. } => delivered += 1,
                WtEvent::SessionClosed {
                    conn, session_id, ..
                } if conn == sconn && session_id == sid => closed += 1,
                _ => {}
            }
        }
        while client.poll_event().is_some() {}
    }
    assert_eq!(closed, 1, "one local session close");
    assert_eq!(delivered, 4, "buffered tail must not reach the application");
    let snapshot: serde_json::Value =
        serde_json::from_str(&server.governor_snapshot_json()).expect("snapshot json");
    assert_eq!(snapshot["datagramsDroppedCount"], 0, "{snapshot}");
}

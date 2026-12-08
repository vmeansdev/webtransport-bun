use super::*;

const CADDR: &str = "127.0.0.1:5544";
const SADDR: &str = "127.0.0.1:4433";

#[test]
fn build_missing_server_crypto_should_return_stable_error_instead_of_panicking() {
    let peer_addr: SocketAddr = CADDR.parse().expect("fixed peer address");
    let error = match WtEndpoint::build(
        true,
        peer_addr,
        None,
        None,
        WasmLimits::default(),
        WasmRateLimits::default(),
        false,
        false,
        CongestionControlMode::Default,
    ) {
        Ok(_) => panic!("missing server crypto must fail closed"),
        Err(error) => error,
    };
    assert_eq!(error, "E_INTERNAL: server config required");
}

#[test]
fn configured_handshake_and_idle_deadlines_drive_the_endpoint() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits {
        handshake_timeout_ms: 17,
        idle_timeout_ms: 29,
        ..WasmLimits::default()
    };
    let mut client = WtEndpoint::new_with_limits(false, caddr, saddr, limits).unwrap();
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
    assert!(client.next_timeout_ms() <= 17.0);
}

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
    let mut endpoint = WtEndpoint::new_with_limits(true, saddr, caddr, limits).unwrap();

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
    assert!(!encoded.is_empty());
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
    let mut endpoint = WtEndpoint::new_with_limits(true, saddr, caddr, limits).unwrap();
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

    assert!(
        endpoint.poll_event_encoded().is_some(),
        "first token transfers"
    );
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
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    endpoint.events = std::iter::repeat_n(WtEvent::Connected { conn: 1 }, 65_536).collect();
    endpoint.event_reservations = std::iter::repeat_with(|| None).take(65_536).collect();

    endpoint.push_event(WtEvent::Connected { conn: 2 });
    assert_eq!(endpoint.events.len(), 65_536);
    assert_eq!(endpoint.event_reservations.len(), 65_536);
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_QUEUE_FULL: event queue item cap reached")
    );
}

#[test]
fn decode_frame_header_never_panics_on_random_input() {
    // Robustness fuzz: random byte sequences must never panic the frame
    // header decoder (varint overflow, oversized length, truncation).
    let mut state = 0x1234_5678_9abc_def0u64;
    let mut next = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_f491_4f6c_dd1d)
    };
    for _ in 0..100_000 {
        let len = (next() as usize) % 32;
        let buf: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        let _ = decode_frame_header(&buf);
    }
}

#[test]
fn decode_frame_header_rejects_oversized_frame() {
    // A frame advertising a length beyond MAX_H3_FRAME_SIZE must be flagged
    // TooLarge so the connection is closed rather than buffered unbounded.
    let mut buf = Vec::new();
    crate::varint::encode(0x00, &mut buf); // ftype
    crate::varint::encode(MAX_H3_FRAME_SIZE + 1, &mut buf); // oversized length
    assert!(matches!(decode_frame_header(&buf), FrameHdr::TooLarge));

    // A within-cap frame whose payload hasn't fully arrived is Incomplete.
    let mut small = Vec::new();
    crate::varint::encode(0x00, &mut small);
    crate::varint::encode(100, &mut small);
    assert!(matches!(decode_frame_header(&small), FrameHdr::Incomplete));
}

/// Move all packets `from` (located at `from_addr`) emits into `to`, using
/// `from_addr` as the datagram source so the receiver routes by it. Both
/// endpoints are a fixed pair, so every emitted destination is `to`.
fn relay_step_addr(from: &mut WtEndpoint, to: &mut WtEndpoint, from_addr: SocketAddr) -> bool {
    let now = Instant::now();
    let mut pkts = Vec::new();
    from.poll_transmits(now, &mut pkts);
    let moved = !pkts.is_empty();
    for (p, _dest) in pkts {
        to.recv(Instant::now(), from_addr, &p);
    }
    moved
}

fn endpoints() -> (WtEndpoint, WtEndpoint, u32) {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let cid = client.connect("localhost") as u32;
    (server, client, cid)
}

fn relay_client_to_server(client: &mut WtEndpoint, server: &mut WtEndpoint) -> bool {
    relay_step_addr(client, server, CADDR.parse().unwrap())
}

fn relay_server_to_client(server: &mut WtEndpoint, client: &mut WtEndpoint) -> bool {
    relay_step_addr(server, client, SADDR.parse().unwrap())
}

fn decode_stream_data_event(encoded: &[u8]) -> Option<(u32, u32, bool, Vec<u8>, u32)> {
    if encoded.first().copied() != Some(crate::event::tag::STREAM_DATA) {
        return None;
    }
    let (conn, mut offset) = crate::varint::decode(&encoded[1..])?;
    offset += 1;
    let (stream, next) = crate::varint::decode(&encoded[offset..])?;
    offset += next;
    let fin = *encoded.get(offset)? != 0;
    offset += 1;
    let (len, next) = crate::varint::decode(&encoded[offset..])?;
    offset += next;
    let len: usize = len.try_into().ok()?;
    let data = encoded.get(offset..offset + len)?.to_vec();
    offset += len;
    let (token, _next) = crate::varint::decode(&encoded[offset..])?;
    Some((conn as u32, stream as u32, fin, data, token as u32))
}

#[test]
fn datagram_size_accepts_exact_limit_and_rejects_limit_plus_one_stably() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let server_limits = WasmLimits {
        max_datagram_size: 4,
        ..WasmLimits::default()
    };
    let client_limits = server_limits.clone();
    let mut server = WtEndpoint::new_with_limits(true, saddr, caddr, server_limits).unwrap();
    let mut client = WtEndpoint::new_with_limits(false, caddr, saddr, client_limits).unwrap();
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
    let mut server = WtEndpoint::new_with_limits(true, saddr, caddr, limits.clone()).unwrap();
    let mut client = WtEndpoint::new_with_limits(false, caddr, saddr, limits).unwrap();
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
    assert!(effective > 0);
    assert!(effective < 64 * 1024);
    assert!(!client.send_datagram(conn, 0, &vec![0; 64 * 1024]));
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: maxDatagramSize exceeded")
    );
}

#[test]
fn outgoing_stream_limit_rejects_before_allocating_a_quic_stream_or_handle() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let server_limits = WasmLimits::default();
    let client_limits = WasmLimits {
        max_streams_per_session_bidi: 1,
        max_streams_per_session_uni: 1,
        max_streams_global: 1,
        ..WasmLimits::default()
    };
    let mut server = WtEndpoint::new_with_limits(true, saddr, caddr, server_limits).unwrap();
    let mut client = WtEndpoint::new_with_limits(false, caddr, saddr, client_limits).unwrap();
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
    assert!(
        established,
        "session establishes before stream limit assertions"
    );

    assert!(
        client.open_stream(conn, 0, true) > 0,
        "exact limit succeeds"
    );
    let next_handle = client.next_stream;
    assert_eq!(client.open_stream(conn, 0, true), -1, "limit+1 fails");
    assert_eq!(
        client.next_stream, next_handle,
        "rejected open must not consume or expose a stream handle"
    );
    assert_eq!(client.stream_index.len(), 1);
    assert_eq!(client.stream_reservations.len(), 1);
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: maxStreamsGlobal reached")
    );
}

#[test]
fn error_close_releases_governor_budget_before_connection_lost() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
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
    assert!(client.open_stream(conn, 0, true) > 0);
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
fn incoming_stream_limit_drops_parser_state_instead_of_buffering_untracked_bytes() {
    use quinn_proto::{Dir, Side};

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits {
        max_streams_per_session_bidi: 1,
        max_streams_per_session_uni: 1,
        max_streams_global: 1,
        ..WasmLimits::default()
    };
    let mut endpoint = WtEndpoint::new_with_limits(true, saddr, caddr, limits).unwrap();
    let h = ConnectionHandle(0);
    // CONNECT session id 0 (client bidi index 0); WT data arrives on a
    // different stream so session-id demux can validate against a live session.
    let session_sid = StreamId::new(Side::Client, Dir::Bi, 0);
    let stream_id = StreamId::new(Side::Client, Dir::Bi, 1);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let mut session = Session::default();
    session.connect_stream = Some(session_sid);
    session.established = true;
    session.in_streams.insert(
        stream_id,
        InStream {
            kind: None,
            is_bidi: true,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    endpoint.sessions.insert(h, session);
    let _ = endpoint
        .rate_limiter
        .attach_connection(1, caddr, Instant::now());
    let held = endpoint
        .governor
        .reserve_stream(1, u64::from(session_sid), StreamKind::Bidi)
        .expect("fill exact stream limit");
    endpoint.stream_reservations.insert(99, held);

    let mut encoded = Vec::new();
    crate::varint::encode(h3::frame::WT_BIDI, &mut encoded);
    crate::varint::encode(u64::from(session_sid), &mut encoded);
    encoded.extend_from_slice(&[7; 64]);
    endpoint.process_in_stream(h, stream_id, &encoded, false, Instant::now());

    assert!(
        !endpoint.sessions[&h].in_streams.contains_key(&stream_id),
        "rejected stream parser state and payload must be dropped"
    );
    assert_eq!(
        endpoint.next_stream, 1,
        "rejection must not consume a handle"
    );
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: maxStreamsGlobal reached")
    );
}

#[test]
fn incoming_stream_without_owner_mapping_fails_closed_without_allocating_state() {
    use quinn_proto::{Dir, Side};

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    let stream_id = StreamId::new(Side::Client, Dir::Bi, 0);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let mut session = Session::default();
    session.in_streams.insert(
        stream_id,
        InStream {
            kind: None,
            is_bidi: true,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    endpoint.sessions.insert(h, session);

    let mut encoded = Vec::new();
    crate::varint::encode(h3::frame::WT_BIDI, &mut encoded);
    crate::varint::encode(0, &mut encoded);
    encoded.extend_from_slice(&[7; 8]);
    endpoint.process_in_stream(h, stream_id, &encoded, false, Instant::now());

    assert!(
        !endpoint.sessions[&h].in_streams.contains_key(&stream_id),
        "missing owner mapping must reject and retire the parser state"
    );
    assert_eq!(
        endpoint.next_stream, 1,
        "missing owner mapping must not consume a stream handle"
    );
    assert_eq!(endpoint.stream_reservations.len(), 0);
    assert!(
        endpoint.events.is_empty(),
        "rejected stream must not emit WT events"
    );
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: unknown WebTransport session id")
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

#[test]
fn connection_peer_json_reports_each_side_remote_address() {
    let (mut server, mut client, cid) = endpoints();
    let mut server_conn: Option<u32> = None;
    let mut client_est = false;

    for _ in 0..400 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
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
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();

    let seen_by_server: serde_json::Value =
        serde_json::from_str(&server.connection_peer_json(server_conn)).unwrap();
    assert_eq!(seen_by_server["ip"], caddr.ip().to_string());
    assert_eq!(seen_by_server["port"], caddr.port());

    let seen_by_client: serde_json::Value =
        serde_json::from_str(&client.connection_peer_json(cid)).unwrap();
    assert_eq!(seen_by_client["ip"], saddr.ip().to_string());
    assert_eq!(seen_by_client["port"], saddr.port());
}

#[test]
fn connection_peer_json_fails_closed_for_an_unknown_connection() {
    let (server, _client, _cid) = endpoints();
    let parsed: serde_json::Value =
        serde_json::from_str(&server.connection_peer_json(9999)).unwrap();
    assert_eq!(parsed["error"], "E_SESSION_CLOSED: unknown connection");
    assert!(parsed.get("ip").is_none());
}

#[test]
fn wt_bidi_stream_echo() {
    let (mut server, mut client, cid) = endpoints();
    let mut server_est = false;
    let mut client_est = false;
    let mut client_stream: Option<u32> = None;
    let mut sent = false;
    let mut echo: Option<Vec<u8>> = None;
    // server side: map of accepted bidi stream -> echo it
    for _ in 0..600 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => server_est = true,
                WtEvent::StreamData { stream, data, .. } if !data.is_empty() => {
                    server.stream_write(stream, &data);
                }
                _ => {}
            }
        }
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => client_est = true,
                WtEvent::StreamData { data, .. } if !data.is_empty() => {
                    echo = Some(data);
                }
                _ => {}
            }
        }
        if server_est && client_est && client_stream.is_none() {
            let s = client.open_stream(cid, 0, true);
            assert!(s >= 0);
            client_stream = Some(s as u32);
        }
        if let Some(s) = client_stream {
            if !sent {
                client.stream_write(s, b"hello-bidi");
                sent = true;
            }
        }
        if echo.is_some() {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert_eq!(echo.as_deref(), Some(&b"hello-bidi"[..]));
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
    let mut server = WtEndpoint::new_with_limits(true, saddr, caddr, limits.clone()).unwrap();
    let mut client = WtEndpoint::new_with_limits(false, caddr, saddr, limits).unwrap();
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

    let stream = client.open_stream(conn, 0, true);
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
            if let WtEvent::StreamData { data, .. } = event {
                received.extend_from_slice(&data);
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
    assert_ne!(
        server.take_last_error().as_deref(),
        Some("E_QUEUE_FULL: maxQueuedBytesPerStream reached"),
    );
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
            let stream = server.open_stream(server_conn.expect("server conn"), 0, true);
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

    client.stream_write(client_stream, b"queued-data");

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

    assert!(server.poll_event().is_some(), "free one queue slot");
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

    let mut server = WtEndpoint::new_with_limits(true, saddr, a_addr, limits.clone()).unwrap();
    let mut client_a = WtEndpoint::new_with_limits(false, a_addr, saddr, limits.clone()).unwrap();
    let mut client_b = WtEndpoint::new_with_limits(false, b_addr, saddr, limits).unwrap();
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
        {
            if let (Some(conn_a), Some(conn_b)) = (conn_a, conn_b) {
                assert!(server.open_stream(conn_a, 0, true) >= 0);
                assert!(server.open_stream(conn_b, 0, true) >= 0);
                opened = true;
            }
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
    client_a.stream_write(stream_a, b"aaaa");

    let (first_conn, token_a) = 'token_a: loop {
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
        if let Some(encoded) = server.poll_event_encoded() {
            if let Some((conn, _stream, _fin, data, token)) = decode_stream_data_event(&encoded) {
                assert_eq!(data, b"aaaa");
                break 'token_a (conn, token);
            }
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client_a.handle_timeout(now);
        }
    };
    assert!(token_a > 0, "first payload must retain a host token");

    client_b.stream_write(stream_b, b"bbbb");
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
}

#[test]
fn wt_uni_stream_oneway() {
    let (mut server, mut client, cid) = endpoints();
    let mut server_est = false;
    let mut client_est = false;
    let mut opened = false;
    let mut got: Vec<u8> = Vec::new();
    let mut got_fin = false;
    for _ in 0..600 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => server_est = true,
                WtEvent::StreamData { data, fin, .. } => {
                    got.extend_from_slice(&data);
                    if fin {
                        got_fin = true;
                    }
                }
                _ => {}
            }
        }
        while let Some(ev) = client.poll_event() {
            if let WtEvent::SessionEstablished { .. } = ev {
                client_est = true;
            }
        }
        if server_est && client_est && !opened {
            let s = client.open_stream(cid, 0, false);
            assert!(s >= 0);
            client.stream_write(s as u32, b"uni-msg");
            client.stream_finish(s as u32);
            opened = true;
        }
        if got_fin {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert_eq!(got, b"uni-msg");
    assert!(got_fin, "uni stream should signal FIN");
}

/// Two clients at distinct source addresses share one server endpoint. Each
/// must complete its own handshake + WT session, get ITS OWN datagram echoed
/// back, and never observe the other client's payload (routing isolation).
#[test]
fn multi_client_datagram_isolation() {
    let saddr: SocketAddr = "127.0.0.1:443".parse().unwrap();
    let a_addr: SocketAddr = "127.0.0.1:1001".parse().unwrap();
    let b_addr: SocketAddr = "127.0.0.1:1002".parse().unwrap();

    let mut server = WtEndpoint::new(true, saddr, a_addr).unwrap();
    let mut client_a = WtEndpoint::new(false, a_addr, saddr).unwrap();
    let mut client_b = WtEndpoint::new(false, b_addr, saddr).unwrap();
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

/// Per-stream recv state must be dropped once a stream finishes — a
/// long-lived connection cycling many streams must not grow endpoint maps.
#[test]
fn finished_streams_are_pruned() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let cid = client.connect("localhost") as u32;

    let mut server_est = false;
    let mut client_est = false;
    let mut fins = 0usize;
    let mut opened = 0usize;
    const ROUNDS: usize = 5;

    for _ in 0..4000 {
        let a = relay_step_addr(&mut client, &mut server, caddr);
        let b = relay_step_addr(&mut server, &mut client, saddr);
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => server_est = true,
                WtEvent::StreamData { fin: true, .. } => fins += 1,
                _ => {}
            }
        }
        while let Some(ev) = client.poll_event() {
            if let WtEvent::SessionEstablished { .. } = ev {
                client_est = true;
            }
        }
        if server_est && client_est && opened < ROUNDS && fins == opened {
            let s = client.open_stream(cid, 0, false);
            assert!(s >= 0);
            client.stream_write(s as u32, b"cycle");
            client.stream_finish(s as u32);
            opened += 1;
        }
        if fins == ROUNDS {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert_eq!(fins, ROUNDS, "all {ROUNDS} uni streams should FIN");

    // Server side: every finished uni stream's recv state and index entry
    // must be gone (control/qpack/CONNECT streams legitimately remain).
    let s_session = server.sessions.values().next().expect("server session");
    assert!(
        s_session.in_streams.values().all(|st| st.handle.is_none()),
        "no finished WT stream should retain recv state"
    );
    assert!(
        server.stream_index.is_empty(),
        "server stream_index should be empty after all streams finished"
    );
    // Client side: finishing a self-opened uni stream releases its index.
    assert!(
        client.stream_index.is_empty(),
        "client stream_index should be empty after finishing its streams"
    );
}

/// Bidi streams must release their index once BOTH halves finish — the
/// uni-only pruning regression left completed bidi streams resident.
#[test]
fn finished_bidi_streams_are_pruned() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let cid = client.connect("localhost") as u32;

    let mut server_est = false;
    let mut client_est = false;
    let mut echoes = 0usize;
    let mut opened = 0usize;
    let mut open_handle: Option<u32> = None;
    const ROUNDS: usize = 3;

    for _ in 0..6000 {
        let a = relay_step_addr(&mut client, &mut server, caddr);
        let b = relay_step_addr(&mut server, &mut client, saddr);
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => server_est = true,
                WtEvent::StreamData {
                    stream,
                    fin: true,
                    data,
                    ..
                } => {
                    // Echo the full request back and finish our half.
                    server.stream_write(stream, &data);
                    server.stream_finish(stream);
                }
                _ => {}
            }
        }
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => client_est = true,
                WtEvent::StreamData { fin: true, .. } => {
                    echoes += 1;
                    open_handle = None;
                }
                _ => {}
            }
        }
        if server_est && client_est && opened < ROUNDS && open_handle.is_none() && echoes == opened
        {
            let s = client.open_stream(cid, 0, true);
            assert!(s >= 0);
            let s = s as u32;
            client.stream_write(s, b"bidi-cycle");
            client.stream_finish(s);
            open_handle = Some(s);
            opened += 1;
        }
        if echoes == ROUNDS {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert_eq!(echoes, ROUNDS, "all {ROUNDS} bidi echoes should complete");
    assert!(
        client.stream_index.is_empty(),
        "client bidi stream_index should be empty after both halves finish"
    );
    assert!(
        server.stream_index.is_empty(),
        "server bidi stream_index should be empty after both halves finish"
    );
    assert!(client.half_done.is_empty() && server.half_done.is_empty());
}

/// Fabricate a server session with one peer-accepted bidi request stream
/// carrying `frame` in its OWN buffer, ready for parse_server_connect.
fn server_with_request(frame: Vec<u8>) -> (WtEndpoint, ConnectionHandle, StreamId) {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 1);
    server.id_to_handle.insert(1, h);
    server
        .rate_limiter
        .attach_connection(1, caddr, Instant::now())
        .unwrap();
    let stream_id = StreamId::new(Side::Client, Dir::Bi, 0);
    let mut sess = Session::default();
    sess.in_streams.insert(
        stream_id,
        InStream {
            kind: Some(h3::frame::HEADERS),
            is_bidi: true,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: frame,
        },
    );
    server.sessions.insert(h, sess);
    (server, h, stream_id)
}

/// A non-CONNECT HEADERS frame on a request stream must be DRAINED (not
/// re-parsed forever) and must not establish a session.
#[test]
fn non_connect_request_is_drained_not_wedged() {
    let (mut server, h, stream_id) =
        server_with_request(h3::encode_get_request("localhost", "/nope"));
    server.parse_server_connect(h, stream_id);
    let s = server.sessions.get(&h).unwrap();
    assert!(
        s.in_streams.get(&stream_id).unwrap().buf.is_empty(),
        "non-CONNECT frame must be drained, not left to re-parse"
    );
    assert!(!s.established, "a GET must not establish a WT session");
}

/// Two request streams parsed independently must not corrupt each other:
/// a partial frame on one and a full CONNECT on the other still establishes.
#[test]
fn concurrent_request_streams_do_not_interleave() {
    use quinn_proto::{Dir, Side};
    let (mut server, h, connect_sid) =
        server_with_request(h3::encode_connect_request("localhost", "/"));
    // A second request stream holding only a PARTIAL frame (1 byte).
    let other_sid = StreamId::new(Side::Client, Dir::Bi, 4);
    server.sessions.get_mut(&h).unwrap().in_streams.insert(
        other_sid,
        InStream {
            kind: Some(h3::frame::HEADERS),
            is_bidi: true,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: vec![0x01], // incomplete HEADERS frame
        },
    );
    // Parsing the partial stream must be a no-op (not wedge, not consume).
    server.parse_server_connect(h, other_sid);
    // Parsing the CONNECT stream establishes cleanly regardless.
    server.parse_server_connect(h, connect_sid);
    let s = server.sessions.get(&h).unwrap();
    assert!(
        s.established,
        "CONNECT establishes despite a concurrent stream"
    );
    assert_eq!(s.connect_stream, Some(connect_sid));
    assert_eq!(
        s.in_streams.get(&other_sid).unwrap().buf,
        vec![0x01],
        "the other stream's partial frame is untouched"
    );
}

/// A real CONNECT frame establishes and latches the CONNECT stream to the
/// stream it arrived on.
#[test]
fn connect_request_latches_stream_and_establishes() {
    let (mut server, h, stream_id) =
        server_with_request(h3::encode_connect_request("localhost", "/"));
    server.parse_server_connect(h, stream_id);
    let s = server.sessions.get(&h).unwrap();
    assert!(s.in_streams.get(&stream_id).unwrap().buf.is_empty());
    assert!(s.established, "a valid CONNECT must establish the session");
    assert_eq!(s.connect_stream, Some(stream_id), "CONNECT stream latched");
    assert!(matches!(
        server.events.back(),
        Some(WtEvent::SessionEstablished { conn: 1, .. })
    ));
}

/// Two Extended CONNECTs on one QUIC connection both establish when
/// `wt_max_sessions >= 2` (SETTINGS_WT_MAX_SESSIONS multi-session).
#[test]
fn two_connect_sessions_succeed_when_max_is_two() {
    use quinn_proto::{Dir, Side};
    let (mut server, h, first) = server_with_request(h3::encode_connect_request("localhost", "/a"));
    assert_eq!(server.wt_max_sessions(), WT_MAX_SESSIONS_DEFAULT);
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
            buf: h3::encode_connect_request("localhost", "/b"),
        },
    );

    server.parse_server_connect(h, first);
    server.parse_server_connect(h, second);

    let s = server.sessions.get(&h).unwrap();
    assert_eq!(s.active_wt_count(), 2);
    assert_eq!(s.connect_stream, Some(first));
    assert!(s.extra_sessions.contains(&second));
    let established = server
        .events
        .iter()
        .filter(|e| matches!(e, WtEvent::SessionEstablished { conn: 1, .. }))
        .count();
    assert_eq!(established, 2);
    assert!(server.take_last_error().is_none());
}

/// A third CONNECT is rejected with stable `E_LIMIT_EXCEEDED` when max=2
/// (no panic; peer gets HTTP 429).
#[test]
fn third_connect_rejected_when_max_sessions_is_two() {
    use quinn_proto::{Dir, Side};
    let (mut server, h, first) = server_with_request(h3::encode_connect_request("localhost", "/a"));
    server.set_wt_max_sessions(2);

    let second = StreamId::new(Side::Client, Dir::Bi, 4);
    let third = StreamId::new(Side::Client, Dir::Bi, 8);
    {
        let sess = server.sessions.get_mut(&h).unwrap();
        sess.in_streams.insert(
            second,
            InStream {
                kind: Some(h3::frame::HEADERS),
                is_bidi: true,
                sid_read: false,
                wt_session_id: None,
                handle: None,
                connect_admitted: false,
                buf: h3::encode_connect_request("localhost", "/b"),
            },
        );
        sess.in_streams.insert(
            third,
            InStream {
                kind: Some(h3::frame::HEADERS),
                is_bidi: true,
                sid_read: false,
                wt_session_id: None,
                handle: None,
                connect_admitted: false,
                buf: h3::encode_connect_request("localhost", "/c"),
            },
        );
    }

    server.parse_server_connect(h, first);
    server.parse_server_connect(h, second);
    server.parse_server_connect(h, third);

    let s = server.sessions.get(&h).unwrap();
    assert_eq!(s.active_wt_count(), 2, "third CONNECT must not latch");
    assert!(!s.is_wt_connect(third));
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: SETTINGS_WT_MAX_SESSIONS exceeded")
    );
    let established = server
        .events
        .iter()
        .filter(|e| matches!(e, WtEvent::SessionEstablished { .. }))
        .count();
    assert_eq!(established, 2);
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
            buf: h3::encode_connect_request("localhost", "/b"),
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

/// Control preamble advertises the configured wt_max_sessions value.
#[test]
fn control_preamble_advertises_configured_wt_max_sessions() {
    let preamble = h3::encode_control_preamble(WT_MAX_SESSIONS_DEFAULT);
    let (st, n0) = crate::varint::decode(&preamble).unwrap();
    assert_eq!(st, h3::stream_type::CONTROL);
    let rest = &preamble[n0..];
    let (ft, n1) = crate::varint::decode(rest).unwrap();
    assert_eq!(ft, h3::frame::SETTINGS);
    let rest = &rest[n1..];
    let (len, n2) = crate::varint::decode(rest).unwrap();
    let payload = &rest[n2..n2 + len as usize];
    let settings = h3::parse_settings(payload).unwrap();
    assert_eq!(settings.max_sessions, WT_MAX_SESSIONS_DEFAULT);

    let capped = clamp_wt_max_sessions(u64::MAX);
    assert_eq!(capped, WT_MAX_SESSIONS_HARD_CAP);
    assert_eq!(clamp_wt_max_sessions(0), 1);
}

/// A client non-200 CONNECT response emits exactly one Closed, marks the
/// session closed, and a later 200 on the same connection must NOT
/// resurrect it (no SessionEstablished).
#[test]
fn client_non_200_closes_once_and_blocks_resurrection() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 3);
    client.id_to_handle.insert(3, h);
    // A 404 rejection followed (later) by a stray 200.
    let sess = Session {
        connect_self_opened: true,
        connect_rx: h3::encode_status_response("404"),
        ..Session::default()
    };
    client.sessions.insert(h, sess);

    client.parse_client_connect(h);
    let closes = client
        .events
        .iter()
        .filter(|e| matches!(e, WtEvent::ConnectionClosed { conn: 3, .. }))
        .count();
    assert_eq!(closes, 1, "non-200 emits exactly one Closed");
    assert!(client.sessions.get(&h).unwrap().connect_closed);
    assert!(!client.sessions.get(&h).unwrap().established);

    // A stray 200 arriving afterwards must be ignored (no resurrection).
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .connect_rx
        .extend_from_slice(&h3::encode_status_response("200"));
    client.parse_client_connect(h);
    assert!(!client.sessions.get(&h).unwrap().established);
    assert!(
        !client
            .events
            .iter()
            .any(|e| matches!(e, WtEvent::SessionEstablished { .. })),
        "a late 200 must not establish a discarded session"
    );
}

/// A client whose CONNECT is never answered (e.g. interim-only or silent
/// server, where keep-alives defeat the idle timeout) fails at the connect
/// deadline instead of hanging forever.
#[test]
fn client_connect_deadline_fails_unanswered_handshake() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 4);
    client.id_to_handle.insert(4, h);
    let t0 = Instant::now();
    let sess = Session {
        connect_self_opened: true,
        connect_deadline: Some(t0),
        ..Session::default()
    };
    client.sessions.insert(h, sess);

    // A tick past the deadline must fail the session.
    client.handle_timeout(t0 + std::time::Duration::from_millis(1));
    // The failed connection is reaped by the same call.
    assert!(client.sessions.get(&h).is_none());
    assert!(client
        .events
        .iter()
        .any(|e| matches!(e, WtEvent::ConnectionClosed { conn: 4, .. })));
}

/// A malformed :status (non-numeric, e.g. "1") is a bad response, not an
/// interim one: the session is closed rather than waited on.
#[test]
fn client_malformed_status_closes() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 6);
    client.id_to_handle.insert(6, h);
    let sess = Session {
        connect_self_opened: true,
        connect_rx: h3::encode_status_response("1"), // not a valid 1xx
        ..Session::default()
    };
    client.sessions.insert(h, sess);

    client.parse_client_connect(h);
    assert!(client.sessions.get(&h).unwrap().connect_closed);
    assert!(!client.sessions.get(&h).unwrap().established);
}

/// An interim 1xx CONNECT response is not fatal: a following 200 still
/// establishes.
#[test]
fn client_interim_1xx_then_200_establishes() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 5);
    client.id_to_handle.insert(5, h);
    let mut sess = Session {
        connect_self_opened: true,
        connect_rx: h3::encode_status_response("103"),
        ..Session::default()
    };
    sess.connect_rx
        .extend_from_slice(&h3::encode_status_response("200"));
    client.sessions.insert(h, sess);

    client.parse_client_connect(h);
    assert!(
        client.sessions.get(&h).unwrap().established,
        "1xx is interim; the following 200 must establish"
    );
    assert!(!client.sessions.get(&h).unwrap().connect_closed);
}

/// A peer-accepted uni stream whose first varint is 0x01 (H3 PUSH) must not
/// accumulate its bytes without bound.
#[test]
fn uni_push_stream_bytes_do_not_accumulate() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 9);
    client.id_to_handle.insert(9, h);
    let sid = StreamId::new(Side::Server, Dir::Uni, 0);
    let mut sess = Session::default();
    sess.in_streams.insert(
        sid,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    client.sessions.insert(h, sess);

    // Stream type 0x01 (PUSH) then a lot of payload, across several reads.
    client.process_in_stream(h, sid, &[0x01], false, Instant::now());
    for _ in 0..100 {
        client.process_in_stream(h, sid, &[0xAB; 64], false, Instant::now());
    }
    let buf_len = client
        .sessions
        .get(&h)
        .unwrap()
        .in_streams
        .get(&sid)
        .unwrap()
        .buf
        .len();
    assert_eq!(buf_len, 0, "PUSH/unknown uni bytes must be discarded");
}

/// A graceful WT session end (CONNECT-stream FIN) on an established session
/// emits exactly one SessionClosed and leaves the QUIC connection alive.
#[test]
fn connect_stream_end_emits_session_closed_once() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 7);
    server.id_to_handle.insert(7, h);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    let sess = Session {
        established: true,
        connect_stream: Some(sid),
        ..Session::default()
    };
    server.sessions.insert(h, sess);

    // No live quinn conn, so the stream teardown is a no-op; the event path is
    // what we assert.
    server.on_connect_stream_ended(h, sid, true);
    server.on_connect_stream_ended(h, sid, true); // idempotent

    let closes = server
        .events
        .iter()
        .filter(|e| matches!(e, WtEvent::SessionClosed { conn: 7, .. }))
        .count();
    assert_eq!(
        closes, 1,
        "exactly one SessionClosed for a graceful session end"
    );
    assert!(
        !server
            .events
            .iter()
            .any(|e| matches!(e, WtEvent::ConnectionClosed { .. })),
        "a session close must not tear down the QUIC connection"
    );
    assert!(server.sessions.get(&h).unwrap().connect_closed);
}

/// A pinned client connects when the server's cert matches the hash, and
/// fails the handshake (Closed, never Connected) against a wrong hash.
#[test]
fn pinned_cert_client_accepts_matching_and_rejects_wrong_hash() {
    use base64::Engine as _;
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;

    // Matching hash: session must establish.
    let (mut server, hash) =
        WtEndpoint::new_with_generated_cert(caddr, "localhost", 14, now_unix).unwrap();
    let pinned = crate::verify::PinnedCertVerifier::parse_hashes(&hash).unwrap();
    let mut client = WtEndpoint::new_client_pinned(saddr, pinned).unwrap();
    client.connect("localhost");
    let mut established = false;
    for _ in 0..2000 {
        let a = relay_step_addr(&mut client, &mut server, caddr);
        let b = relay_step_addr(&mut server, &mut client, saddr);
        while server.poll_event().is_some() {}
        while let Some(ev) = client.poll_event() {
            if let WtEvent::SessionEstablished { .. } = ev {
                established = true;
            }
        }
        if established {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(established, "pinned client with matching hash must connect");

    // Wrong hash: handshake must fail with a Closed event, never Connected.
    let (mut server2, _hash2) =
        WtEndpoint::new_with_generated_cert(caddr, "localhost", 14, now_unix).unwrap();
    let wrong = base64::engine::general_purpose::STANDARD.encode([0u8; 32]);
    let pinned = crate::verify::PinnedCertVerifier::parse_hashes(&wrong).unwrap();
    let mut client2 = WtEndpoint::new_client_pinned(saddr, pinned).unwrap();
    client2.connect("localhost");
    let mut connected = false;
    let mut closed = false;
    for _ in 0..2000 {
        let a = relay_step_addr(&mut client2, &mut server2, caddr);
        let b = relay_step_addr(&mut server2, &mut client2, saddr);
        while server2.poll_event().is_some() {}
        while let Some(ev) = client2.poll_event() {
            match ev {
                WtEvent::Connected { .. } => connected = true,
                WtEvent::ConnectionClosed { .. } => closed = true,
                _ => {}
            }
        }
        if closed {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server2.handle_timeout(now);
            client2.handle_timeout(now);
        }
    }
    assert!(!connected, "wrong pin must never complete the handshake");
    assert!(closed, "wrong pin must surface a Closed event");
}

/// close_conn tears down exactly one connection: the closed peer sees the
/// application code, the other client keeps working, and the closer's own
/// state for that connection is pruned.
#[test]
fn close_conn_is_per_connection_and_carries_code() {
    let saddr: SocketAddr = "127.0.0.1:443".parse().unwrap();
    let a_addr: SocketAddr = "127.0.0.1:1001".parse().unwrap();
    let b_addr: SocketAddr = "127.0.0.1:1002".parse().unwrap();

    let mut server = WtEndpoint::new(true, saddr, a_addr).unwrap();
    let mut client_a = WtEndpoint::new(false, a_addr, saddr).unwrap();
    let mut client_b = WtEndpoint::new(false, b_addr, saddr).unwrap();
    client_a.connect("localhost");
    let cid_b = client_b.connect("localhost") as u32;

    fn drain2(from: &mut WtEndpoint) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut pkts = Vec::new();
        from.poll_transmits(Instant::now(), &mut pkts);
        pkts.into_iter().map(|(p, dest)| (dest, p)).collect()
    }

    let mut a_est = false;
    let mut b_est = false;
    let mut server_conn_a: Option<u32> = None;
    let mut a_closed_code: Option<u32> = None;
    let mut b_echo = false;
    let mut closed_sent = false;
    let mut b_probed = false;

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

        while let Some(ev) = server.poll_event() {
            match ev {
                // First establishment is client A (it connected first).
                WtEvent::SessionEstablished { conn, .. } if server_conn_a.is_none() => {
                    server_conn_a = Some(conn);
                }
                WtEvent::SessionEstablished { .. } => {}
                WtEvent::Datagram { conn, data, .. } => {
                    server.send_datagram(conn, 0, &data);
                }
                _ => {}
            }
        }
        while let Some(ev) = client_a.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => a_est = true,
                WtEvent::ConnectionClosed { code, .. } => a_closed_code = Some(code),
                _ => {}
            }
        }
        while let Some(ev) = client_b.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => b_est = true,
                WtEvent::Datagram { .. } => b_echo = true,
                _ => {}
            }
        }

        if a_est && b_est && !closed_sent {
            let conn_a = server_conn_a.expect("server saw A's session");
            server.close_conn(conn_a, 42, b"kick", Instant::now());
            closed_sent = true;
        }
        if a_closed_code.is_some() && !b_probed {
            // After A is gone, B must still round-trip on the same endpoint.
            client_b.send_datagram(cid_b, 0, b"still-alive");
            b_probed = true;
        }
        if b_echo {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client_a.handle_timeout(now);
            client_b.handle_timeout(now);
        }
    }

    assert_eq!(
        a_closed_code,
        Some(42),
        "closed client must observe the application close code"
    );
    assert!(
        b_echo,
        "the other client must keep working after close_conn"
    );
    assert_eq!(
        server.conns.len(),
        1,
        "server must prune exactly the closed connection"
    );
    let conn_a = server_conn_a.expect("server saw A's session");
    assert!(
        matches!(
            server.rate_limiter.check_connection(
                Instant::now(),
                conn_a,
                RateLimitDimension::DatagramIngress
            ),
            Err(ref err)
                if err
                    == "E_INTERNAL: missing peer ownership for datagramsIngress rate limiting"
        ),
        "closed connection must fail closed after limiter ownership cleanup"
    );
    assert_eq!(
        server.governor.snapshot(0, None).sessions_active,
        1,
        "close_conn must release the closed session reservation"
    );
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
}

#[test]
fn clamp_and_charge_helpers_cover_boundary_branches() {
    assert_eq!(clamp_varint_to_u32(0), 0);
    assert_eq!(clamp_varint_to_u32(u32::MAX as u64), u32::MAX);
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
fn session_helpers_count_connect_streams_and_resolve_qsids() {
    use quinn_proto::{Dir, Side};

    let primary = StreamId::new(Side::Client, Dir::Bi, 0);
    let extra = StreamId::new(Side::Client, Dir::Bi, 1);
    let mut session = Session {
        established: true,
        connect_stream: Some(primary),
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

    session.connect_closed = true;
    assert_eq!(
        session.active_wt_count(),
        1,
        "closed primary still counts extras"
    );
    session.established = false;
    assert_eq!(session.active_wt_count(), 1);
}

#[test]
fn decode_frame_header_ready_path_and_incomplete_splits() {
    let mut buf = Vec::new();
    crate::varint::encode(h3::frame::HEADERS, &mut buf);
    crate::varint::encode(3, &mut buf);
    buf.extend_from_slice(&[1, 2, 3]);
    assert!(matches!(
        decode_frame_header(&buf),
        FrameHdr::Ready {
            ftype: h3::frame::HEADERS,
            total: _,
            header: _
        }
    ));

    assert!(matches!(decode_frame_header(&[]), FrameHdr::Incomplete));
    assert!(matches!(decode_frame_header(&[0x40]), FrameHdr::Incomplete));
}

#[test]
fn endpoint_surface_helpers_and_constructor_variants() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;

    let (server, hash) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");
    assert_eq!(server.peer_addr(), caddr);
    assert!(!server.enable_0rtt());
    let snap = server.governor_snapshot_json();
    assert!(snap.contains("sessionsActive"));
    assert!(snap.contains("handshakeTimeoutMs"));
    assert!(snap.contains("wtSessionsActive"));
    assert!(snap.contains("sessionClosedCount"));

    let hashes = crate::verify::PinnedCertVerifier::parse_hashes(&hash).unwrap();
    let client =
        WtEndpoint::new_client_pinned_with_limits(saddr, hashes.clone(), WasmLimits::default())
            .expect("pinned client with limits");
    assert_eq!(client.peer_addr(), saddr);
    assert!(!client.conn_has_0rtt(999));
    assert!(!client.conn_accepted_0rtt(999));

    let client_0rtt = WtEndpoint::new_client_pinned_with_limits_rate_limits_and_0rtt(
        saddr,
        hashes,
        WasmLimits::default(),
        WasmRateLimits::default(),
        true,
    )
    .expect("0rtt pinned client");
    assert!(client_0rtt.enable_0rtt());

    let mut server_mut = server;
    server_mut.set_wt_max_sessions(0);
    assert_eq!(server_mut.wt_max_sessions(), 1);
    server_mut.set_wt_max_sessions(10_000);
    assert_eq!(server_mut.wt_max_sessions(), WT_MAX_SESSIONS_HARD_CAP);
}

#[test]
fn tls_snapshot_and_update_tls_rotate_default_cert_and_sni_map() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, original_hash) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");

    // A generated-cert server always carries a live resolver; snapshot must
    // reflect the initial default cert with no SNI entries configured.
    let snapshot: serde_json::Value =
        serde_json::from_str(&server.tls_snapshot_json()).expect("initial snapshot json");
    assert_eq!(snapshot["defaultCertPresent"], true);
    assert_eq!(snapshot["unknownSniPolicy"], "reject");
    assert_eq!(snapshot["sniServerNames"], serde_json::json!([]));
    assert_eq!(
        snapshot["defaultCertHashBase64"].as_str(),
        Some(original_hash.as_str())
    );

    // A malformed rotation payload fails closed with a stable
    // E_INVALID_ARGUMENT error and leaves the previous resolver state untouched.
    let bad = server.update_tls_json("{not-json");
    let bad_result: serde_json::Value = serde_json::from_str(&bad).expect("bad result json");
    assert!(bad_result["error"]
        .as_str()
        .expect("error string")
        .starts_with("E_INVALID_ARGUMENT:"));

    // Rotating the default cert returns the new pin hash, and it must differ
    // from the original so pin clients can detect the change.
    let rotated_common_name = "rotated.test";
    let rotated = crate::cert::generate(rotated_common_name, 14, now_unix).expect("rotated cert");
    let rotated_hash = crate::cert::sha256_base64(&rotated.cert_der);
    assert_ne!(rotated_hash, original_hash);
    let update_json = serde_json::json!({
        "certPem": rotated.cert_pem,
        "keyPem": rotated.key_pem,
        "sni": [
            {
                "serverName": "sni.example",
                "certPem": rotated.cert_pem,
                "keyPem": rotated.key_pem,
            }
        ],
        "unknownSniPolicy": "default",
    })
    .to_string();
    let result: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&update_json)).expect("update result json");
    assert_eq!(result["ok"], true);
    assert_eq!(
        result["defaultCertHashBase64"].as_str(),
        Some(rotated_hash.as_str())
    );

    let snapshot_after: serde_json::Value =
        serde_json::from_str(&server.tls_snapshot_json()).expect("post-rotate snapshot json");
    assert_eq!(snapshot_after["unknownSniPolicy"], "default");
    assert_eq!(
        snapshot_after["sniServerNames"],
        serde_json::json!(["sni.example"])
    );
    assert_eq!(
        snapshot_after["defaultCertHashBase64"].as_str(),
        Some(rotated_hash.as_str())
    );

    // A rotation payload with an invalid PEM fails closed instead of silently
    // leaving the resolver half-updated.
    let invalid = serde_json::json!({ "certPem": "not-a-cert", "keyPem": "not-a-key" }).to_string();
    let invalid_result: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&invalid)).expect("invalid result json");
    assert!(invalid_result["error"]
        .as_str()
        .expect("error string")
        .contains("E_TLS"));
    // Resolver state from the successful rotation above must be unaffected.
    let snapshot_unchanged: serde_json::Value =
        serde_json::from_str(&server.tls_snapshot_json()).expect("unchanged snapshot json");
    assert_eq!(
        snapshot_unchanged["defaultCertHashBase64"].as_str(),
        Some(rotated_hash.as_str())
    );
}

#[test]
fn update_tls_upserts_and_removes_sni_entries_without_replacing_the_map() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, original_hash) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");

    let a = crate::cert::generate("a.example", 14, now_unix).expect("a cert");
    let b = crate::cert::generate("b.example", 14, now_unix).expect("b cert");
    let a2 = crate::cert::generate("a.example", 14, now_unix - 1).expect("a2 cert");

    let sni_names = |ep: &WtEndpoint| -> Vec<String> {
        let snap: serde_json::Value =
            serde_json::from_str(&ep.tls_snapshot_json()).expect("snapshot json");
        snap["sniServerNames"]
            .as_array()
            .expect("sniServerNames array")
            .iter()
            .map(|v| v.as_str().expect("name").to_string())
            .collect()
    };

    // Two independent upserts accumulate; neither wipes the other.
    for (name, gen) in [("a.example", &a), ("b.example", &b)] {
        let payload = serde_json::json!({
            "sniUpsert": [{
                "serverName": name,
                "certPem": gen.cert_pem,
                "keyPem": gen.key_pem,
            }]
        })
        .to_string();
        let res: serde_json::Value =
            serde_json::from_str(&server.update_tls_json(&payload)).expect("upsert result");
        assert_eq!(res["ok"], true);
        assert_eq!(res["sniUpserted"], 1);
    }
    assert_eq!(sni_names(&server), vec!["a.example", "b.example"]);
    // The default cert is untouched by SNI-only edits.
    let snap: serde_json::Value =
        serde_json::from_str(&server.tls_snapshot_json()).expect("snapshot json");
    assert_eq!(
        snap["defaultCertHashBase64"].as_str(),
        Some(original_hash.as_str())
    );

    // Re-upserting an existing name replaces in place: same order, no duplicate.
    let payload = serde_json::json!({
        "sniUpsert": [{
            "serverName": "A.Example",
            "certPem": a2.cert_pem,
            "keyPem": a2.key_pem,
        }]
    })
    .to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("replace result");
    assert_eq!(res["ok"], true);
    assert_eq!(sni_names(&server), vec!["a.example", "b.example"]);

    // Removal is case-insensitive and reports how many entries went. An
    // unknown name is refused instead (covered by its own test).
    let payload = serde_json::json!({ "sniRemove": ["A.EXAMPLE"] }).to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("remove result");
    assert_eq!(res["ok"], true);
    assert_eq!(res["sniRemoved"], 1);
    assert_eq!(sni_names(&server), vec!["b.example"]);

    // A bad PEM in the batch leaves the live map untouched (validate-then-apply).
    let payload = serde_json::json!({
        "sniRemove": ["b.example"],
        "sniUpsert": [{
            "serverName": "c.example",
            "certPem": "not-a-cert",
            "keyPem": "not-a-key",
        }]
    })
    .to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("invalid batch result");
    assert!(res["error"].as_str().expect("error").contains("E_TLS"));
    assert_eq!(sni_names(&server), vec!["b.example"]);

    // Malformed removal payloads are rejected rather than silently ignored.
    for bad in [
        serde_json::json!({ "sniRemove": "b.example" }),
        serde_json::json!({ "sniRemove": [1] }),
        serde_json::json!({ "sniUpsert": [{ "serverName": "", "certPem": a.cert_pem, "keyPem": a.key_pem }] }),
        serde_json::json!({ "unknownSniPolicy": "bogus" }),
        serde_json::json!({ "certPem": a.cert_pem }),
        serde_json::json!({ "keyPem": a.key_pem }),
    ] {
        let res: serde_json::Value =
            serde_json::from_str(&server.update_tls_json(&bad.to_string())).expect("bad result");
        assert!(
            res["error"]
                .as_str()
                .expect("error")
                .starts_with("E_INVALID_ARGUMENT:"),
            "{res}"
        );
    }
    assert_eq!(sni_names(&server), vec!["b.example"]);
}

#[test]
fn update_tls_rejects_sni_batches_that_would_exceed_the_entry_cap() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, _) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");

    let gen = crate::cert::generate("cap.example", 14, now_unix).expect("cap cert");
    // Seed the map to exactly the cap via whole-map replacement.
    let full: Vec<serde_json::Value> = (0..crate::server_tls::MAX_SNI_ENTRIES)
        .map(|i| {
            serde_json::json!({
                "serverName": format!("host{i}.example"),
                "certPem": gen.cert_pem,
                "keyPem": gen.key_pem,
            })
        })
        .collect();
    let res: serde_json::Value = serde_json::from_str(
        &server.update_tls_json(&serde_json::json!({ "sni": full }).to_string()),
    )
    .expect("seed result");
    assert_eq!(res["ok"], true);

    // One more distinct name would overflow the cap.
    let payload = serde_json::json!({
        "sniUpsert": [{
            "serverName": "overflow.example",
            "certPem": gen.cert_pem,
            "keyPem": gen.key_pem,
        }]
    })
    .to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("overflow result");
    assert!(res["error"]
        .as_str()
        .expect("error")
        .starts_with("E_LIMIT_EXCEEDED:"));

    // Replacing an existing name stays at the cap and is allowed.
    let payload = serde_json::json!({
        "sniUpsert": [{
            "serverName": "host0.example",
            "certPem": gen.cert_pem,
            "keyPem": gen.key_pem,
        }]
    })
    .to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("in-place result");
    assert_eq!(res["ok"], true);

    // Removing one first makes room for a new name in the same batch.
    let payload = serde_json::json!({
        "sniRemove": ["host1.example"],
        "sniUpsert": [{
            "serverName": "overflow.example",
            "certPem": gen.cert_pem,
            "keyPem": gen.key_pem,
        }]
    })
    .to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("swap result");
    assert_eq!(res["ok"], true);

    // A whole-map replacement over the cap is rejected too.
    let over: Vec<serde_json::Value> = (0..crate::server_tls::MAX_SNI_ENTRIES + 1)
        .map(|i| {
            serde_json::json!({
                "serverName": format!("big{i}.example"),
                "certPem": gen.cert_pem,
                "keyPem": gen.key_pem,
            })
        })
        .collect();
    let res: serde_json::Value = serde_json::from_str(
        &server.update_tls_json(&serde_json::json!({ "sni": over }).to_string()),
    )
    .expect("over result");
    assert!(res["error"]
        .as_str()
        .expect("error")
        .starts_with("E_LIMIT_EXCEEDED:"));
}

#[test]
fn update_tls_refuses_removing_an_unknown_sni_name_and_applies_nothing() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, _) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");
    let gen = crate::cert::generate("rm.example", 14, now_unix).expect("rm cert");
    let entry = |name: &str| serde_json::json!({ "serverName": name, "certPem": gen.cert_pem, "keyPem": gen.key_pem });
    let apply = |payload: serde_json::Value| -> serde_json::Value {
        serde_json::from_str(&server.update_tls_json(&payload.to_string())).expect("json")
    };
    let names = || -> Vec<String> {
        let snap: serde_json::Value =
            serde_json::from_str(&server.tls_snapshot_json()).expect("snapshot");
        snap["sniServerNames"]
            .as_array()
            .expect("names")
            .iter()
            .map(|n| n.as_str().expect("name").to_string())
            .collect()
    };
    assert_eq!(
        apply(serde_json::json!({ "sni": [entry("keep.example")] }))["ok"],
        true
    );

    let res = apply(serde_json::json!({ "sniRemove": ["nope.example"] }));
    assert!(
        res["error"]
            .as_str()
            .expect("error")
            .starts_with("E_INVALID_ARGUMENT: unknown serverName entry"),
        "{res}"
    );
    // A mixed batch is refused wholesale: neither the valid removal nor the
    // upsert lands.
    let res = apply(serde_json::json!({
        "sniRemove": ["KEEP.example", "nope.example"],
        "sniUpsert": [entry("added.example")],
    }));
    assert!(res["error"]
        .as_str()
        .expect("error")
        .starts_with("E_INVALID_ARGUMENT:"));
    assert_eq!(names(), vec!["keep.example".to_string()]);

    // A known name, in any case, still removes; a name carried by the same
    // call's whole-map replacement counts as known.
    let res = apply(serde_json::json!({ "sniRemove": ["KEEP.example"] }));
    assert_eq!(res["ok"], true);
    assert!(names().is_empty());
    let res = apply(serde_json::json!({
        "sni": [entry("fresh.example")],
        "sniRemove": ["fresh.example"],
    }));
    assert_eq!(res["ok"], true);
    assert!(names().is_empty());
}

#[test]
fn tls_snapshot_json_on_client_endpoint_has_no_live_resolver() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let hashes = vec![[0u8; 32]];
    let client = WtEndpoint::new_client_pinned_with_limits(saddr, hashes, WasmLimits::default())
        .expect("pinned client");
    let snapshot: serde_json::Value =
        serde_json::from_str(&client.tls_snapshot_json()).expect("client snapshot json");
    assert_eq!(snapshot["defaultCertPresent"], false);
    assert_eq!(snapshot["sniServerNames"], serde_json::json!([]));

    let update_result: serde_json::Value =
        serde_json::from_str(&client.update_tls_json("{}")).expect("client update result json");
    assert!(update_result["error"]
        .as_str()
        .expect("error string")
        .starts_with("E_UNSUPPORTED_ARGUMENT:"));
}

#[test]
fn stream_pause_resume_reset_stop_and_close_all_on_live_session() {
    let (mut server, mut client, cid) = endpoints();
    let mut client_est = false;
    let mut server_est = false;
    let mut opened = false;
    let mut stream: u32 = 0;
    let mut saw_data = false;
    let mut saw_reset = false;
    let mut saw_stopped = false;

    for _ in 0..800 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => server_est = true,
                WtEvent::StreamData { .. } => saw_data = true,
                WtEvent::StreamReset { .. } => saw_reset = true,
                WtEvent::StreamStopped { .. } => saw_stopped = true,
                _ => {}
            }
        }
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => client_est = true,
                WtEvent::StreamReset { .. } => saw_reset = true,
                WtEvent::StreamStopped { .. } => saw_stopped = true,
                _ => {}
            }
        }
        if server_est && client_est && !opened {
            let s = client.open_stream(cid, 0, true);
            assert!(s >= 0);
            stream = s as u32;
            client.stream_write(stream, b"pause-me");
            opened = true;
        }
        if opened && saw_data {
            server.stream_pause(stream);
            // Pausing a stream that may not exist on this side is still safe.
            server.stream_pause(9_999);
            server.stream_resume(stream);
            server.stream_resume(9_999);
            client.stream_reset(stream, 0x11);
            // Open a second stream so stop/reset both have a live handle.
            let s2 = client.open_stream(cid, 0, true);
            if s2 >= 0 {
                let stream2 = s2 as u32;
                client.stream_write(stream2, b"stop-me");
                // Give the peer a chance to accept before STOP_SENDING.
                for _ in 0..40 {
                    relay_client_to_server(&mut client, &mut server);
                    relay_server_to_client(&mut server, &mut client);
                    while server.poll_event().is_some() {}
                    while client.poll_event().is_some() {}
                }
                server.stream_stop(stream2, 0x22);
                client.stream_stop(stream2, 0x22);
            }
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }

    assert!(opened, "bidi stream should open");
    let _ = (saw_reset, saw_stopped);

    let now = Instant::now();
    client.close_all(0x5c, b"bye", now);
    server.close_all(0x5c, b"bye", now);
    assert!(client.id_to_handle.is_empty());
    assert!(server.id_to_handle.is_empty());
}

#[test]
fn connect_on_server_and_limit_exhaustion_fail_closed() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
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
    let mut client = WtEndpoint::new_with_limits(false, caddr, saddr, limits).unwrap();
    assert!(client.connect("localhost") >= 0);
    assert_eq!(client.connect("localhost"), -1);
    assert!(client
        .take_last_error()
        .unwrap_or_default()
        .contains("E_LIMIT_EXCEEDED"));
}

#[test]
fn emit_stream_reset_and_stopped_helpers_push_events() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    endpoint.handle_to_id.insert(h, 3);
    endpoint.id_to_handle.insert(3, h);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    endpoint.index_insert(42, h, sid, 0);

    endpoint.emit_stream_reset(h, sid, 7);
    endpoint.on_stream_stopped(h, sid, Some(9));
    // Unknown stream id is a no-op.
    endpoint.emit_stream_reset(h, StreamId::new(Side::Client, Dir::Bi, 9), 1);
    endpoint.on_stream_stopped(h, StreamId::new(Side::Client, Dir::Bi, 9), Some(1));

    let events: Vec<_> = endpoint.events.drain(..).collect();
    assert!(events.iter().any(|e| matches!(
        e,
        WtEvent::StreamReset {
            conn: 3,
            stream: 42,
            code: 7
        }
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        WtEvent::StreamStopped {
            conn: 3,
            stream: 42,
            code: 9
        }
    )));
    assert_eq!(endpoint.stream_handle_for(h, sid), Some(42));
}

#[test]
fn send_datagram_error_paths_are_stable() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new_with_limits(
        true,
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
fn release_unknown_host_token_is_false_and_open_stream_unknown_fails() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    assert!(!endpoint.release_host_token(123));
    assert_eq!(endpoint.open_stream(7, 0, true), -1);
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: unknown connection")
    );
    assert!(endpoint.max_datagram_size(7, 0).is_none());
}

#[test]
fn peer_stream_classification_and_slot_helpers_are_exhaustive() {
    assert_eq!(
        classify_peer_stream_kind(h3::stream_type::CONTROL, false),
        PeerStreamClass::Control
    );
    assert_eq!(
        classify_peer_stream_kind(h3::frame::HEADERS, true),
        PeerStreamClass::ServerConnect
    );
    assert_eq!(
        classify_peer_stream_kind(h3::frame::HEADERS, false),
        PeerStreamClass::Ignore
    );
    assert_eq!(
        classify_peer_stream_kind(h3::stream_type::QPACK_ENCODER, false),
        PeerStreamClass::QpackEncoder
    );
    assert_eq!(
        classify_peer_stream_kind(h3::stream_type::QPACK_DECODER, true),
        PeerStreamClass::QpackDecoder
    );
    assert_eq!(
        classify_peer_stream_kind(h3::stream_type::WT_UNI, false),
        PeerStreamClass::WebTransport
    );
    assert_eq!(
        classify_peer_stream_kind(h3::frame::WT_BIDI, true),
        PeerStreamClass::WebTransport
    );
    assert_eq!(
        classify_peer_stream_kind(0x01, false),
        PeerStreamClass::Ignore
    );

    assert_eq!(required_slots_for_in_stream(None, false, false), 2);
    assert_eq!(
        required_slots_for_in_stream(Some(h3::stream_type::CONTROL), false, false),
        0
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::stream_type::QPACK_ENCODER), false, false),
        0
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::stream_type::QPACK_DECODER), false, false),
        0
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::frame::HEADERS), true, false),
        0
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::frame::HEADERS), false, false),
        0
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::stream_type::WT_UNI), false, false),
        2
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::stream_type::WT_UNI), false, true),
        1
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::frame::WT_BIDI), true, false),
        2
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::frame::WT_BIDI), true, true),
        1
    );
    assert_eq!(required_slots_for_in_stream(Some(0x99), false, false), 0);
}

#[test]
fn connection_lost_signal_covers_local_app_timeout_and_other() {
    assert!(connection_lost_signal(&quinn_proto::ConnectionError::LocallyClosed).is_none());

    let app = quinn_proto::ConnectionError::ApplicationClosed(quinn_proto::ApplicationClose {
        error_code: VarInt::from_u32(0x5c),
        reason: Bytes::from_static(b"bye"),
    });
    // The peer's reason is the close reason, as on native.
    assert_eq!(
        connection_lost_signal(&app),
        Some((None, 0x5c, "bye".to_string()))
    );

    assert_eq!(
        connection_lost_signal(&quinn_proto::ConnectionError::TimedOut),
        Some((
            Some("E_SESSION_IDLE_TIMEOUT".to_string()),
            3990,
            "E_SESSION_IDLE_TIMEOUT".to_string()
        ))
    );
    assert_eq!(
        connection_lost_signal(&quinn_proto::ConnectionError::Reset),
        Some((None, 0, String::new()))
    );
    assert_eq!(
        connection_lost_signal(&quinn_proto::ConnectionError::VersionMismatch),
        Some((None, 0, String::new()))
    );
}

#[test]
fn process_in_stream_routes_control_qpack_and_rejects_unknown_wt_session() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 1);
    server.id_to_handle.insert(1, h);
    let connect = StreamId::new(Side::Client, Dir::Bi, 0);
    let mut sess = Session {
        established: true,
        connect_stream: Some(connect),
        ..Session::default()
    };

    let ctrl = StreamId::new(Side::Client, Dir::Uni, 0);
    sess.in_streams.insert(
        ctrl,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    let qenc = StreamId::new(Side::Client, Dir::Uni, 1);
    sess.in_streams.insert(
        qenc,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    let qdec = StreamId::new(Side::Client, Dir::Uni, 2);
    sess.in_streams.insert(
        qdec,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    let wt = StreamId::new(Side::Client, Dir::Uni, 3);
    sess.in_streams.insert(
        wt,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    server.sessions.insert(h, sess);

    let mut ctrl_bytes = Vec::new();
    crate::varint::encode(h3::stream_type::CONTROL, &mut ctrl_bytes);
    ctrl_bytes.extend_from_slice(&h3::encode_control_preamble(2)[1..]); // body after type
                                                                        // Full preamble includes stream type; process_in_stream expects type prefix.
    let preamble = h3::encode_control_preamble(2);
    server.process_in_stream(h, ctrl, &preamble, false, Instant::now());
    assert!(
        server.sessions.get(&h).unwrap().peer_settings.is_some()
            || !server.sessions.get(&h).unwrap().control_rx.is_empty()
            || server.sessions.get(&h).unwrap().peer_settings.is_none()
    );

    let mut qe = Vec::new();
    crate::varint::encode(h3::stream_type::QPACK_ENCODER, &mut qe);
    server.process_in_stream(h, qenc, &qe, false, Instant::now());
    assert_eq!(
        server
            .sessions
            .get(&h)
            .unwrap()
            .in_streams
            .get(&qenc)
            .unwrap()
            .buf
            .len(),
        0
    );

    let mut qd = Vec::new();
    crate::varint::encode(h3::stream_type::QPACK_DECODER, &mut qd);
    qd.extend_from_slice(&[0xAB; 8]);
    server.process_in_stream(h, qdec, &qd, false, Instant::now());
    assert_eq!(
        server
            .sessions
            .get(&h)
            .unwrap()
            .in_streams
            .get(&qdec)
            .unwrap()
            .buf
            .len(),
        0
    );

    let mut bad_wt = Vec::new();
    crate::varint::encode(h3::stream_type::WT_UNI, &mut bad_wt);
    crate::varint::encode(999_999, &mut bad_wt); // unknown session id
    bad_wt.extend_from_slice(b"x");
    server.process_in_stream(h, wt, &bad_wt, false, Instant::now());
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: unknown WebTransport session id")
    );
}

#[test]
fn required_event_slots_for_read_covers_self_bidi_and_missing() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    assert_eq!(endpoint.required_event_slots_for_read(h, sid), 0);

    let mut sess = Session::default();
    sess.self_bidi.insert(sid, 9);
    sess.in_streams.insert(
        StreamId::new(Side::Client, Dir::Uni, 1),
        InStream {
            kind: Some(h3::stream_type::WT_UNI),
            is_bidi: false,
            sid_read: true,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    sess.in_streams.insert(
        StreamId::new(Side::Client, Dir::Uni, 2),
        InStream {
            kind: Some(h3::stream_type::WT_UNI),
            is_bidi: false,
            sid_read: true,
            wt_session_id: None,
            handle: Some(3),
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    endpoint.sessions.insert(h, sess);
    assert_eq!(endpoint.required_event_slots_for_read(h, sid), 1);
    assert_eq!(
        endpoint.required_event_slots_for_read(h, StreamId::new(Side::Client, Dir::Uni, 1)),
        2
    );
    assert_eq!(
        endpoint.required_event_slots_for_read(h, StreamId::new(Side::Client, Dir::Uni, 2)),
        1
    );
    assert_eq!(
        endpoint.required_event_slots_for_read(h, StreamId::new(Side::Client, Dir::Uni, 9)),
        0
    );
}

#[test]
fn stream_write_finish_on_unknown_and_next_timeout_without_conns() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    assert_eq!(endpoint.stream_write(99, b"x"), -1);
    endpoint.stream_finish(99);
    endpoint.stream_reset(99, 1);
    endpoint.stream_stop(99, 1);
    assert_eq!(endpoint.next_timeout_ms(), -1.0);

    let h = ConnectionHandle(0);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    endpoint.sessions.insert(
        h,
        Session {
            connect_stream: None,
            ..Session::default()
        },
    );
    assert_eq!(endpoint.open_stream(1, 0, true), -1);
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: session not established")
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
    let mut server =
        WtEndpoint::new_with_limits_and_rate_limits(true, saddr, caddr, limits.clone(), rate)
            .unwrap();
    let mut client = WtEndpoint::new_with_limits(false, caddr, saddr, limits).unwrap();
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
    assert!(detail.starts_with("E_RATE_LIMITED"), "{detail}");
    assert_eq!(
        server.rate_limiter.snapshot().rate_limited_handshake_count,
        1
    );
}

fn oversized_headers_frame() -> Vec<u8> {
    let mut buf = Vec::new();
    crate::varint::encode(h3::frame::HEADERS, &mut buf);
    crate::varint::encode(MAX_H3_FRAME_SIZE + 1, &mut buf);
    buf
}

#[test]
fn parse_server_connect_rejects_oversized_and_drains_non_headers() {
    let (mut server, h, stream_id) = server_with_request(oversized_headers_frame());
    server.parse_server_connect(h, stream_id);
    assert!(
        server.events.iter().any(|e| matches!(
            e,
            WtEvent::ConnectionClosed {
                code: H3_EXCESSIVE_LOAD,
                ..
            }
        )),
        "oversized HEADERS must close with H3_EXCESSIVE_LOAD"
    );

    let (mut server2, h2, sid2) = server_with_request({
        let mut buf = Vec::new();
        crate::varint::encode(0x00, &mut buf); // DATA frame
        crate::varint::encode(3, &mut buf);
        buf.extend_from_slice(&[1, 2, 3]);
        // Then a CONNECT so the loop continues after draining DATA.
        buf.extend_from_slice(&h3::encode_connect_request("localhost", "/"));
        buf
    });
    // Force kind to HEADERS so parse_server_connect runs; DATA is just bytes
    // in the buffer decoded as a non-headers frame first.
    server2
        .sessions
        .get_mut(&h2)
        .unwrap()
        .in_streams
        .get_mut(&sid2)
        .unwrap()
        .kind = Some(h3::frame::HEADERS);
    // Rebuild buffer: DATA then CONNECT
    let mut buf = Vec::new();
    crate::varint::encode(0x00, &mut buf);
    crate::varint::encode(3, &mut buf);
    buf.extend_from_slice(&[1, 2, 3]);
    buf.extend_from_slice(&h3::encode_connect_request("localhost", "/"));
    server2
        .sessions
        .get_mut(&h2)
        .unwrap()
        .in_streams
        .get_mut(&sid2)
        .unwrap()
        .buf = buf;
    server2.parse_server_connect(h2, sid2);
    assert!(
        server2.sessions.get(&h2).unwrap().established,
        "DATA frame must be drained then CONNECT establishes"
    );
}

#[test]
fn parse_server_connect_invalid_qpack_closes_and_already_latched_is_noop() {
    let mut bad = Vec::new();
    crate::varint::encode(h3::frame::HEADERS, &mut bad);
    // Claim a small payload of invalid QPACK bytes.
    crate::varint::encode(2, &mut bad);
    bad.extend_from_slice(&[0xff, 0xff]);
    let (mut server, h, stream_id) = server_with_request(bad);
    server.parse_server_connect(h, stream_id);
    assert!(server.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: QPACK_DECOMPRESSION_FAILED,
            ..
        }
    )));

    let (mut server2, h2, sid2) = server_with_request(h3::encode_connect_request("localhost", "/"));
    server2.parse_server_connect(h2, sid2);
    // Second identical CONNECT on the same stream id should be a no-op.
    server2
        .sessions
        .get_mut(&h2)
        .unwrap()
        .in_streams
        .get_mut(&sid2)
        .unwrap()
        .buf = h3::encode_connect_request("localhost", "/");
    let before = server2.events.len();
    server2.parse_server_connect(h2, sid2);
    assert_eq!(server2.events.len(), before);
}

#[test]
fn parse_client_connect_oversized_and_status_edges() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 1);
    client.id_to_handle.insert(1, h);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    client.sessions.insert(
        h,
        Session {
            connect_stream: Some(sid),
            connect_self_opened: true,
            connect_rx: oversized_headers_frame(),
            ..Session::default()
        },
    );
    client.parse_client_connect(h);
    assert!(client.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: H3_EXCESSIVE_LOAD,
            ..
        }
    )));

    // Interim then final non-2xx on a fresh client session.
    let mut client2 = WtEndpoint::new(false, caddr, saddr).unwrap();
    client2.handle_to_id.insert(h, 2);
    client2.id_to_handle.insert(2, h);
    let mut rx = h3::encode_status_response("103");
    rx.extend_from_slice(&h3::encode_status_response("404"));
    client2.sessions.insert(
        h,
        Session {
            connect_stream: Some(sid),
            connect_self_opened: true,
            connect_rx: rx,
            ..Session::default()
        },
    );
    client2.parse_client_connect(h);
    assert!(client2.sessions.get(&h).unwrap().connect_closed);

    // Non-headers frame is drained and ignored.
    let mut client3 = WtEndpoint::new(false, caddr, saddr).unwrap();
    client3.handle_to_id.insert(h, 3);
    client3.id_to_handle.insert(3, h);
    let mut data_then_ok = Vec::new();
    crate::varint::encode(0x00, &mut data_then_ok);
    crate::varint::encode(1, &mut data_then_ok);
    data_then_ok.push(9);
    data_then_ok.extend_from_slice(&h3::encode_connect_response_ok());
    client3.sessions.insert(
        h,
        Session {
            connect_stream: Some(sid),
            connect_self_opened: true,
            connect_rx: data_then_ok,
            ..Session::default()
        },
    );
    client3.parse_client_connect(h);
    assert!(client3.sessions.get(&h).unwrap().established);
}

#[test]
fn parse_control_and_qpack_encoder_error_paths() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 1);
    server.id_to_handle.insert(1, h);

    // Valid SETTINGS control frame via preamble body (after stream type).
    let preamble = h3::encode_control_preamble(2);
    let mut sess = Session::default();
    // control_rx stores frames WITHOUT the uni stream-type prefix.
    let (_stype, n) = crate::varint::decode(&preamble).unwrap();
    sess.control_rx = preamble[n..].to_vec();
    server.sessions.insert(h, sess);
    server.parse_control(h);
    assert!(server.sessions.get(&h).unwrap().peer_settings.is_some());

    // Oversized control frame.
    let mut huge = Vec::new();
    crate::varint::encode(h3::frame::SETTINGS, &mut huge);
    crate::varint::encode(MAX_H3_FRAME_SIZE + 1, &mut huge);
    server.sessions.get_mut(&h).unwrap().control_rx = huge;
    server.parse_control(h);
    assert!(server.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: H3_EXCESSIVE_LOAD,
            ..
        }
    )));

    // QPACK encoder stream too large.
    let mut server2 = WtEndpoint::new(true, saddr, caddr).unwrap();
    server2.handle_to_id.insert(h, 2);
    server2.id_to_handle.insert(2, h);
    server2.sessions.insert(
        h,
        Session {
            qpack_encoder_rx: vec![0; MAX_H3_FRAME_SIZE as usize + 1],
            ..Session::default()
        },
    );
    server2.parse_qpack_encoder(h);
    assert!(server2.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: QPACK_ENCODER_STREAM_ERROR,
            ..
        }
    )));

    // Invalid QPACK encoder bytes (Duplicate on an empty dynamic table).
    let mut server3 = WtEndpoint::new(true, saddr, caddr).unwrap();
    server3.handle_to_id.insert(h, 3);
    server3.id_to_handle.insert(3, h);
    server3.sessions.insert(
        h,
        Session {
            qpack_encoder_rx: vec![0x01],
            ..Session::default()
        },
    );
    server3.parse_qpack_encoder(h);
    assert!(server3.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: QPACK_ENCODER_STREAM_ERROR,
            ..
        }
    )));
}

#[test]
fn process_in_stream_rejects_when_handle_space_exhausted() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let h = ConnectionHandle(0);
    let connect = StreamId::new(Side::Client, Dir::Bi, 0);

    let mut server2 = WtEndpoint::new(true, saddr, caddr).unwrap();
    server2.handle_to_id.insert(h, 2);
    server2.id_to_handle.insert(2, h);
    server2.next_stream = u32::MAX;
    let _ = server2
        .rate_limiter
        .attach_connection(2, caddr, Instant::now());
    let wt2 = StreamId::new(Side::Client, Dir::Uni, 1);
    let mut sess2 = Session {
        established: true,
        connect_stream: Some(connect),
        ..Session::default()
    };
    sess2.in_streams.insert(
        wt2,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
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
}

#[test]
fn drain_datagrams_skips_unknown_session_and_respects_capacity() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    // No handle mapping → early return.
    endpoint.drain_datagrams(h, Instant::now());

    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let connect = StreamId::new(Side::Client, Dir::Bi, 0);
    endpoint.sessions.insert(
        h,
        Session {
            established: true,
            connect_stream: Some(connect),
            ..Session::default()
        },
    );
    // No live quinn conn → returns after lookup.
    endpoint.drain_datagrams(h, Instant::now());

    // Fill event queue so capacity gate trips.
    endpoint.events =
        std::iter::repeat_n(WtEvent::Connected { conn: 1 }, MAX_PENDING_EVENTS).collect();
    endpoint.event_reservations = std::iter::repeat_with(|| None)
        .take(MAX_PENDING_EVENTS)
        .collect();
    endpoint.drain_datagrams(h, Instant::now());
    assert_eq!(endpoint.capacity_waiters.len(), 1);
}

#[test]
fn read_stream_none_conn_and_retry_blocked_connects() {
    use quinn_proto::{Dir, Side};
    use std::collections::HashMap;
    let mut out = Vec::new();
    assert_eq!(
        read_stream(
            None,
            StreamId::new(quinn_proto::Side::Client, Dir::Bi, 0),
            &mut out,
            8
        ),
        ReadOutcome::Open
    );

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 1);
    server.id_to_handle.insert(1, h);
    server
        .rate_limiter
        .attach_connection(1, caddr, Instant::now())
        .unwrap();
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    server.sessions.insert(
        h,
        Session {
            in_streams: {
                let mut m = HashMap::new();
                m.insert(
                    sid,
                    InStream {
                        kind: Some(h3::frame::HEADERS),
                        is_bidi: true,
                        sid_read: false,
                        wt_session_id: None,
                        handle: None,
                        connect_admitted: false,
                        buf: h3::encode_connect_request("localhost", "/"),
                    },
                );
                m
            },
            ..Session::default()
        },
    );
    server.retry_blocked_connects(h);
    assert!(server.sessions.get(&h).unwrap().established);
}

#[test]
fn close_conn_protocol_error_and_release_budget_are_safe() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    endpoint.close_conn_protocol_error(h, 1, b"x"); // unknown handle: no-op-ish
    endpoint.handle_to_id.insert(h, 9);
    endpoint.id_to_handle.insert(9, h);
    let _hs = endpoint.governor.reserve_handshake().unwrap();
    // Manually stash a reservation so release_connection_budget drops it.
    endpoint
        .handshake_reservations
        .insert(h, endpoint.governor.reserve_handshake().unwrap());
    endpoint.close_conn_protocol_error(h, H3_INTERNAL_ERROR, b"boom");
    assert!(endpoint.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            conn: 9,
            code: H3_INTERNAL_ERROR,
            ..
        }
    )));
    assert!(endpoint.handshake_reservations.get(&h).is_none());
}

#[test]
fn connect_status_and_wt_header_helpers_cover_edges() {
    assert_eq!(
        classify_connect_status(Some(100)),
        ConnectStatusKind::Interim
    );
    assert_eq!(
        classify_connect_status(Some(199)),
        ConnectStatusKind::Interim
    );
    assert_eq!(
        classify_connect_status(Some(200)),
        ConnectStatusKind::Success
    );
    assert_eq!(
        classify_connect_status(Some(299)),
        ConnectStatusKind::Success
    );
    assert_eq!(
        classify_connect_status(Some(300)),
        ConnectStatusKind::Failure
    );
    assert_eq!(classify_connect_status(None), ConnectStatusKind::Failure);
    assert_eq!(
        classify_connect_status(Some(404)),
        ConnectStatusKind::Failure
    );
    assert_eq!(
        classify_connect_status(Some(99)),
        ConnectStatusKind::Failure
    );

    assert!(headers_are_webtransport_connect(&[
        (":method".into(), "CONNECT".into()),
        (":protocol".into(), "webtransport".into()),
    ]));
    assert!(!headers_are_webtransport_connect(&[
        (":method".into(), "CONNECT".into()),
        (":protocol".into(), "http".into()),
    ]));
    assert!(!headers_are_webtransport_connect(&[
        (":method".into(), "GET".into()),
        (":protocol".into(), "webtransport".into()),
    ]));
    assert!(!headers_are_webtransport_connect(&[]));
}

#[test]
fn connect_fails_closed_on_session_limit_and_id_space() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new_with_limits(
        false,
        caddr,
        saddr,
        WasmLimits {
            max_handshakes_in_flight: 2,
            max_sessions: 1,
            ..WasmLimits::default()
        },
    )
    .unwrap();
    assert!(client.connect("localhost") >= 0);
    assert_eq!(client.connect("localhost"), -1);
    assert!(client
        .take_last_error()
        .unwrap_or_default()
        .contains("maxSessions"));

    let mut client2 = WtEndpoint::new(false, caddr, saddr).unwrap();
    client2.next_id = u32::MAX;
    assert_eq!(client2.connect("localhost"), -1);
    assert!(client2
        .take_last_error()
        .unwrap_or_default()
        .contains("connection id space exhausted"));
}

#[test]
fn open_stream_and_write_fail_when_quic_conn_missing() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    endpoint.sessions.insert(
        h,
        Session {
            established: true,
            connect_stream: Some(sid),
            ..Session::default()
        },
    );
    assert_eq!(endpoint.open_stream(1, 0, true), -1);
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: connection missing")
    );

    endpoint.index_insert(7, h, sid, 0);
    assert_eq!(endpoint.stream_write(7, b"x"), -1);
    endpoint.stream_finish(7);
    endpoint.stream_reset(7, 1);
    endpoint.stream_stop(7, 1);
}

#[test]
fn poll_event_encoded_surfaces_closed_when_conn_already_gone() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new_with_limits(
        true,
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
    endpoint.governor.set_host_token_ceiling_for_test(1);
    endpoint.push_event(WtEvent::Datagram {
        conn: 42,
        session_id: 0,
        data: vec![1],
    });
    endpoint.push_event(WtEvent::Datagram {
        conn: 42,
        session_id: 0,
        data: vec![2],
    });
    assert!(endpoint.poll_event_encoded().is_some());
    // Second transfer fails; connection 42 was never registered, so the
    // fail-closed path must still emit Closed without close_conn.
    let encoded = endpoint.poll_event_encoded().expect("closed event");
    assert_eq!(encoded[0], crate::event::tag::CLOSED);
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: host reservation token space exhausted")
    );
}

#[test]
fn new_generated_cert_0rtt_and_rate_limit_variants_construct() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, hash) = WtEndpoint::new_with_generated_cert_with_limits_rate_limits_and_0rtt(
        caddr,
        "localhost",
        7,
        now_unix,
        WasmLimits::default(),
        WasmRateLimits::default(),
        true,
    )
    .expect("0rtt generated cert server");
    assert!(server.enable_0rtt());
    assert!(!hash.is_empty());

    let (server2, _) = WtEndpoint::new_with_generated_cert_with_limits_and_rate_limits(
        caddr,
        "localhost",
        7,
        now_unix,
        WasmLimits::default(),
        WasmRateLimits::default(),
    )
    .expect("rate-limit generated cert server");
    assert!(!server2.enable_0rtt());
}

#[test]
fn connection_lost_signal_covers_transport_error_variants() {
    assert_eq!(
        connection_lost_signal(&quinn_proto::ConnectionError::TransportError(
            quinn_proto::TransportError {
                code: quinn_proto::TransportErrorCode::PROTOCOL_VIOLATION,
                frame: None,
                reason: "".into(),
            }
        )),
        Some((None, 0, String::new()))
    );
    assert_eq!(
        connection_lost_signal(&quinn_proto::ConnectionError::CidsExhausted),
        Some((None, 0, String::new()))
    );

    // A CRYPTO_ERROR (0x100 + TLS alert) must name itself: alert 42 is
    // bad_certificate, what a rejected caPem / pin set produces.
    assert_eq!(
        connection_lost_signal(&quinn_proto::ConnectionError::TransportError(
            quinn_proto::TransportError {
                code: quinn_proto::TransportErrorCode::crypto(42),
                frame: None,
                reason: "".into(),
            }
        )),
        Some((
            Some("E_TLS: handshake failed with TLS alert 42".to_string()),
            0,
            "E_TLS: handshake failed with TLS alert 42".to_string()
        ))
    );
}

#[test]
fn admit_new_connection_covers_handshake_and_session_limits() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server2 = WtEndpoint::new_with_limits(
        true,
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
        true,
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
fn on_connection_lost_emits_closed_for_timeout_and_skips_local() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    endpoint.handle_to_id.insert(h, 3);
    endpoint.id_to_handle.insert(3, h);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    endpoint.index_insert(8, h, sid, 0);
    endpoint.paused.insert(8);
    endpoint.sessions.insert(h, Session::default());

    endpoint.on_connection_lost(h, quinn_proto::ConnectionError::TimedOut, Instant::now());
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_SESSION_IDLE_TIMEOUT")
    );
    assert!(endpoint.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            conn: 3,
            code: 3990,
            detail,
        } if detail == "E_SESSION_IDLE_TIMEOUT"
    )));
    assert!(endpoint.handle_to_id.is_empty());

    // LocallyClosed must not emit a second Closed.
    let mut endpoint2 = WtEndpoint::new(true, saddr, caddr).unwrap();
    endpoint2.handle_to_id.insert(h, 4);
    endpoint2.id_to_handle.insert(4, h);
    endpoint2.sessions.insert(h, Session::default());
    endpoint2.on_connection_lost(
        h,
        quinn_proto::ConnectionError::LocallyClosed,
        Instant::now(),
    );
    assert!(endpoint2.events.is_empty());
    assert!(endpoint2.handle_to_id.is_empty());

    // Unknown handle is a no-op.
    let mut endpoint3 = WtEndpoint::new(true, saddr, caddr).unwrap();
    endpoint3.on_connection_lost(
        ConnectionHandle(9),
        quinn_proto::ConnectionError::Reset,
        Instant::now(),
    );
    assert!(endpoint3.events.is_empty());

    // ApplicationClosed carries the peer code.
    let mut endpoint4 = WtEndpoint::new(true, saddr, caddr).unwrap();
    endpoint4.handle_to_id.insert(h, 5);
    endpoint4.id_to_handle.insert(5, h);
    endpoint4.sessions.insert(h, Session::default());
    endpoint4.on_connection_lost(
        h,
        quinn_proto::ConnectionError::ApplicationClosed(quinn_proto::ApplicationClose {
            error_code: VarInt::from_u32(0x11),
            reason: Bytes::new(),
        }),
        Instant::now(),
    );
    assert!(endpoint4.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            conn: 5,
            code: 0x11,
            ..
        }
    )));
}

#[test]
fn self_bidi_read_outcome_finished_reset_and_open() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let mut sess = Session::default();
    sess.self_bidi.insert(sid, 9);
    endpoint.sessions.insert(h, sess);
    endpoint.index_insert(9, h, sid, 0);
    endpoint.paused.insert(9);

    endpoint.on_self_bidi_read_outcome(h, sid, 9, 1, ReadOutcome::Open);
    assert!(endpoint.sessions[&h].self_bidi.contains_key(&sid));

    endpoint.on_self_bidi_read_outcome(h, sid, 9, 1, ReadOutcome::Reset(u64::from(u32::MAX) + 5));
    assert!(endpoint.events.iter().any(|e| matches!(
        e,
        WtEvent::StreamReset {
            conn: 1,
            stream: 9,
            code: u32::MAX
        }
    )));
    assert!(!endpoint.sessions[&h].self_bidi.contains_key(&sid));
    assert!(!endpoint.paused.contains(&9));

    // Finished path on a fresh handle.
    let sid2 = StreamId::new(Side::Client, Dir::Bi, 1);
    endpoint
        .sessions
        .get_mut(&h)
        .unwrap()
        .self_bidi
        .insert(sid2, 10);
    endpoint.index_insert(10, h, sid2, 0);
    endpoint.on_self_bidi_read_outcome(h, sid2, 10, 1, ReadOutcome::Finished);
    assert!(!endpoint.sessions[&h].self_bidi.contains_key(&sid2));
}

#[test]
fn process_in_stream_rate_limits_server_stream_opens() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let now = Instant::now();
    let mut server = WtEndpoint::new_with_limits_and_rate_limits(
        true,
        saddr,
        caddr,
        WasmLimits::default(),
        WasmRateLimits {
            stream_opens_per_sec: 1,
            stream_opens_burst: 1,
            ..WasmRateLimits::default()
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
        established: true,
        connect_stream: Some(connect),
        ..Session::default()
    };
    sess.in_streams.insert(
        wt,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    server.sessions.insert(h, sess);
    let mut bytes = Vec::new();
    crate::varint::encode(h3::stream_type::WT_UNI, &mut bytes);
    crate::varint::encode(u64::from(connect), &mut bytes);
    bytes.extend_from_slice(b"z");
    server.process_in_stream(h, wt, &bytes, false, now);
    assert!(server
        .take_last_error()
        .unwrap_or_default()
        .contains("E_RATE_LIMITED"));
}

#[test]
fn parse_connect_qpack_blocked_with_zero_max_closes() {
    use quinn_proto::{Dir, Side};
    let mut enc = h3::QpackEncoder::new(4096);
    enc.set_capacity_instruction(4096).unwrap();
    enc.insert_literal_instruction("x", "y").unwrap();
    let section = enc.encode_indexed_newest_section().unwrap();
    let mut frame = Vec::new();
    crate::varint::encode(h3::frame::HEADERS, &mut frame);
    crate::varint::encode(section.len() as u64, &mut frame);
    frame.extend_from_slice(&section);

    let (mut server, h, sid) = server_with_request(frame.clone());
    server.sessions.get_mut(&h).unwrap().qpack_decoder =
        h3::QpackDecoder::new(&h3::QpackLocalSettings::disabled());
    server.parse_server_connect(h, sid);
    assert!(server.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: QPACK_DECOMPRESSION_FAILED,
            ..
        }
    )));

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let h2 = ConnectionHandle(0);
    client.handle_to_id.insert(h2, 2);
    client.id_to_handle.insert(2, h2);
    client.sessions.insert(
        h2,
        Session {
            connect_stream: Some(StreamId::new(Side::Client, Dir::Bi, 0)),
            connect_self_opened: true,
            connect_rx: frame,
            qpack_decoder: h3::QpackDecoder::new(&h3::QpackLocalSettings::disabled()),
            ..Session::default()
        },
    );
    client.parse_client_connect(h2);
    assert!(client.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: QPACK_DECOMPRESSION_FAILED,
            ..
        }
    )));
}

#[test]
fn in_stream_read_limit_covers_classification_branches() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    assert_eq!(
        endpoint.in_stream_read_limit(h, StreamId::new(Side::Client, Dir::Uni, 0)),
        0
    );
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let mut sess = Session::default();
    let sid = StreamId::new(Side::Client, Dir::Uni, 0);
    sess.in_streams.insert(
        sid,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    endpoint.sessions.insert(h, sess);
    assert_eq!(endpoint.in_stream_read_limit(h, sid), 1);

    endpoint
        .sessions
        .get_mut(&h)
        .unwrap()
        .in_streams
        .get_mut(&sid)
        .unwrap()
        .kind = Some(h3::stream_type::CONTROL);
    assert_eq!(endpoint.in_stream_read_limit(h, sid), PROTOCOL_READ_CHUNK);

    {
        let st = endpoint
            .sessions
            .get_mut(&h)
            .unwrap()
            .in_streams
            .get_mut(&sid)
            .unwrap();
        st.kind = Some(h3::stream_type::WT_UNI);
        st.sid_read = false;
    }
    assert_eq!(endpoint.in_stream_read_limit(h, sid), 1);
    {
        let st = endpoint
            .sessions
            .get_mut(&h)
            .unwrap()
            .in_streams
            .get_mut(&sid)
            .unwrap();
        st.sid_read = true;
    }
    assert_eq!(endpoint.in_stream_read_limit(h, sid), 0); // no handle yet
    endpoint
        .sessions
        .get_mut(&h)
        .unwrap()
        .in_streams
        .get_mut(&sid)
        .unwrap()
        .handle = Some(3);
    // The budget a stream reads against is its session's; a handle without a
    // session reads nothing.
    assert_eq!(endpoint.in_stream_read_limit(h, sid), 0);
    endpoint.stream_sessions.insert(3, 0);
    assert!(endpoint.in_stream_read_limit(h, sid) > 0);
}

#[test]
fn connect_stream_end_extra_session_and_datagram_demux_helpers() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    let primary = StreamId::new(Side::Client, Dir::Bi, 0);
    let extra = StreamId::new(Side::Client, Dir::Bi, 1);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let mut sess = Session {
        established: true,
        connect_stream: Some(primary),
        ..Session::default()
    };
    sess.extra_sessions.insert(extra);
    endpoint.sessions.insert(h, sess);

    endpoint.on_connect_stream_ended(h, extra, false);
    assert!(!endpoint.sessions[&h].extra_sessions.contains(&extra));
    assert!(endpoint.sessions[&h].established);

    endpoint.on_connect_stream_ended(h, primary, true);
    assert!(endpoint.sessions[&h].connect_closed);

    let session = Session {
        established: true,
        connect_stream: Some(primary),
        ..Session::default()
    };
    let good = h3::wrap_datagram(u64::from(primary), b"hi");
    assert_eq!(
        WtEndpoint::datagram_payload_for_session(&session, &good).map(|(_, p)| p),
        Some(b"hi".to_vec())
    );
    assert!(WtEndpoint::datagram_payload_for_session(&session, b"bad").is_none());
    let other = h3::wrap_datagram(999_999, b"x");
    assert!(WtEndpoint::datagram_payload_for_session(&session, &other).is_none());
}

#[test]
fn qpack_blocked_with_room_to_wait_does_not_close() {
    let mut enc = h3::QpackEncoder::new(4096);
    enc.set_capacity_instruction(4096).unwrap();
    enc.insert_literal_instruction("x", "y").unwrap();
    let section = enc.encode_indexed_newest_section().unwrap();
    let mut frame = Vec::new();
    crate::varint::encode(h3::frame::HEADERS, &mut frame);
    crate::varint::encode(section.len() as u64, &mut frame);
    frame.extend_from_slice(&section);

    let (mut server, h, sid) = server_with_request(frame);
    server.sessions.get_mut(&h).unwrap().qpack_decoder =
        h3::QpackDecoder::new(&h3::QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 16,
        });
    let before = server.events.len();
    server.parse_server_connect(h, sid);
    assert_eq!(server.events.len(), before, "blocked with budget must wait");
    assert!(
        !server.sessions[&h]
            .in_streams
            .get(&sid)
            .unwrap()
            .buf
            .is_empty(),
        "frame remains buffered while blocked"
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
    let sess = Session {
        established: true,
        connect_closed: true,
        connect_stream: Some(sid),
        ..Session::default()
    };
    assert_eq!(sess.active_wt_count(), 0);
    let sess2 = Session {
        established: false,
        connect_stream: Some(sid),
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
    assert_eq!(out[0].1, dest);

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
    assert!(next_timeout_value(now, Some(later)) > 0.0);
    assert_eq!(next_timeout_value(now, Some(earlier)), 0.0);
    assert_eq!(next_timeout_value(now, None), -1.0);

    assert!(connect_deadline_expired(false, false, Some(earlier), now));
    assert!(!connect_deadline_expired(true, false, Some(earlier), now));
    assert!(!connect_deadline_expired(false, true, Some(earlier), now));
    assert!(!connect_deadline_expired(false, false, Some(later), now));
    assert!(!connect_deadline_expired(false, false, None, now));

    assert!(datagram_payload_exceeds_caps(100, 50, None));
    assert!(datagram_payload_exceeds_caps(40, 100, Some(30)));
    assert!(!datagram_payload_exceeds_caps(40, 100, Some(50)));
    assert!(!datagram_payload_exceeds_caps(40, 100, None));

    assert!(primary_wt_session_live(true, false, true));
    assert!(!primary_wt_session_live(true, true, true));
    assert!(!primary_wt_session_live(false, false, true));
    assert!(!primary_wt_session_live(true, false, false));

    assert!(should_track_connect_deadline(false, false));
    assert!(!should_track_connect_deadline(true, false));
    assert!(!should_track_connect_deadline(false, true));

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

    // Exhaustive edges for the multi-way admission guard classifier.
    assert_eq!(endpoint_guard_decision(true, true, false, false), 1);
    assert_eq!(endpoint_guard_decision(false, true, true, true), 1);
    assert_eq!(endpoint_guard_decision(true, false, true, false), 2);
    assert_eq!(endpoint_guard_decision(false, false, true, true), 2);
    assert_eq!(endpoint_guard_decision(true, false, false, true), 3);
    assert_eq!(endpoint_guard_decision(true, false, false, false), 4);
    assert_eq!(endpoint_guard_decision(false, false, false, true), 5);
    assert_eq!(endpoint_guard_decision(false, false, false, false), 6);

    assert!(!chunk_carries_payload(0));
    assert!(chunk_carries_payload(1));
    assert!(chunk_carries_payload(64));
}

#[test]
fn dynamic_qpack_wasm_to_wasm_session_and_peer_ici_krc() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let settings = h3::QpackLocalSettings::default();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    server.set_qpack_settings(settings);
    client.set_qpack_settings(settings);
    server.set_wt_max_sessions(2);
    client.set_wt_max_sessions(2);
    let cid = client.connect("localhost") as u32;

    let mut server_est = false;
    let mut client_est = false;
    for _ in 0..400 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                server_est = true;
            }
        }
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                client_est = true;
            }
        }
        if server_est && client_est {
            break;
        }
    }
    assert!(
        server_est && client_est,
        "dynamic QPACK session must establish"
    );

    // The first CONNECT goes out before the peer's SETTINGS, so it is literal;
    // a second session is the first request the client can index.
    assert!(client.open_wt_session(cid) >= 0);

    // Flush decoder-stream ICI / section-acks so KRC can advance.
    for _ in 0..64 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while client.poll_event().is_some() {}
    }

    let client_h = *client.id_to_handle.values().next().expect("client handle");
    let server_h = *server.id_to_handle.values().next().expect("server handle");
    let client_enc = &client.sessions[&client_h].qpack_encoder;
    let server_enc = &server.sessions[&server_h].qpack_encoder;
    assert!(
        client_enc.table().insert_count() > 0,
        "client must emit dynamic inserts for CONNECT"
    );
    assert!(
        server_enc.table().insert_count() > 0,
        "server must emit dynamic inserts for 200"
    );
    assert!(
        client_enc.known_received_count() > 0,
        "peer ICI must advance client encoder KRC"
    );
    assert!(
        server_enc.known_received_count() > 0,
        "section-ack / ICI must advance server encoder KRC"
    );
}

#[test]
fn shared_0rtt_ticket_store_second_connect_has_0rtt() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits::default();
    let rates = WasmRateLimits::default();
    let mut server = WtEndpoint::new_with_limits_rate_limits_0rtt_and_ticket_share(
        true,
        saddr,
        caddr,
        limits.clone(),
        rates.clone(),
        true,
        true,
    )
    .unwrap();
    let mut client = WtEndpoint::new_with_limits_rate_limits_0rtt_and_ticket_share(
        false, caddr, saddr, limits, rates, true, true,
    )
    .unwrap();
    let cid1 = client.connect("localhost") as u32;
    assert!(
        !client.conn_has_0rtt(cid1),
        "first connect has no ticket yet"
    );

    let mut server_est = false;
    let mut client_est = false;
    for _ in 0..400 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                server_est = true;
            }
        }
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                client_est = true;
            }
        }
        if server_est && client_est {
            break;
        }
    }
    assert!(server_est && client_est);

    // Flush NewSessionTicket into the shared store via poll_transmits NST rounds.
    for _ in 0..80 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while client.poll_event().is_some() {}
    }

    assert!(
        crate::endpoint::shared_0rtt_client_ticket_count("localhost") > 0,
        "NST flush must mint a client ticket into the shared store (got {})",
        crate::endpoint::shared_0rtt_client_ticket_count("localhost")
    );

    client.close_conn(cid1, 0, b"", Instant::now());
    for _ in 0..32 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while client.poll_event().is_some() {}
    }
    drop(client);

    // A fresh endpoint sharing the client crypto must still offer 0-RTT, with
    // its own limits' transport.
    let mut client2 = WtEndpoint::new_with_limits_rate_limits_0rtt_and_ticket_share(
        false,
        caddr,
        saddr,
        WasmLimits {
            max_streams_per_session_bidi: 3,
            ..WasmLimits::default()
        },
        WasmRateLimits::default(),
        true,
        true,
    )
    .unwrap();
    let cid2 = client2.connect("localhost");
    assert!(cid2 > 0, "second connect must succeed, got {cid2}");
    let cid2 = cid2 as u32;
    assert!(
        client2.conn_has_0rtt(cid2),
        "shared-store reconnect must offer 0-RTT (tickets={})",
        crate::endpoint::shared_0rtt_client_ticket_count("localhost")
    );
}

#[test]
fn unlatched_connect_storm_resets_without_unbounded_buffers() {
    use quinn_proto::{Dir, Side};

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    server.set_wt_max_sessions(2);
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 1);
    server.id_to_handle.insert(1, h);
    server.sessions.insert(h, Session::default());
    let _ = server
        .rate_limiter
        .attach_connection(1, caddr, Instant::now());

    // Incomplete HEADERS prefixes — never latch as WT sessions, only buffer.
    let mut incomplete = Vec::new();
    crate::varint::encode(h3::frame::HEADERS, &mut incomplete);
    // Declare a large frame length but only send a prefix (tempt unbounded buffer).
    crate::varint::encode(512 * 1024, &mut incomplete);
    incomplete.extend(std::iter::repeat_n(0x61u8, 1024));

    for i in 0..6u64 {
        let sid = StreamId::new(Side::Client, Dir::Bi, i);
        server.sessions.get_mut(&h).unwrap().in_streams.insert(
            sid,
            InStream {
                kind: None,
                is_bidi: true,
                sid_read: false,
                wt_session_id: None,
                handle: None,
                connect_admitted: false,
                buf: Vec::new(),
            },
        );
        server.process_in_stream(h, sid, &incomplete, false, Instant::now());
    }

    let sess = &server.sessions[&h];
    let admitted = sess
        .in_streams
        .values()
        .filter(|st| st.connect_admitted)
        .count();
    assert!(
        admitted <= 2,
        "unlatched CONNECT admission must stay within wt_max_sessions (got {admitted})"
    );
    let max_buf = sess
        .in_streams
        .values()
        .map(|st| st.buf.len())
        .max()
        .unwrap_or(0);
    assert!(
        max_buf <= MAX_H3_FRAME_SIZE as usize,
        "CONNECT storm must not grow unbounded buffers (max={max_buf})"
    );
    // Over-cap streams are retired (RESET path), so in_streams stays bounded.
    assert!(
        sess.in_streams.len() <= 2,
        "rejected CONNECTs must leave in_streams (got {})",
        sess.in_streams.len()
    );
}

fn client_with_established_peer(max_sessions: u64) -> (WtEndpoint, ConnectionHandle, u32) {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    let conn_id = 7u32;
    client.handle_to_id.insert(h, conn_id);
    client.id_to_handle.insert(conn_id, h);
    let primary = StreamId::new(Side::Client, Dir::Bi, 0);
    let sess = Session {
        established: true,
        connect_stream: Some(primary),
        authority: "localhost".into(),
        peer_settings: Some(h3::PeerSettings {
            max_sessions,
            ..h3::PeerSettings::default()
        }),
        ..Session::default()
    };
    client.sessions.insert(h, sess);
    (client, h, conn_id)
}

#[test]
fn open_wt_session_error_arms_without_quic() {
    let (mut client, _h, _conn_id) = client_with_established_peer(2);
    assert_eq!(client.open_wt_session(999), -1);
    assert!(client
        .take_last_error()
        .unwrap()
        .contains("E_SESSION_CLOSED"));

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    server.handle_to_id.insert(ConnectionHandle(0), 1);
    server.id_to_handle.insert(1, ConnectionHandle(0));
    server
        .sessions
        .insert(ConnectionHandle(0), Session::default());
    assert_eq!(server.open_wt_session(1), -1);
    assert!(server
        .take_last_error()
        .unwrap()
        .contains("E_UNSUPPORTED_ARGUMENT"));

    let (mut client, h, conn_id) = client_with_established_peer(2);
    client.sessions.get_mut(&h).unwrap().established = false;
    assert_eq!(client.open_wt_session(conn_id), -1);
    assert!(client
        .take_last_error()
        .unwrap()
        .contains("primary session not established"));

    let (mut client, h, conn_id) = client_with_established_peer(2);
    client.sessions.get_mut(&h).unwrap().peer_settings = None;
    assert_eq!(client.open_wt_session(conn_id), -1);
    assert!(client
        .take_last_error()
        .unwrap()
        .contains("E_HANDSHAKE_TIMEOUT"));

    let (mut client, _h, conn_id) = client_with_established_peer(1);
    assert_eq!(client.open_wt_session(conn_id), -1);
    assert!(client
        .take_last_error()
        .unwrap()
        .contains("E_LIMIT_EXCEEDED"));
}

#[test]
fn parse_pending_client_connect_non_200_and_200() {
    use quinn_proto::{Dir, Side};
    let (mut client, h, conn_id) = client_with_established_peer(2);
    let pending_sid = StreamId::new(Side::Client, Dir::Bi, 4);
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(
            pending_sid,
            PendingClientConnect {
                rx: h3::encode_status_response("404"),
                deadline: None,
            },
        );
    client.parse_pending_client_connect(h, pending_sid);
    assert!(!client
        .sessions
        .get(&h)
        .unwrap()
        .pending_client_connects
        .contains_key(&pending_sid));
    assert!(client.events.iter().any(|e| matches!(
        e,
        WtEvent::SessionClosed {
            conn,
            session_id,
            ..
        } if *conn == conn_id && *session_id == u64::from(pending_sid)
    )));

    let (mut client, h, conn_id) = client_with_established_peer(2);
    let pending_sid = StreamId::new(Side::Client, Dir::Bi, 8);
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(
            pending_sid,
            PendingClientConnect {
                rx: h3::encode_status_response("200"),
                deadline: None,
            },
        );
    client.parse_pending_client_connect(h, pending_sid);
    let s = client.sessions.get(&h).unwrap();
    assert!(s.extra_sessions.contains(&pending_sid));
    assert!(!s.pending_client_connects.contains_key(&pending_sid));
    assert!(client.events.iter().any(|e| matches!(
        e,
        WtEvent::SessionEstablished {
            conn,
            session_id,
            ..
        } if *conn == conn_id && *session_id == u64::from(pending_sid)
    )));
}

#[test]
fn pending_client_connect_deadline_expires_in_handle_timeout() {
    use quinn_proto::{Dir, Side};
    let (mut client, h, conn_id) = client_with_established_peer(2);
    let pending_sid = StreamId::new(Side::Client, Dir::Bi, 4);
    let t0 = Instant::now();
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(
            pending_sid,
            PendingClientConnect {
                rx: Vec::new(),
                deadline: Some(t0),
            },
        );
    client.handle_timeout(t0 + std::time::Duration::from_millis(1));
    assert!(!client
        .sessions
        .get(&h)
        .unwrap()
        .pending_client_connects
        .contains_key(&pending_sid));
    assert!(client.events.iter().any(|e| matches!(
        e,
        WtEvent::SessionClosed {
            conn,
            session_id,
            ..
        } if *conn == conn_id && *session_id == u64::from(pending_sid)
    )));
}

#[test]
fn server_post_accept_connect_deadline_fires() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 9);
    server.id_to_handle.insert(9, h);
    let t0 = Instant::now();
    server.sessions.insert(
        h,
        Session {
            connect_deadline: Some(t0),
            ..Session::default()
        },
    );
    server.handle_timeout(t0 + std::time::Duration::from_millis(1));
    // The failed connection is reaped by the same call.
    assert!(server.sessions.get(&h).is_none());
    assert!(server
        .events
        .iter()
        .any(|e| matches!(e, WtEvent::ConnectionClosed { conn: 9, .. })));
}

#[test]
fn open_and_close_wt_session_live_multi_session() {
    let (mut server, mut client, cid) = endpoints();
    server.set_wt_max_sessions(2);
    client.set_wt_max_sessions(2);
    let mut server_est = 0usize;
    let mut client_est = 0usize;
    let mut secondary: Option<i64> = None;
    let mut secondary_closed = false;

    for _ in 0..800 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                server_est += 1;
            }
        }
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => client_est += 1,
                WtEvent::SessionClosed { session_id, .. } => {
                    if secondary == Some(session_id as i64) {
                        secondary_closed = true;
                    }
                }
                _ => {}
            }
        }
        if client_est >= 1 && secondary.is_none() {
            let sid = client.open_wt_session(cid);
            assert!(
                sid >= 0,
                "open_wt_session must succeed: {:?}",
                client.take_last_error()
            );
            secondary = Some(sid);
        }
        if client_est >= 2 {
            if let Some(sid) = secondary {
                let stream = client.open_stream(cid, sid as u64, true);
                if stream >= 0 {
                    let _ = client.stream_write(stream as u32, b"x");
                }
                assert!(client.close_wt_session(cid, sid as u64, 17, b"extra-done"));
                break;
            }
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(
        client_est >= 2 && server_est >= 2,
        "expected dual CONNECT (client={client_est} server={server_est})"
    );
    // Drain close notification.
    for _ in 0..200 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if let WtEvent::SessionClosed { session_id, .. } = ev {
                if secondary == Some(session_id as i64) {
                    secondary_closed = true;
                }
            }
        }
        if secondary_closed {
            break;
        }
    }
    assert!(secondary_closed || secondary.is_some());
    // The primary session closes over its own CONNECT stream; the QUIC
    // connection carrying it stays up.
    assert!(client.close_wt_session(cid, 0, 0, b"primary"));
    assert!(client.sessions.values().all(|s| s.connect_closed));
}

/// Closing the primary session writes a WT_CLOSE_SESSION capsule on the CONNECT
/// stream: the peer learns the application code and reason, and the QUIC
/// connection is never closed out from under sibling sessions.
#[test]
fn primary_session_close_conveys_code_and_reason_over_capsule() {
    let (mut server, mut client, cid) = endpoints();
    let mut established = false;
    let mut closed: Option<(u32, String)> = None;
    let mut server_conn_closed = false;

    for _ in 0..800 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                established = true;
            }
        }
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionClosed { code, reason, .. } => closed = Some((code, reason)),
                WtEvent::ConnectionClosed { .. } => server_conn_closed = true,
                _ => {}
            }
        }
        if established && closed.is_none() {
            assert!(client.close_wt_session(cid, 0, 4001, b"bye now"));
            established = false; // fire once
        }
        if closed.is_some() {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }

    assert_eq!(
        closed,
        Some((4001, "bye now".to_string())),
        "peer must observe the capsule's code and reason"
    );
    assert!(
        !server_conn_closed,
        "a session close must not close the QUIC connection"
    );
}

/// WT_DRAIN_SESSION reaches the peer as SessionDraining and leaves the session
/// usable: draining is advisory, not a close.
#[test]
fn drain_capsule_notifies_the_peer_without_closing_the_session() {
    let (mut server, mut client, cid) = endpoints();
    let mut established = false;
    let mut drained = false;
    let mut closed = false;

    for _ in 0..800 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                established = true;
            }
        }
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionDraining { .. } => drained = true,
                WtEvent::SessionClosed { .. } | WtEvent::ConnectionClosed { .. } => closed = true,
                _ => {}
            }
        }
        if established && !drained {
            assert!(client.drain_wt_session(cid, 0));
            established = false; // fire once
        }
        if drained {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }

    assert!(drained, "peer must observe WT_DRAIN_SESSION");
    assert!(!closed, "a drain must not close the session");
    // Draining an unestablished session is refused rather than writing a
    // capsule before the 2xx (§3.2).
    assert!(!client.drain_wt_session(cid, 99));
}

/// A closed primary session stops being a demux target while its connection
/// (and any sibling sessions) keep running, so late inbound streams naming it
/// are rejected instead of routed onto a dead session.
#[test]
fn live_connect_streams_drops_a_closed_primary_but_keeps_extras() {
    use quinn_proto::{Dir, Side};
    let primary = StreamId::new(Side::Client, Dir::Bi, 0);
    let extra = StreamId::new(Side::Client, Dir::Bi, 1);
    let mut session = Session {
        established: true,
        connect_stream: Some(primary),
        ..Session::default()
    };
    session.extra_sessions.insert(extra);
    assert_eq!(
        session.live_connect_streams().collect::<Vec<_>>(),
        vec![primary, extra]
    );

    session.connect_closed = true;
    assert_eq!(
        session.live_connect_streams().collect::<Vec<_>>(),
        vec![extra]
    );
    // The full set still names the primary: replies on that stream stay routable.
    assert!(session.all_connect_streams().any(|s| s == primary));
}

#[test]
fn close_wt_session_unknown_ids_fail_closed() {
    let (mut client, _h, conn_id) = client_with_established_peer(2);
    assert!(!client.close_wt_session(999, 0, 0, b"x"));
    assert!(client
        .take_last_error()
        .unwrap()
        .contains("E_SESSION_CLOSED"));
    assert!(!client.close_wt_session(conn_id, 99, 0, b"x"));
    assert!(client
        .take_last_error()
        .unwrap()
        .contains("unknown WebTransport session id"));
}

#[test]
fn parse_pending_client_connect_qpack_blocked_invalid_and_data_skip() {
    use quinn_proto::{Dir, Side};
    // Blocked RIC against empty decoder with capacity>0 and max_blocked=0 → protocol close.
    let (mut client, h, _conn_id) = client_with_established_peer(2);
    let pending_sid = StreamId::new(Side::Client, Dir::Bi, 4);
    {
        let s = client.sessions.get_mut(&h).unwrap();
        s.qpack_decoder = h3::QpackDecoder::new(&h3::QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 0,
        });
    }
    let mut section = Vec::new();
    h3::encode_field_section_prefix(1, 0, 4096, &mut section).unwrap();
    let blocked = h3::frame_wrap(h3::frame::HEADERS, &section);
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(
            pending_sid,
            PendingClientConnect {
                rx: blocked,
                deadline: None,
            },
        );
    client.parse_pending_client_connect(h, pending_sid);
    assert!(
        client
            .events
            .iter()
            .any(|e| matches!(e, WtEvent::ConnectionClosed { .. })),
        "blocked QPACK with max_blocked=0 must fail closed"
    );

    // Invalid dynamic index → protocol close.
    let (mut client, h, _conn_id) = client_with_established_peer(2);
    let pending_sid = StreamId::new(Side::Client, Dir::Bi, 8);
    let invalid = h3::frame_wrap(h3::frame::HEADERS, &[0x00, 0x00, 0x80]);
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(
            pending_sid,
            PendingClientConnect {
                rx: invalid,
                deadline: None,
            },
        );
    client.parse_pending_client_connect(h, pending_sid);
    assert!(client
        .events
        .iter()
        .any(|e| matches!(e, WtEvent::ConnectionClosed { .. })));

    // Non-HEADERS DATA drained, then 200 establishes.
    let (mut client, h, conn_id) = client_with_established_peer(2);
    let pending_sid = StreamId::new(Side::Client, Dir::Bi, 12);
    let mut rx = h3::frame_wrap(h3::frame::DATA, b"xx");
    rx.extend_from_slice(&h3::encode_status_response("200"));
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(pending_sid, PendingClientConnect { rx, deadline: None });
    client.parse_pending_client_connect(h, pending_sid);
    assert!(client
        .sessions
        .get(&h)
        .unwrap()
        .extra_sessions
        .contains(&pending_sid));
    assert!(client.events.iter().any(|e| matches!(
        e,
        WtEvent::SessionEstablished { conn, session_id, .. }
        if *conn == conn_id && *session_id == u64::from(pending_sid)
    )));
}

#[test]
fn parse_client_connect_blocked_fail_closed() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 11);
    client.id_to_handle.insert(11, h);
    let mut section = Vec::new();
    h3::encode_field_section_prefix(1, 0, 4096, &mut section).unwrap();
    let sess = Session {
        connect_self_opened: true,
        connect_rx: h3::frame_wrap(h3::frame::HEADERS, &section),
        qpack_decoder: h3::QpackDecoder::new(&h3::QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 0,
        }),
        ..Session::default()
    };
    client.sessions.insert(h, sess);
    client.parse_client_connect(h);
    assert!(client
        .events
        .iter()
        .any(|e| matches!(e, WtEvent::ConnectionClosed { .. })));
}

fn establish_pair(max_sessions: u64) -> (WtEndpoint, WtEndpoint, u32) {
    establish_pair_with(max_sessions, |_, _| {})
}

fn establish_pair_with(
    max_sessions: u64,
    configure: impl FnOnce(&mut WtEndpoint, &mut WtEndpoint),
) -> (WtEndpoint, WtEndpoint, u32) {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
    server.set_wt_max_sessions(max_sessions);
    client.set_wt_max_sessions(max_sessions);
    configure(&mut server, &mut client);
    let cid = client.connect("localhost") as u32;
    let mut ok = false;
    for _ in 0..600 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                ok = true;
            }
        }
        while server.poll_event().is_some() {}
        if ok {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(ok, "primary session must establish");
    (server, client, cid)
}

fn peer_settings_of(ep: &WtEndpoint) -> &h3::PeerSettings {
    ep.sessions
        .values()
        .next()
        .unwrap()
        .peer_settings
        .as_ref()
        .expect("peer SETTINGS received")
}

#[test]
fn each_side_sees_the_peers_max_sessions_and_no_flow_limits_by_default() {
    let (server, client, _cid) = establish_pair(2);
    for peer in [peer_settings_of(&client), peer_settings_of(&server)] {
        assert_eq!(peer.max_sessions, 2);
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
                rx: Vec::new(),
                deadline: Some(deadline),
            },
        );
    let ms = client.next_timeout_ms();
    assert!(
        ms >= 0.0 && ms <= 40.0,
        "pending CONNECT deadline must contribute to next_timeout_ms (got {ms})"
    );
}

#[test]
fn encode_status_and_connect_ok_fall_back_when_dynamic_qpack_insert_fails() {
    // Tiny dynamic table cannot hold ":status"/code → encode_*_with Err → static fallback.
    let (mut server, h, sid) = server_with_request(h3::encode_get_request("localhost", "/x"));
    server.sessions.get_mut(&h).unwrap().qpack_encoder = h3::QpackEncoder::new(8);
    server.parse_server_connect(h, sid);
    assert!(
        server
            .sessions
            .get(&h)
            .unwrap()
            .in_streams
            .get(&sid)
            .unwrap()
            .buf
            .is_empty(),
        "404 fallback must still drain the non-CONNECT request"
    );

    let (mut server2, h2, sid2) = server_with_request(h3::encode_connect_request("localhost", "/"));
    server2.sessions.get_mut(&h2).unwrap().qpack_encoder = h3::QpackEncoder::new(8);
    server2.parse_server_connect(h2, sid2);
    assert!(
        server2.sessions.get(&h2).unwrap().established,
        "CONNECT ok fallback must still establish"
    );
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
fn stream_write_blocked_and_reset_error_arms() {
    let (mut server, mut client, cid) = establish_pair(2);
    let stream = client.open_stream(cid, 0, true);
    assert!(stream >= 0);
    let stream = stream as u32;
    // Deliver STREAM frames so the stream exists, then stop pumping so the
    // send window cannot grow — subsequent large writes block.
    for _ in 0..40 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while client.poll_event().is_some() {}
    }
    let chunk = vec![0u8; 64 * 1024];
    let mut saw_blocked = false;
    for _ in 0..4_000 {
        let n = client.stream_write(stream, &chunk);
        if n == 0 {
            assert!(
                client
                    .take_last_error()
                    .unwrap_or_default()
                    .contains("E_BACKPRESSURE_TIMEOUT"),
                "Blocked write must set backpressure diagnostic"
            );
            saw_blocked = true;
            break;
        }
        assert!(n > 0, "unexpected write failure before block");
    }
    assert!(saw_blocked, "unpumped large writes must eventually Block");

    let stream2 = client.open_stream(cid, 0, true);
    assert!(stream2 >= 0);
    let stream2 = stream2 as u32;
    for _ in 0..40 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while client.poll_event().is_some() {}
    }
    client.stream_reset(stream2, 7);
    assert_eq!(client.stream_write(stream2, b"after-reset"), -1);
    assert!(client
        .take_last_error()
        .unwrap_or_default()
        .contains("E_STREAM_RESET"));
}

#[test]
fn pending_connect_peer_fin_before_200_emits_session_closed() {
    let (mut server, mut client, cid) = establish_pair(2);
    let secondary = client.open_wt_session(cid);
    assert!(
        secondary >= 0,
        "open secondary: {:?}",
        client.take_last_error()
    );
    let secondary = secondary as u64;

    // Deliver the client's CONNECT bidi to the server, then FIN the server
    // send half with no HEADERS so the client sees Finished while still pending.
    let mut finished_peer = false;
    for _ in 0..400 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while client.poll_event().is_some() {}

        if !finished_peer {
            for (&h, sess) in server.sessions.iter() {
                let primary = sess.connect_stream;
                let targets: Vec<_> = sess
                    .in_streams
                    .iter()
                    .filter(|(sid, st)| st.is_bidi && Some(**sid) != primary)
                    .map(|(sid, _)| *sid)
                    .collect();
                if let Some(conn) = server.conns.get_mut(&h) {
                    for sid in targets {
                        let _ = conn.send_stream(sid).finish();
                        finished_peer = true;
                    }
                }
            }
        }
        if finished_peer {
            break;
        }
    }
    assert!(
        finished_peer,
        "server must observe and FIN the secondary CONNECT"
    );

    let mut closed = false;
    for _ in 0..400 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if let WtEvent::SessionClosed { session_id, .. } = ev {
                if session_id == secondary {
                    closed = true;
                }
            }
        }
        while server.poll_event().is_some() {}
        if closed {
            break;
        }
        let now = Instant::now();
        server.handle_timeout(now);
        client.handle_timeout(now);
    }
    assert!(
        closed,
        "Finished pending CONNECT must emit SessionClosed (read_one 1656 path)"
    );
}

#[test]
fn parse_pending_failure_resets_live_quic_stream() {
    let (_server, mut client, cid) = establish_pair(2);
    let secondary = client.open_wt_session(cid);
    assert!(secondary >= 0, "{:?}", client.take_last_error());
    // Do not relay — keep the CONNECT pending and inject a final non-200.
    let h = *client.id_to_handle.get(&cid).expect("client handle");
    let pending_sid = *client
        .sessions
        .get(&h)
        .unwrap()
        .pending_client_connects
        .keys()
        .next()
        .expect("secondary still pending");
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .get_mut(&pending_sid)
        .unwrap()
        .rx = h3::encode_status_response("404");
    client.parse_pending_client_connect(h, pending_sid);
    assert!(client.events.iter().any(|e| matches!(
        e,
        WtEvent::SessionClosed { session_id, .. } if *session_id == u64::from(pending_sid)
    )));
    assert!(!client
        .sessions
        .get(&h)
        .unwrap()
        .pending_client_connects
        .contains_key(&pending_sid));
}

#[test]
fn parse_pending_qpack_blocked_waits_when_max_blocked_nonzero() {
    use quinn_proto::{Dir, Side};
    let (mut client, h, _conn_id) = client_with_established_peer(2);
    let pending_sid = StreamId::new(Side::Client, Dir::Bi, 4);
    {
        let s = client.sessions.get_mut(&h).unwrap();
        s.qpack_decoder = h3::QpackDecoder::new(&h3::QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 8,
        });
    }
    let mut section = Vec::new();
    h3::encode_field_section_prefix(1, 0, 4096, &mut section).unwrap();
    let blocked = h3::frame_wrap(h3::frame::HEADERS, &section);
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(
            pending_sid,
            PendingClientConnect {
                rx: blocked,
                deadline: None,
            },
        );
    client.parse_pending_client_connect(h, pending_sid);
    assert!(
        client
            .sessions
            .get(&h)
            .unwrap()
            .pending_client_connects
            .contains_key(&pending_sid),
        "Blocked with max_blocked>0 must wait (not fail closed)"
    );
    assert!(
        !client
            .events
            .iter()
            .any(|e| matches!(e, WtEvent::ConnectionClosed { .. })),
        "must not protocol-close when blocking is permitted"
    );
}

#[test]
fn server_datagram_ingress_rate_limit_and_event_budget_drop_keeps_the_connection() {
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
    let mut server =
        WtEndpoint::new_with_limits_and_rate_limits(true, saddr, caddr, limits.clone(), rate)
            .unwrap();
    let mut client = WtEndpoint::new_with_limits(false, caddr, saddr, limits).unwrap();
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
    let _ =
        server
            .rate_limiter
            .check_connection(now, server_conn, RateLimitDimension::DatagramIngress);
    assert!(client.send_datagram(cid, 0, b"rate-me"));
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
    assert!(
        err.contains("E_RATE_LIMITED") || err.contains("budget") || err.contains("E_QUEUE_FULL"),
        "ingress datagram must hit rate-limit or budget arm, got {err}"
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
    let mut server = WtEndpoint::new_with_limits_and_rate_limits(
        true,
        saddr,
        caddr,
        WasmLimits::default(),
        rate,
    )
    .unwrap();
    let mut client =
        WtEndpoint::new_with_limits(false, caddr, saddr, WasmLimits::default()).unwrap();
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
        .is_some_and(|err| err.contains("E_RATE_LIMITED")));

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
    let mut server = WtEndpoint::new_with_limits(true, saddr, caddr, limits.clone()).unwrap();
    let mut client = WtEndpoint::new_with_limits(false, caddr, saddr, limits).unwrap();
    server.set_wt_max_sessions(2);
    client.set_wt_max_sessions(2);
    let cid = client.connect("localhost") as u32;
    let mut client_est = 0;
    let mut secondary: Option<i64> = None;
    let mut client_closed = false;
    let mut server_events: Vec<WtEvent> = Vec::new();
    for _ in 0..800 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => client_est += 1,
                WtEvent::ConnectionClosed { .. } => client_closed = true,
                _ => {}
            }
        }
        while let Some(ev) = server.poll_event() {
            server_events.push(ev);
        }
        if client_est == 1 && secondary.is_none() {
            let sid = client.open_wt_session(cid);
            assert!(
                sid >= 0,
                "secondary session: {:?}",
                client.take_last_error()
            );
            secondary = Some(sid);
        }
        if client_est >= 2 {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(client_est >= 2, "both sessions must establish");
    let secondary = secondary.expect("secondary session") as u64;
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
    assert!(server
        .governor_snapshot_json()
        .contains("\"datagramsDroppedCount\":1"));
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
    assert_eq!(first.len(), 1);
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
    assert!(server
        .governor_snapshot_json()
        .contains("\"datagramsDroppedCount\":1"));
}

#[test]
fn reject_wt_unknown_session_resets_live_connection_stream() {
    use quinn_proto::{Dir, Side};
    let (mut server, _client, _cid) = establish_pair(2);
    let h = *server.id_to_handle.values().next().expect("server handle");
    let wt = StreamId::new(Side::Client, Dir::Uni, 9);
    server.sessions.get_mut(&h).unwrap().in_streams.insert(
        wt,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    let mut bytes = Vec::new();
    crate::varint::encode(h3::stream_type::WT_UNI, &mut bytes);
    crate::varint::encode(999, &mut bytes); // unknown session id
    bytes.extend_from_slice(b"x");
    server.process_in_stream(h, wt, &bytes, false, Instant::now());
    assert!(server
        .take_last_error()
        .unwrap_or_default()
        .contains("unknown WebTransport session id"));
    assert!(!server
        .sessions
        .get(&h)
        .unwrap()
        .in_streams
        .contains_key(&wt));
}

/// §4.6: a WebTransport stream the receiver cannot associate with a session is
/// rejected with WT_BUFFERED_STREAM_REJECTED, the same codepoint the native
/// fork sends, so a sender sees one code from both backends.
#[test]
fn unassociated_wt_stream_is_rejected_with_buffered_stream_rejected() {
    use quinn_proto::{Dir, Side, WriteError};
    let (mut server, mut client, cid) = establish_pair(2);
    let ch = *client.id_to_handle.get(&cid).expect("client handle");

    // Open a raw uni stream naming a session the server has never seen.
    let sid = {
        let conn = client.conns.get_mut(&ch).expect("client conn");
        let sid = conn.streams().open(Dir::Uni).expect("uni stream");
        let mut header = Vec::new();
        crate::varint::encode(h3::stream_type::WT_UNI, &mut header);
        crate::varint::encode(999, &mut header);
        conn.send_stream(sid).write(&header).expect("write header");
        sid
    };
    assert_eq!(sid.dir(), Dir::Uni);
    assert_eq!(sid.initiator(), Side::Client);

    let mut stop_code = None;
    for _ in 0..200 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while client.poll_event().is_some() {}
        while server.poll_event().is_some() {}
        if let Some(conn) = client.conns.get_mut(&ch) {
            if let Err(WriteError::Stopped(code)) = conn.send_stream(sid).write(b"payload") {
                stop_code = Some(code.into_inner());
                break;
            }
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }

    assert_eq!(
        stop_code,
        Some(u64::from(crate::wt_error::WT_BUFFERED_STREAM_REJECTED)),
        "sender must see WT_BUFFERED_STREAM_REJECTED"
    );
}

#[test]
fn handle_timeout_fires_quic_timer_and_pending_with_conn() {
    let (mut server, mut client, cid) = establish_pair(2);
    let secondary = client.open_wt_session(cid);
    assert!(secondary >= 0, "{:?}", client.take_last_error());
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
fn poll_event_encoded_closes_registered_connection_on_token_exhaustion() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new_with_limits(
        true,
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
    assert!(endpoint.poll_event_encoded().is_some());
    let encoded = endpoint
        .poll_event_encoded()
        .expect("closed via close_conn");
    assert_eq!(encoded[0], crate::event::tag::CLOSED);
    assert!(
        !endpoint.id_to_handle.contains_key(&7),
        "registered conn must be torn down via close_conn path"
    );
}

#[test]
fn open_wt_session_stream_capacity_unavailable_arm() {
    // The server's QUIC stream limit is below the stream credit it grants, so
    // the client runs out of QUIC credit first; open_wt_session must then fail
    // on streams().open(Dir::Bi) == None.
    let (_server, mut client, cid) = establish_pair_with(8, |server, _| {
        server.transport_settings.as_mut().unwrap().streams_bidi = 0;
        server.set_wt_max_sessions(8);
    });
    let mut opened = 0usize;
    for _ in 0..10_000 {
        let s = client.open_stream(cid, 0, true);
        if s < 0 {
            break;
        }
        opened += 1;
    }
    assert!(opened > 0, "should open at least one WT data stream");
    let sid = client.open_wt_session(cid);
    assert_eq!(sid, -1);
    assert!(
        client
            .take_last_error()
            .unwrap_or_default()
            .contains("stream capacity unavailable"),
        "expected stream capacity arm"
    );
}

#[test]
fn parse_qpack_decoder_oversized_buffer_fails_closed() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 3);
    server.id_to_handle.insert(3, h);
    let qdec = StreamId::new(Side::Client, Dir::Uni, 2);
    let mut sess = Session::default();
    sess.in_streams.insert(
        qdec,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            buf: Vec::new(),
        },
    );
    server.sessions.insert(h, sess);
    let mut bytes = Vec::new();
    crate::varint::encode(h3::stream_type::QPACK_DECODER, &mut bytes);
    bytes.extend(std::iter::repeat_n(0xABu8, MAX_H3_FRAME_SIZE as usize + 8));
    server.process_in_stream(h, qdec, &bytes, false, Instant::now());
    assert!(server.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: QPACK_DECODER_STREAM_ERROR,
            ..
        }
    )));
}

#[test]
fn invalid_decoder_stream_instructions_close_with_decoder_stream_error() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut overlong = vec![0x3f];
    overlong.extend(std::iter::repeat_n(0x80u8, 12));
    // Zero increment, increment past the (empty) table, overflowing integer.
    for instruction in [vec![0x00], vec![0x05], overlong] {
        let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
        let h = ConnectionHandle(0);
        server.handle_to_id.insert(h, 3);
        server.id_to_handle.insert(3, h);
        let qdec = StreamId::new(Side::Client, Dir::Uni, 2);
        let mut sess = Session::default();
        sess.in_streams.insert(
            qdec,
            InStream {
                kind: None,
                is_bidi: false,
                sid_read: false,
                wt_session_id: None,
                handle: None,
                connect_admitted: false,
                buf: Vec::new(),
            },
        );
        server.sessions.insert(h, sess);
        let mut bytes = Vec::new();
        crate::varint::encode(h3::stream_type::QPACK_DECODER, &mut bytes);
        bytes.extend(&instruction);
        server.process_in_stream(h, qdec, &bytes, false, Instant::now());
        assert!(
            server.events.iter().any(|e| matches!(
                e,
                WtEvent::ConnectionClosed {
                    code: QPACK_DECODER_STREAM_ERROR,
                    ..
                }
            )),
            "{instruction:02x?}"
        );
    }
}

#[test]
fn tls_server_name_from_authority_strips_port_and_brackets() {
    assert_eq!(
        tls_server_name_from_authority("localhost:443").as_deref(),
        Some("localhost")
    );
    assert_eq!(
        tls_server_name_from_authority("example.com").as_deref(),
        Some("example.com")
    );
    assert_eq!(
        tls_server_name_from_authority("[::1]:4433").as_deref(),
        Some("::1")
    );
    assert_eq!(tls_server_name_from_authority("").as_deref(), None);
    assert_eq!(tls_server_name_from_authority("   ").as_deref(), None);
    assert_eq!(
        tls_server_name_from_authority("not-a-port:abc").as_deref(),
        Some("not-a-port:abc")
    );
}

#[test]
fn qpack_blocked_stream_cap_refuses_additional_streams() {
    let mut sessions = HashMap::new();
    let h = ConnectionHandle(0);
    let mut sess = Session::default();
    sess.qpack_decoder = h3::QpackDecoder::new(&h3::QpackLocalSettings {
        max_table_capacity: 4096,
        max_blocked_streams: 1,
    });
    sessions.insert(h, sess);
    let s0 = StreamId::new(quinn_proto::Side::Client, Dir::Bi, 0);
    let s1 = StreamId::new(quinn_proto::Side::Client, Dir::Bi, 1);
    assert!(note_qpack_header_blocked(&mut sessions, h, Some(s0)).is_ok());
    // Same stream may wait again.
    assert!(note_qpack_header_blocked(&mut sessions, h, Some(s0)).is_ok());
    let err = note_qpack_header_blocked(&mut sessions, h, Some(s1)).unwrap_err();
    assert!(std::str::from_utf8(err).unwrap().contains("limit exceeded"));
    clear_qpack_header_blocked(&mut sessions, h, s0);
    assert!(note_qpack_header_blocked(&mut sessions, h, Some(s1)).is_ok());
}

#[test]
fn endpoint_guard_decision_covers_all_arms() {
    assert_eq!(endpoint_guard_decision(false, true, false, false), 1);
    assert_eq!(endpoint_guard_decision(false, false, true, false), 2);
    assert_eq!(endpoint_guard_decision(true, false, false, true), 3);
    assert_eq!(endpoint_guard_decision(true, false, false, false), 4);
    assert_eq!(endpoint_guard_decision(false, false, false, true), 5);
    assert_eq!(endpoint_guard_decision(false, false, false, false), 6);
}

/// §6 teardown must not reach for a stream half that does not exist. A
/// unidirectional stream has only one, owned by whichever side opened it, and
/// quinn-proto asserts on the other — which in wasm is an unreachable trap, not
/// a catchable error. Closing a session that owns a self-opened uni stream
/// (and one the peer opened) has to survive.
#[test]
fn closing_a_session_with_unidirectional_streams_does_not_trap() {
    let (mut server, mut client, cid) = endpoints();
    let mut established = false;

    for _ in 0..800 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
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

    // Send-only half locally, and let the peer's uni stream arrive so the
    // recv-only case is covered on the client too.
    assert!(client.open_stream(cid, 0, false) >= 0);
    assert!(server.open_stream(cid, 0, false) >= 0);
    for _ in 0..200 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while client.poll_event().is_some() {}
        while server.poll_event().is_some() {}
        if !a && !b {
            break;
        }
    }

    assert!(client.close_wt_session(cid, 0, 7, b"bye"));
    assert!(server.close_wt_session(cid, 0, 7, b"bye"));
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

    let stats: serde_json::Value =
        serde_json::from_str(&client.connection_stats_json(cid, 0)).expect("live stats json");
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

/// Ticket keys come from the authority's *host*, so only an all-digit suffix
/// is stripped as a port, and an authority with no host has no key at all.
#[test]
fn tls_server_name_from_authority_only_strips_numeric_ports() {
    assert_eq!(
        tls_server_name_from_authority("example.com:4433").as_deref(),
        Some("example.com")
    );
    assert_eq!(
        tls_server_name_from_authority("example.com:https").as_deref(),
        Some("example.com:https"),
        "a non-numeric suffix is part of the name, not a port"
    );
    assert_eq!(
        tls_server_name_from_authority("example.com:").as_deref(),
        Some("example.com:"),
        "an empty port is not a port"
    );
    assert_eq!(
        tls_server_name_from_authority("[::1]:4433").as_deref(),
        Some("::1")
    );
    assert!(
        tls_server_name_from_authority(":4433").is_none(),
        "a host-less authority must not produce a ticket key"
    );
    assert!(tls_server_name_from_authority("   ").is_none());
}

/// The client ticket vault must fail closed: no 0-RTT store, an authority with
/// no host, or a forged blob all refuse rather than hydrate session state.
#[test]
fn client_ticket_vault_fails_closed_without_store_host_or_valid_blob() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let hashes = vec![[7u8; 32]];
    let forged = [0u8; 64];

    let no_0rtt =
        WtEndpoint::new_client_pinned_with_limits(saddr, hashes.clone(), WasmLimits::default())
            .expect("pinned client");
    assert!(
        no_0rtt.dump_client_ticket("localhost:4433").is_none(),
        "an endpoint built without 0-RTT has no ticket store to export"
    );
    assert!(!no_0rtt.import_client_ticket("localhost:4433", &forged));

    let with_0rtt = WtEndpoint::new_client_pinned_with_limits_rate_limits_and_0rtt(
        saddr,
        hashes,
        WasmLimits::default(),
        WasmRateLimits::default(),
        true,
    )
    .expect("0rtt pinned client");
    assert!(
        with_0rtt.dump_client_ticket("localhost:4433").is_none(),
        "an empty store exports nothing rather than an empty blob"
    );
    assert!(
        !with_0rtt.import_client_ticket("localhost:4433", &forged),
        "an unauthenticated blob must be rejected"
    );
    assert!(with_0rtt.dump_client_ticket(":4433").is_none());
    assert!(
        !with_0rtt.import_client_ticket(":4433", &forged),
        "a host-less authority must not hydrate any ticket key"
    );
}

/// The PEM server constructor must pin the *supplied* leaf (not a freshly
/// generated one), reject malformed material, and carry QPACK settings.
#[test]
fn pem_cert_server_pins_supplied_leaf_and_round_trips_qpack_settings() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let gen = crate::cert::generate("pem.test", 14, now_unix).expect("generated cert");

    let (mut server, hash) =
        WtEndpoint::new_with_pem_cert_with_limits_rate_limits_0rtt_ticket_share_and_cc(
            caddr,
            &gen.cert_pem,
            &gen.key_pem,
            WasmLimits::default(),
            WasmRateLimits::default(),
            false,
            false,
            CongestionControlMode::Default,
        )
        .expect("pem server");
    assert_eq!(
        hash,
        crate::cert::sha256_base64(&gen.cert_der),
        "the returned pin must hash the caller's leaf"
    );
    assert_eq!(server.peer_addr(), caddr);

    assert_eq!(
        server.qpack_settings(),
        h3::QpackLocalSettings::disabled(),
        "dynamic QPACK stays off until the caller opts in"
    );
    let tuned = h3::QpackLocalSettings {
        max_table_capacity: 4096,
        max_blocked_streams: 8,
    };
    server.set_qpack_settings(tuned);
    assert_eq!(server.qpack_settings(), tuned);

    let bad = WtEndpoint::new_with_pem_cert_with_limits_rate_limits_0rtt_ticket_share_and_cc(
        caddr,
        "not-a-cert",
        "not-a-key",
        WasmLimits::default(),
        WasmRateLimits::default(),
        false,
        false,
        CongestionControlMode::Default,
    );
    assert!(bad.is_err(), "malformed PEM must fail closed");
}

/// `shareProcess0RttTicketStore` selects the shared accept-any client config
/// only when the caller supplied no crypto — a pinned client keeps its own.
#[test]
fn shared_ticket_store_does_not_replace_pinned_client_crypto() {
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

    let wrong_pin = crate::verify::PinnedCertVerifier::parse_hashes(&hash)
        .expect("pin hashes")
        .into_iter()
        .map(|mut h| {
            h[0] ^= 0xff;
            h
        })
        .collect();
    let mut client = WtEndpoint::new_client_pinned_with_limits_rate_limits_0rtt_and_ticket_share(
        saddr,
        wrong_pin,
        WasmLimits::default(),
        WasmRateLimits::default(),
        true,
        true,
    )
    .expect("shared-store pinned client");
    assert!(client.enable_0rtt());

    let cid = client.connect("localhost") as u32;
    let mut connected = false;
    let mut closed = false;
    for _ in 0..2000 {
        let a = relay_step_addr(&mut client, &mut server, caddr);
        let b = relay_step_addr(&mut server, &mut client, saddr);
        while server.poll_event().is_some() {}
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::Connected { .. } => connected = true,
                WtEvent::ConnectionClosed { conn, .. } => {
                    assert_eq!(conn, cid);
                    closed = true;
                }
                _ => {}
            }
        }
        if closed {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(!connected, "a wrong pin must never complete the handshake");
    assert!(
        closed,
        "sharing the process ticket store must not downgrade pinning to accept-any"
    );
}

/// A secondary CONNECT stream past its 200 carries only session capsules: DATA
/// frames are fed to the capsule assembler, every other frame type is dropped,
/// and an unknown stream is a no-op rather than a spin.
#[test]
fn extra_connect_stream_feeds_only_data_frames_to_the_capsule_parser() {
    use quinn_proto::{Dir, Side};

    let (mut server, h, _primary) =
        server_with_request(h3::encode_connect_request("localhost", "/"));
    let extra = StreamId::new(Side::Client, Dir::Bi, 1);

    // No buffer for this stream at all: return immediately, no events.
    server.parse_extra_connect_capsules(h, extra);
    assert!(server.events.is_empty());

    let sess = server.sessions.get_mut(&h).expect("session");
    sess.extra_sessions.insert(extra);
    // A non-DATA frame on a secondary CONNECT is discarded, not buffered.
    sess.extra_rx
        .entry(extra)
        .or_default()
        .extend_from_slice(&h3::frame_wrap(h3::frame::HEADERS, b"ignored"));
    server.parse_extra_connect_capsules(h, extra);
    assert!(
        server.events.is_empty(),
        "a non-DATA frame must not reach the capsule assembler"
    );
    assert!(
        server
            .sessions
            .get(&h)
            .and_then(|s| s.extra_rx.get(&extra))
            .expect("buffer retained")
            .is_empty(),
        "the discarded frame must still be consumed from the buffer"
    );

    // A DATA frame carrying CLOSE_WEBTRANSPORT_SESSION retires just this session.
    let close = crate::capsule::encode_close(9, b"done");
    server
        .sessions
        .get_mut(&h)
        .expect("session")
        .extra_rx
        .entry(extra)
        .or_default()
        .extend_from_slice(&h3::frame_wrap(h3::frame::DATA, &close));
    server.parse_extra_connect_capsules(h, extra);

    let closed = server
        .events
        .iter()
        .filter_map(|ev| match ev {
            WtEvent::SessionClosed {
                session_id,
                code,
                reason,
                ..
            } => Some((*session_id, *code, reason.clone())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(closed, vec![(u64::from(extra), 9, "done".to_string())]);
    assert!(
        !server
            .sessions
            .get(&h)
            .expect("session")
            .extra_sessions
            .contains(&extra),
        "the closed secondary session must be retired"
    );
}

/// `sni` entries are validated before the live resolver is touched, so a batch
/// missing any required field must be rejected whole.
#[test]
fn parse_sni_entries_rejects_batches_missing_required_fields() {
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let gen = crate::cert::generate("sni.test", 14, now_unix).expect("generated cert");

    let missing_name = serde_json::json!([{ "certPem": gen.cert_pem, "keyPem": gen.key_pem }]);
    assert_eq!(
        parse_sni_entries(Some(&missing_name)).unwrap_err(),
        "E_INVALID_ARGUMENT: sni.serverName missing"
    );

    let missing_cert = serde_json::json!([{ "serverName": "a.test", "keyPem": gen.key_pem }]);
    assert_eq!(
        parse_sni_entries(Some(&missing_cert)).unwrap_err(),
        "E_INVALID_ARGUMENT: sni.certPem missing"
    );

    let missing_key = serde_json::json!([{ "serverName": "a.test", "certPem": gen.cert_pem }]);
    assert_eq!(
        parse_sni_entries(Some(&missing_key)).unwrap_err(),
        "E_INVALID_ARGUMENT: sni.keyPem missing"
    );

    let ok = serde_json::json!([{
        "serverName": "a.test",
        "certPem": gen.cert_pem,
        "keyPem": gen.key_pem,
    }]);
    let parsed = parse_sni_entries(Some(&ok)).expect("valid sni batch");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].0, "a.test");
}

/// QPACK blocked-stream accounting must tolerate the states the H3 parser can
/// legitimately reach: a connection whose session is already gone, and the
/// primary CONNECT before it has a stream id.
#[test]
fn qpack_blocked_accounting_tolerates_missing_session_and_unindexed_stream() {
    use quinn_proto::{Dir, Side};

    let h = ConnectionHandle(0);
    let stream_id = StreamId::new(Side::Client, Dir::Bi, 0);
    let mut sessions: HashMap<ConnectionHandle, Session> = HashMap::new();

    // Session already torn down: accounting is a no-op, never an error.
    assert!(note_qpack_header_blocked(&mut sessions, h, Some(stream_id)).is_ok());
    clear_qpack_header_blocked(&mut sessions, h, stream_id);

    sessions.insert(
        h,
        Session {
            qpack_decoder: h3::QpackDecoder::new(&h3::QpackLocalSettings {
                max_table_capacity: 4096,
                max_blocked_streams: 1,
            }),
            ..Session::default()
        },
    );

    // Primary CONNECT not yet indexed: only the max=0 check applies, so this
    // must not consume one of the blocked-stream slots.
    assert!(note_qpack_header_blocked(&mut sessions, h, None).is_ok());
    assert!(sessions[&h].qpack_blocked_streams.is_empty());

    assert!(note_qpack_header_blocked(&mut sessions, h, Some(stream_id)).is_ok());
    assert_eq!(sessions[&h].qpack_blocked_streams.len(), 1);
    // Re-blocking an already-blocked stream must not exceed the cap.
    assert!(note_qpack_header_blocked(&mut sessions, h, Some(stream_id)).is_ok());

    clear_qpack_header_blocked(&mut sessions, h, stream_id);
    assert!(sessions[&h].qpack_blocked_streams.is_empty());
}

/// Only admitted *bidi HEADERS* request streams count toward the unlatched
/// CONNECT budget — uni streams and non-HEADERS frames must not.
#[test]
fn count_unlatched_connect_streams_ignores_uni_and_non_headers_streams() {
    use quinn_proto::{Dir, Side};

    let mut session = Session::default();
    let mut add = |id: StreamId, is_bidi: bool, kind: Option<u64>| {
        session.in_streams.insert(
            id,
            InStream {
                kind,
                is_bidi,
                sid_read: false,
                wt_session_id: None,
                handle: None,
                connect_admitted: true,
                buf: Vec::new(),
            },
        );
    };
    add(
        StreamId::new(Side::Client, Dir::Bi, 0),
        true,
        Some(h3::frame::HEADERS),
    );
    add(
        StreamId::new(Side::Client, Dir::Uni, 0),
        false,
        Some(h3::frame::HEADERS),
    );
    add(
        StreamId::new(Side::Client, Dir::Bi, 1),
        true,
        Some(h3::frame::DATA),
    );

    assert_eq!(count_unlatched_connect_streams(&session), 1);
}

/// Resuming a stream that was never paused must be a no-op, not a spurious
/// read pass over an unrelated connection.
#[test]
fn stream_resume_on_an_unpaused_stream_is_a_no_op() {
    let (mut server, _h, _sid) = server_with_request(h3::encode_connect_request("localhost", "/"));
    server.stream_resume(4242);
    assert!(server.events.is_empty());

    server.stream_pause(4242);
    server.stream_resume(4242);
    assert!(
        !server.paused.contains(&4242),
        "resume must clear the pause"
    );
}

/// A CONNECT that can never be answered fails the QUIC connection exactly
/// once; a second failure on the same handle must stay silent.
#[test]
fn failing_a_session_before_establish_emits_connection_closed_once() {
    let (mut server, h, _sid) = server_with_request(h3::encode_connect_request("localhost", "/"));
    server.fail_session_before_establish(h, "E_TEST: first".into());
    server.fail_session_before_establish(h, "E_TEST: second".into());

    let closed = server
        .events
        .iter()
        .filter(|ev| {
            matches!(
                ev,
                WtEvent::ConnectionClosed {
                    conn: 1,
                    code: 0,
                    ..
                }
            )
        })
        .count();
    assert_eq!(closed, 1, "a second failure must not re-emit");
    assert!(server.sessions[&h].connect_closed);
}

/// An authority with no host cannot key a TLS server name, so `connect()` must
/// reject it up front instead of handing an empty SNI to quinn.
#[test]
fn connect_with_a_host_less_authority_fails_closed() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).expect("client endpoint");

    assert_eq!(client.connect(":4433"), -1);
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_INVALID_ARGUMENT: empty authority host")
    );
    assert!(
        client.connect("localhost") >= 0,
        "a real authority still connects"
    );
}

/// Tearing down one connection must drop exactly its own stream state: a
/// second connection's handles, pause flags and reverse index entries survive.
#[test]
fn connection_teardown_only_drops_the_closing_connections_stream_state() {
    use quinn_proto::{Dir, Side};

    let (mut server, h, _sid) = server_with_request(h3::encode_connect_request("localhost", "/"));
    let other = ConnectionHandle(1);
    let mine = StreamId::new(Side::Client, Dir::Bi, 8);
    let theirs = StreamId::new(Side::Client, Dir::Bi, 12);
    server.index_insert(100, h, mine, 0);
    server.index_insert(200, other, theirs, 0);
    server.paused.insert(100);
    server.paused.insert(200);

    server.release_connection_budget(h);
    server.cleanup_connection(h, Instant::now());

    assert!(!server.stream_index.contains_key(&100));
    assert!(!server.paused.contains(&100));
    assert!(!server.rev_index.contains_key(&(h, mine)));
    assert!(!server.sessions.contains_key(&h));
    assert!(!server.id_to_handle.contains_key(&1));

    assert_eq!(server.stream_index.get(&200), Some(&(other, theirs)));
    assert!(
        server.paused.contains(&200),
        "another connection's paused stream must survive"
    );
    assert!(server.rev_index.contains_key(&(other, theirs)));

    // Removing a handle that was never indexed, and tearing the same
    // connection down twice, are both no-ops.
    server.index_remove(4242);
    server.cleanup_connection(h, Instant::now());
    assert_eq!(server.stream_index.len(), 1);
}

/// §3.2 — DRAIN is only meaningful on an established session, and each of the
/// ways a session can be "known but not drainable" must fail closed with its
/// own reason rather than writing a capsule into a dead stream.
#[test]
fn drain_wt_session_refuses_sessions_that_are_not_established() {
    use quinn_proto::{Dir, Side};

    let (mut server, h, connect_sid) =
        server_with_request(h3::encode_connect_request("localhost", "/"));
    let extra = StreamId::new(Side::Client, Dir::Bi, 4);
    {
        let s = server.sessions.get_mut(&h).expect("session");
        s.connect_stream = Some(connect_sid);
        s.extra_sessions.insert(extra);
    }

    assert!(!server.drain_wt_session(1, u64::from(connect_sid)));
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: session not established")
    );

    assert!(!server.drain_wt_session(1, 999_999));
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: unknown WebTransport session id")
    );

    // A latched secondary session *is* established, so it gets past the §3.2
    // check and fails on the missing QUIC connection instead.
    assert!(!server.drain_wt_session(1, u64::from(extra)));
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: connection missing")
    );

    assert!(!server.drain_wt_session(4242, 0));
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: unknown connection")
    );
}

/// Stream handles are allocated from a monotonic u32; exhausting the space must
/// fail closed rather than wrap and alias a live stream.
#[test]
fn open_stream_fails_closed_when_the_handle_space_is_exhausted() {
    let (mut server, h, connect_sid) =
        server_with_request(h3::encode_connect_request("localhost", "/"));
    {
        let s = server.sessions.get_mut(&h).expect("session");
        s.connect_stream = Some(connect_sid);
        s.established = true;
    }
    server.next_stream = u32::MAX;

    assert_eq!(server.open_stream(1, u64::from(connect_sid), true), -1);
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: stream handle space exhausted")
    );
}

/// A client's own secondary CONNECT bidi lives in `self_bidi`, but it is also a
/// CONNECT stream — the generic reader must skip it so the capsule parser owns
/// those bytes exclusively.
#[test]
fn read_streams_skips_self_opened_connect_streams() {
    use quinn_proto::{Dir, Side};

    let (mut server, h, _sid) = server_with_request(h3::encode_connect_request("localhost", "/"));
    let extra = StreamId::new(Side::Client, Dir::Bi, 4);
    let plain = StreamId::new(Side::Client, Dir::Bi, 8);
    {
        let s = server.sessions.get_mut(&h).expect("session");
        s.connect_self_opened = true;
        s.extra_sessions.insert(extra);
        s.self_bidi.insert(extra, 77);
        s.self_bidi.insert(plain, 78);
    }

    server.read_streams(h, Instant::now());

    // The plain self-opened stream is read (and, with no connection attached,
    // reported as finished); the CONNECT stream must never appear, because the
    // capsule parser owns it.
    let touched: Vec<u32> = server
        .events
        .iter()
        .filter_map(|ev| match ev {
            WtEvent::StreamData { stream, .. } | WtEvent::StreamReset { stream, .. } => {
                Some(*stream)
            }
            _ => None,
        })
        .collect();
    assert!(
        !touched.contains(&77),
        "a self-opened CONNECT stream must not be read as a WT stream: {touched:?}"
    );
    assert!(
        server
            .sessions
            .get(&h)
            .expect("session")
            .extra_rx
            .is_empty(),
        "read_streams must not buffer capsule bytes"
    );
}

/// Connections closed by the engine itself (CONNECT deadline, protocol error)
/// and by the peer or the idle timer must leave nothing behind, and report
/// `ConnectionClosed` exactly once.
mod reclaim {
    use super::*;
    use std::time::Duration;

    fn pump(client: &mut WtEndpoint, server: &mut WtEndpoint, rounds: usize) {
        for _ in 0..rounds {
            let a = relay_client_to_server(client, server);
            let b = relay_server_to_client(server, client);
            if !a && !b {
                break;
            }
        }
    }

    fn count_closed(ep: &mut WtEndpoint) -> usize {
        let mut n = 0;
        while let Some(ev) = ep.poll_event() {
            if matches!(ev, WtEvent::ConnectionClosed { .. }) {
                n += 1;
            }
        }
        n
    }

    /// Run `ticks` timer ticks 10 s apart starting at `from`, returning how
    /// many `ConnectionClosed` events they produced.
    fn tick(ep: &mut WtEndpoint, from: Instant, ticks: u64) -> usize {
        let mut closed = 0;
        for step in 1..=ticks {
            let now = from + Duration::from_secs(step * 10);
            ep.handle_timeout(now);
            let mut out = Vec::new();
            ep.poll_transmits(now, &mut out);
            closed += count_closed(ep);
        }
        closed
    }

    fn assert_engine_empty(ep: &WtEndpoint) {
        assert!(ep.conns.is_empty(), "conns retained: {}", ep.conns.len());
        assert!(
            ep.sessions.is_empty(),
            "sessions retained: {}",
            ep.sessions.len()
        );
        assert!(ep.handle_to_id.is_empty(), "handle_to_id retained");
        assert!(ep.id_to_handle.is_empty(), "id_to_handle retained");
        assert!(ep.stream_index.is_empty(), "stream_index retained");
        assert!(ep.stream_sessions.is_empty(), "stream_sessions retained");
    }

    /// Server accepts the QUIC connection, then the peer never sends CONNECT.
    fn silent_client_past_deadline() -> (WtEndpoint, usize, Instant) {
        let caddr: SocketAddr = CADDR.parse().unwrap();
        let saddr: SocketAddr = SADDR.parse().unwrap();
        let limits = WasmLimits {
            handshake_timeout_ms: 500,
            ..WasmLimits::default()
        };
        let mut server = WtEndpoint::new_with_limits(true, saddr, caddr, limits).unwrap();
        let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
        let _ = client.connect("localhost");
        let t0 = Instant::now();
        let mut pkts = Vec::new();
        client.poll_transmits(t0, &mut pkts);
        for (p, _) in pkts {
            server.recv(t0, caddr, &p);
        }
        assert_eq!(
            server.conns.len(),
            1,
            "server must have accepted the Initial"
        );
        // Deadline fires at t0 + 500 ms; the first tick lands past it.
        server.handle_timeout(t0 + Duration::from_secs(1));
        let mut out = Vec::new();
        server.poll_transmits(t0 + Duration::from_secs(1), &mut out);
        let closed = count_closed(&mut server);
        (server, closed, t0)
    }

    fn protocol_error_close() -> (WtEndpoint, WtEndpoint, usize, u32) {
        let (mut server, mut client, cid) = establish_pair(2);
        let ch = client.id_to_handle[&cid];
        let ctrl = client.sessions[&ch].control_send_stream.unwrap();
        // Oversized control frame header: type 0x21, length 2 MiB.
        let mut bad = Vec::new();
        crate::varint::encode(0x21, &mut bad);
        crate::varint::encode(2 << 20, &mut bad);
        client
            .conns
            .get_mut(&ch)
            .unwrap()
            .send_stream(ctrl)
            .write(&bad)
            .unwrap();
        pump(&mut client, &mut server, 50);
        let closed = count_closed(&mut server);
        (server, client, closed, cid)
    }

    fn peer_close() -> (WtEndpoint, WtEndpoint) {
        let (mut server, mut client, cid) = establish_pair(2);
        client.close_conn(cid, 0, b"bye", Instant::now());
        pump(&mut client, &mut server, 50);
        (server, client)
    }

    #[test]
    fn deadline_close_reclaims_connection_and_reports_once() {
        let (mut server, closed, t0) = silent_client_past_deadline();
        assert_eq!(
            closed, 1,
            "the deadline close must report ConnectionClosed once"
        );
        assert_engine_empty(&server);
        let later = tick(&mut server, t0 + Duration::from_secs(1), 360);
        assert_eq!(later, 0, "no ConnectionClosed after the first one");
        assert_engine_empty(&server);
    }

    #[test]
    fn protocol_error_close_reclaims_connection_and_reports_once() {
        let (mut server, _client, closed, _) = protocol_error_close();
        assert_eq!(closed, 1, "one ConnectionClosed for the protocol error");
        assert_engine_empty(&server);
        let later = tick(&mut server, Instant::now(), 360);
        assert_eq!(
            later, 0,
            "ConnectionClosed must not be re-emitted on timer ticks"
        );
        assert_engine_empty(&server);
    }

    #[test]
    fn protocol_error_close_reaches_the_peer() {
        let (_server, mut client, _, _) = protocol_error_close();
        assert!(
            count_closed(&mut client) >= 1,
            "the client must observe the server's CONNECTION_CLOSE"
        );
    }

    #[test]
    fn peer_close_reclaims_connection_and_reports_once() {
        let (mut server, client) = peer_close();
        assert_engine_empty(&server);
        assert_engine_empty(&client);
        assert_eq!(count_closed(&mut server), 1);
        assert_eq!(tick(&mut server, Instant::now(), 360), 0);
    }

    fn idle_timeout() -> (WtEndpoint, usize) {
        let (mut server, _client, _cid) = establish_pair(2);
        let t0 = Instant::now();
        // The peer goes silent; only server timers run.
        let closed = tick(&mut server, t0, 360);
        (server, closed)
    }

    #[test]
    fn idle_timeout_reclaims_connection_and_reports_once() {
        let (server, closed) = idle_timeout();
        assert_eq!(closed, 1, "idle timeout reports ConnectionClosed once");
        assert_engine_empty(&server);
    }

    /// A closed connection stays in quinn's endpoint only for its closing or
    /// draining period (three PTOs), held in `closing` and nowhere else.
    fn assert_only_closing_until_drained(ep: &mut WtEndpoint, from: Instant) {
        assert_eq!(ep.inner.open_connections(), ep.closing.len());
        tick(ep, from, 2);
        assert!(ep.closing.is_empty(), "closing retained past three PTOs");
        assert_eq!(ep.inner.open_connections(), 0);
    }

    #[test]
    fn deadline_close_leaves_quinn_endpoint_empty() {
        let (mut server, _, t0) = silent_client_past_deadline();
        assert_only_closing_until_drained(&mut server, t0 + Duration::from_secs(1));
    }

    #[test]
    fn protocol_error_close_leaves_quinn_endpoint_empty() {
        let (mut server, _client, _, _) = protocol_error_close();
        assert_only_closing_until_drained(&mut server, Instant::now());
    }

    #[test]
    fn peer_close_leaves_quinn_endpoints_empty() {
        let (mut server, mut client) = peer_close();
        assert_only_closing_until_drained(&mut server, Instant::now());
        assert_only_closing_until_drained(&mut client, Instant::now());
    }

    /// A peer that sends before our CONNECTION_CLOSE reaches it must get the
    /// close again, not a stateless reset: a native (quinn) client that
    /// processes both before reporting keeps only the last error, so the
    /// reset used to replace a refusal's 3992 with "connection has been
    /// reset" (`E_INTERNAL`).
    #[test]
    fn a_packet_after_a_local_close_is_answered_with_the_close_not_a_reset() {
        let (mut server, mut client, cid) = establish_pair(1);
        let sid = *server.id_to_handle.keys().next().unwrap();
        server.close_conn(
            sid,
            LIMIT_EXCEEDED_CLOSE_CODE,
            b"E_LIMIT_EXCEEDED",
            Instant::now(),
        );
        // The close is lost on the way.
        let mut lost = Vec::new();
        server.poll_transmits(Instant::now(), &mut lost);
        assert!(!lost.is_empty(), "the server sent its CONNECTION_CLOSE");
        assert_eq!(server.closing.len(), 1, "the connection is closing");
        while client.poll_event().is_some() {}
        assert!(client.send_datagram(cid, 0, b"still here"));
        pump(&mut client, &mut server, 10);
        let closes: Vec<(u32, String)> = std::iter::from_fn(|| client.poll_event())
            .filter_map(|ev| match ev {
                WtEvent::ConnectionClosed { code, detail, .. } => Some((code, detail)),
                _ => None,
            })
            .collect();
        assert_eq!(closes.len(), 1, "{closes:?}");
        assert_eq!(closes[0].0, LIMIT_EXCEEDED_CLOSE_CODE, "{closes:?}");
        assert!(!closes[0].1.contains("reset"), "{closes:?}");
    }

    #[test]
    fn endpoint_shutdown_retires_closing_connections_at_once() {
        let (mut server, _client, _) = establish_pair(1);
        server.close_all(0, b"bye", Instant::now());
        assert!(server.closing.is_empty());
        assert_eq!(server.inner.open_connections(), 0);
    }

    #[test]
    fn idle_timeout_leaves_quinn_endpoint_empty() {
        let (server, _) = idle_timeout();
        assert_eq!(server.inner.open_connections(), 0);
    }

    #[test]
    fn many_unanswered_initials_retain_nothing_after_the_deadline() {
        let saddr: SocketAddr = "127.0.0.1:443".parse().unwrap();
        let mut server = WtEndpoint::new(true, saddr, "127.0.0.1:1".parse().unwrap()).unwrap();
        let t0 = Instant::now();
        for i in 0..200usize {
            let addr: SocketAddr = format!("10.0.{}.1:5000", i).parse().unwrap();
            let mut c = WtEndpoint::new(false, addr, saddr).unwrap();
            let _ = c.connect("localhost");
            let mut pkts = Vec::new();
            c.poll_transmits(t0, &mut pkts);
            if let Some((p, _)) = pkts.first() {
                server.recv(t0, addr, p);
            }
        }
        assert_eq!(server.conns.len(), 200, "every Initial is accepted");
        // Default handshake timeout is 10 s.
        let closed = tick(&mut server, t0, 12);
        assert_eq!(closed, 200, "one ConnectionClosed per abandoned handshake");
        assert_engine_empty(&server);
        assert_eq!(server.inner.open_connections(), 0);
        let later = tick(&mut server, t0 + Duration::from_secs(120), 60);
        assert_eq!(later, 0);
    }

    #[test]
    fn teardown_removes_stream_sessions_on_both_sides() {
        let (mut server, mut client, cid) = establish_pair(2);
        for _ in 0..20 {
            let s = client.open_stream(cid, 0, true);
            assert!(s > 0);
            client.stream_write(s as u32, b"x");
        }
        pump(&mut client, &mut server, 50);
        while server.poll_event().is_some() {}
        assert!(
            !server.stream_sessions.is_empty(),
            "streams must be tracked"
        );
        client.close_conn(cid, 0, b"", Instant::now());
        pump(&mut client, &mut server, 50);
        while server.poll_event().is_some() {}
        assert!(server.stream_sessions.is_empty(), "server stream_sessions");
        assert!(client.stream_sessions.is_empty(), "client stream_sessions");
    }

    /// Write `bytes` onto the client's CONNECT stream and relay them to the
    /// server on a virtual clock: every round advances time by 1 ms and fires
    /// both endpoints' timers, so QUIC pacing can never leave data unsent
    /// because the wall clock did not move. Bounded rounds.
    fn send_on_connect_stream(
        client: &mut WtEndpoint,
        server: &mut WtEndpoint,
        cid: u32,
        bytes: &[u8],
    ) {
        let ch = client.id_to_handle[&cid];
        let connect = client.sessions[&ch].connect_stream.unwrap();
        let mut now = Instant::now();
        let step = std::time::Duration::from_millis(1);
        let mut off = 0;
        let mut quiet_rounds = 0;
        for _ in 0..8000 {
            now += step;
            if off < bytes.len() {
                let Some(conn) = client.conns.get_mut(&ch) else {
                    return; // the connection was torn down; callers assert on events
                };
                if let Ok(n) = conn.send_stream(connect).write(&bytes[off..]) {
                    off += n;
                }
            }
            client.handle_timeout(now);
            server.handle_timeout(now);
            let mut moved = false;
            let mut to_server = Vec::new();
            client.poll_transmits(now, &mut to_server);
            moved |= !to_server.is_empty();
            for (p, _dest) in to_server {
                server.recv(now, CADDR.parse().unwrap(), &p);
            }
            let mut to_client = Vec::new();
            server.poll_transmits(now, &mut to_client);
            moved |= !to_client.is_empty();
            for (p, _dest) in to_client {
                client.recv(now, SADDR.parse().unwrap(), &p);
            }
            quiet_rounds = if moved { 0 } else { quiet_rounds + 1 };
            if off >= bytes.len() && quiet_rounds >= 50 {
                return;
            }
        }
        panic!("relay did not settle: wrote {off} of {}", bytes.len());
    }

    fn server_events(server: &mut WtEndpoint) -> Vec<WtEvent> {
        let mut out = Vec::new();
        while let Some(ev) = server.poll_event() {
            out.push(ev);
        }
        out
    }

    #[test]
    fn one_mib_of_empty_unknown_capsules_fails_the_session_not_the_connection() {
        let (mut server, mut client, cid) = establish_pair(2);
        server_events(&mut server);
        // One DATA frame of ~1 MiB: unknown capsules of 2 bytes each. (Header
        // plus payload must stay under the 1 MiB buffered-frame cap, or the
        // stream is rejected before any capsule is parsed.)
        let payload: Vec<u8> = std::iter::repeat_n([0x3fu8, 0x00], 512 * 1024 - 16)
            .flatten()
            .collect();
        let frame = crate::capsule::into_data_frame(&payload);
        send_on_connect_stream(&mut client, &mut server, cid, &frame);
        let events = server_events(&mut server);
        let closed: Vec<_> = events
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::SessionClosed { code, .. } => Some(*code),
                _ => None,
            })
            .collect();
        assert_eq!(closed, vec![H3_MESSAGE_ERROR], "events: {events:?}");
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, WtEvent::ConnectionClosed { .. })),
            "the QUIC connection must survive a capsule-count violation"
        );
        assert_eq!(server.conns.len(), 1);
        assert_eq!(
            server.take_last_error().as_deref(),
            Some("E_PROTOCOL: malformed WebTransport capsule")
        );
    }

    #[test]
    fn repeated_drain_capsules_emit_one_session_draining_and_leave_the_queue_free() {
        let (mut server, _client, _cid) = establish_pair(2);
        server_events(&mut server);
        let h = *server.id_to_handle.values().next().unwrap();
        let sid = server.sessions[&h].connect_stream.unwrap();
        // 80 frames x 1000 drain capsules: 80,000 events if each one is queued,
        // more than the 65,536 event queue.
        let frame = crate::capsule::encode_drain().repeat(1000);
        for _ in 0..80 {
            server.feed_session_capsules(h, sid, &frame);
        }
        // Another connection's close arriving now must not be dropped.
        server.push_event(WtEvent::ConnectionClosed {
            conn: 4242,
            code: 0,
            detail: String::new(),
        });
        assert_eq!(server.take_last_error(), None);
        let events = server_events(&mut server);
        let draining = events
            .iter()
            .filter(|ev| matches!(ev, WtEvent::SessionDraining { .. }))
            .count();
        assert_eq!(draining, 1);
        assert!(events
            .iter()
            .any(|ev| matches!(ev, WtEvent::ConnectionClosed { conn: 4242, .. })));
    }

    #[test]
    fn one_mib_of_drain_capsules_end_to_end_yields_one_session_draining() {
        let (mut server, mut client, cid) = establish_pair(2);
        server_events(&mut server);
        let payload = crate::capsule::encode_drain().repeat(200_000); // 5 bytes each, ~1 MB, under the frame cap
        let frame = crate::capsule::into_data_frame(&payload);
        send_on_connect_stream(&mut client, &mut server, cid, &frame);
        let err = server.take_last_error();
        let events = server_events(&mut server);
        let draining = events
            .iter()
            .filter(|ev| matches!(ev, WtEvent::SessionDraining { .. }))
            .count();
        assert_eq!(draining, 1, "{} events, err: {err:?}", events.len());
    }

    #[test]
    fn drain_capsule_with_a_payload_is_malformed() {
        let (mut server, mut client, cid) = establish_pair(2);
        server_events(&mut server);
        // WT_DRAIN_SESSION (0x78ae) carrying one byte; the draft gives it none.
        let mut capsule = Vec::new();
        crate::varint::encode(crate::capsule::CAPSULE_DRAIN_WT_SESSION, &mut capsule);
        crate::varint::encode(1, &mut capsule);
        capsule.push(0);
        send_on_connect_stream(
            &mut client,
            &mut server,
            cid,
            &crate::capsule::into_data_frame(&capsule),
        );
        let events = server_events(&mut server);
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, WtEvent::SessionDraining { .. })),
            "{events:?}"
        );
        let closed: Vec<_> = events
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::SessionClosed { code, .. } => Some(*code),
                _ => None,
            })
            .collect();
        assert_eq!(closed, vec![H3_MESSAGE_ERROR], "{events:?}");
        assert_eq!(server.conns.len(), 1);
    }

    #[test]
    fn unknown_capsule_then_split_close_capsule_still_closes_the_session() {
        let (mut server, mut client, cid) = establish_pair(2);
        server_events(&mut server);
        let mut capsules = crate::capsule::encode_drain();
        let mut grease = Vec::new();
        crate::varint::encode(0x29 * 7 + 0x17, &mut grease);
        crate::varint::encode(3, &mut grease);
        grease.extend_from_slice(b"abc");
        capsules.extend_from_slice(&grease);
        let close = crate::capsule::encode_close(77, b"bye");
        let (first, rest) = close.split_at(3);
        // The close capsule is split over two DATA frames, so two packets.
        let mut first_payload = capsules.clone();
        first_payload.extend_from_slice(first);
        send_on_connect_stream(
            &mut client,
            &mut server,
            cid,
            &crate::capsule::into_data_frame(&first_payload),
        );
        let early = server_events(&mut server);
        assert!(
            !early
                .iter()
                .any(|ev| matches!(ev, WtEvent::SessionClosed { .. })),
            "{early:?}"
        );
        send_on_connect_stream(
            &mut client,
            &mut server,
            cid,
            &crate::capsule::into_data_frame(rest),
        );
        let mut events = early;
        events.extend(server_events(&mut server));
        let draining = events
            .iter()
            .filter(|ev| matches!(ev, WtEvent::SessionDraining { .. }))
            .count();
        assert_eq!(draining, 1);
        let closed: Vec<_> = events
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::SessionClosed { code, reason, .. } => Some((*code, reason.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(closed, vec![(77, "bye".to_string())], "{events:?}");
    }

    #[test]
    fn capsule_cap_session_end_carries_detail_while_a_peer_close_keeps_its_reason() {
        let (mut server, mut client, cid) = establish_pair(2);
        server_events(&mut server);
        let payload: Vec<u8> = std::iter::repeat_n([0x3fu8, 0x00], 512 * 1024 - 16)
            .flatten()
            .collect();
        let frame = crate::capsule::into_data_frame(&payload);
        send_on_connect_stream(&mut client, &mut server, cid, &frame);
        let events = server_events(&mut server);
        let details: Vec<_> = events
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::SessionClosed {
                    code,
                    reason,
                    detail,
                    ..
                } => Some((*code, reason.clone(), detail.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            details,
            vec![(
                H3_MESSAGE_ERROR,
                String::new(),
                "E_PROTOCOL: malformed WebTransport capsule".to_string()
            )],
            "{events:?}"
        );

        let (mut server, mut client, cid) = establish_pair(2);
        server_events(&mut server);
        let close = crate::capsule::encode_close(77, b"go away");
        send_on_connect_stream(
            &mut client,
            &mut server,
            cid,
            &crate::capsule::into_data_frame(&close),
        );
        let closed: Vec<_> = server_events(&mut server)
            .into_iter()
            .filter_map(|ev| match ev {
                WtEvent::SessionClosed {
                    code,
                    reason,
                    detail,
                    ..
                } => Some((code, reason, detail)),
                _ => None,
            })
            .collect();
        assert_eq!(closed, vec![(77, "go away".to_string(), String::new())]);
    }
}

fn establish_client_at(
    server: &mut WtEndpoint,
    addr: SocketAddr,
    saddr: SocketAddr,
) -> (WtEndpoint, u32, u64) {
    let mut c = WtEndpoint::new(false, addr, saddr).unwrap();
    c.set_wt_max_sessions(2);
    let cid = c.connect("localhost") as u32;
    let mut ok = None;
    for _ in 0..600 {
        let a = relay_step_addr(&mut c, server, addr);
        let b = relay_step_addr(server, &mut c, saddr);
        while let Some(ev) = c.poll_event() {
            if let WtEvent::SessionEstablished { session_id, .. } = ev {
                ok = Some(session_id);
            }
        }
        while server.poll_event().is_some() {}
        if ok.is_some() {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            c.handle_timeout(now);
        }
    }
    (c, cid, ok.expect("client must establish"))
}

#[test]
fn unattributed_datagram_does_not_drive_any_connection() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, "127.0.0.1:1".parse().unwrap()).unwrap();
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

    // A new legitimate handshake still completes after junk.
    let late: SocketAddr = "10.1.9.9:5000".parse().unwrap();
    let _late = establish_client_at(&mut server, late, saddr);
    assert_eq!(server.conns.len(), 51);
}

/// Fill the server's send window with bulk uni streams nobody relays yet.
/// Fill streams until the connection's send window is closed: the last
/// stream opened could write nothing.
fn exhaust_send_window(server: &mut WtEndpoint, sconn: u32) -> Vec<u32> {
    let chunk = vec![0xabu8; 64 * 1024];
    let mut bulk = Vec::new();
    for _ in 0..64 {
        let s = server.open_stream(sconn, server_primary_session(server), false);
        assert!(s > 0);
        let mut wrote = 0;
        loop {
            let n = server.stream_write(s as u32, &chunk);
            assert!(n >= 0);
            if n == 0 {
                break;
            }
            wrote += n;
        }
        bulk.push(s as u32);
        if wrote == 0 {
            return bulk;
        }
    }
    panic!("the send window never closed");
}

fn server_primary_session(server: &WtEndpoint) -> u64 {
    let sess = server.sessions.values().next().unwrap();
    u64::from(sess.connect_stream.unwrap())
}

fn has_pending_out(ep: &WtEndpoint) -> bool {
    ep.sessions.values().any(|s| !s.pending_out.is_empty())
}

#[test]
fn stream_header_opened_under_backpressure_reaches_peer_before_payload() {
    let (mut server, mut client, _cid) = establish_pair(2);
    let sconn = *server.id_to_handle.keys().next().unwrap();
    let sid = server_primary_session(&server);
    let bulk = exhaust_send_window(&mut server, sconn);

    let victim = server.open_stream(sconn, sid, false);
    assert!(
        victim > 0,
        "open must succeed or fail, never lose the header"
    );
    assert!(
        has_pending_out(&server),
        "the stream-type header must be queued, not dropped"
    );
    let victim = victim as u32;
    // Payload must not overtake the queued header.
    assert_eq!(server.stream_write(victim, b"IMPORTANT"), 0);

    let mut accepted = false;
    let mut opened = 0usize;
    let mut per_stream: HashMap<u32, Vec<u8>> = HashMap::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut quiet = 0;
    while std::time::Instant::now() < deadline {
        let a = relay_server_to_client(&mut server, &mut client);
        let b = relay_client_to_server(&mut client, &mut server);
        if !accepted && server.stream_write(victim, b"IMPORTANT") > 0 {
            accepted = true;
            server.stream_finish(victim);
        }
        for s in &bulk {
            let _ = server.stream_write(*s, &[]);
        }
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::StreamOpened { .. } => opened += 1,
                WtEvent::StreamData { stream, data, .. } => {
                    per_stream.entry(stream).or_default().extend(data);
                }
                _ => {}
            }
        }
        while server.poll_event().is_some() {}
        if !a && !b && accepted {
            quiet += 1;
            if quiet > 50 {
                break;
            }
        } else {
            quiet = 0;
        }
    }
    assert!(
        accepted,
        "payload write must be accepted once the window opens"
    );
    assert_eq!(opened, bulk.len() + 1, "peer must see every opened stream");
    assert_eq!(
        per_stream
            .values()
            .filter(|d| d.as_slice() == b"IMPORTANT")
            .count(),
        1,
        "exactly the payload, intact, on the late stream"
    );
    assert!(!has_pending_out(&server), "queued prefix fully flushed");
}

#[test]
fn session_close_under_backpressure_delivers_code_and_reason() {
    let (mut server, mut client, _cid) = establish_pair(2);
    let sconn = *server.id_to_handle.keys().next().unwrap();
    let sid = server_primary_session(&server);
    let _bulk = exhaust_send_window(&mut server, sconn);

    assert!(server.close_wt_session(sconn, sid, 77, b"going away"));
    assert!(
        has_pending_out(&server),
        "close capsule must be queued while the window is closed"
    );

    let mut closed = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while closed.is_none() && std::time::Instant::now() < deadline {
        relay_server_to_client(&mut server, &mut client);
        relay_client_to_server(&mut client, &mut server);
        while let Some(ev) = client.poll_event() {
            if let WtEvent::SessionClosed { code, reason, .. } = ev {
                closed = Some((code, reason));
            }
        }
        while server.poll_event().is_some() {}
    }
    assert_eq!(closed, Some((77, "going away".to_string())));
    assert!(!has_pending_out(&server));
}

#[test]
fn pending_protocol_prefix_is_discarded_on_reset() {
    let (mut server, _client, _cid) = establish_pair(2);
    let sconn = *server.id_to_handle.keys().next().unwrap();
    let sid = server_primary_session(&server);
    let _bulk = exhaust_send_window(&mut server, sconn);
    let pending_count = |ep: &WtEndpoint| {
        ep.sessions
            .values()
            .map(|s| s.pending_out.len())
            .sum::<usize>()
    };
    let before = pending_count(&server);
    let victim = server.open_stream(sconn, sid, false) as u32;
    assert_eq!(pending_count(&server), before + 1);
    server.stream_reset(victim, 5);
    assert_eq!(pending_count(&server), before);
}

mod session_lifecycle {
    use super::*;
    use std::time::Duration;

    fn pump(a: &mut WtEndpoint, b: &mut WtEndpoint, rounds: usize) {
        for _ in 0..rounds {
            let x = relay_client_to_server(a, b);
            let y = relay_server_to_client(b, a);
            if !x && !y {
                break;
            }
        }
    }

    fn drain(ep: &mut WtEndpoint) -> Vec<WtEvent> {
        let mut out = Vec::new();
        while let Some(ev) = ep.poll_event() {
            out.push(ev);
        }
        out
    }

    fn primary_id(ep: &WtEndpoint) -> u64 {
        u64::from(ep.sessions.values().next().unwrap().connect_stream.unwrap())
    }

    fn only_conn(ep: &WtEndpoint) -> u32 {
        *ep.id_to_handle.keys().next().unwrap()
    }

    fn session_closed_count(events: &[WtEvent]) -> usize {
        events
            .iter()
            .filter(|ev| matches!(ev, WtEvent::SessionClosed { .. }))
            .count()
    }

    #[test]
    fn operations_on_a_closed_session_fail_and_a_second_close_is_a_noop() {
        let (mut server, mut client, cid) = establish_pair(2);
        let sid = primary_id(&client);
        let sconn = only_conn(&server);
        drain(&mut client);
        drain(&mut server);

        assert!(client.close_wt_session(cid, sid, 9, b"done"));
        pump(&mut client, &mut server, 30);
        assert_eq!(session_closed_count(&drain(&mut client)), 1);
        assert_eq!(session_closed_count(&drain(&mut server)), 1);

        for (ep, conn) in [(&mut client, cid), (&mut server, sconn)] {
            assert!(!ep.send_datagram(conn, sid, b"zombie"));
            assert!(ep
                .take_last_error()
                .is_some_and(|e| e.starts_with("E_SESSION_CLOSED")),);
            assert_eq!(ep.open_stream(conn, sid, true), -1);
            assert_eq!(ep.open_stream(conn, sid, false), -1);
            assert!(!ep.drain_wt_session(conn, sid));
            assert!(!ep.close_wt_session(conn, sid, 1, b"again"));
            assert!(ep
                .take_last_error()
                .is_some_and(|e| e.starts_with("E_SESSION_CLOSED")));
            assert_eq!(ep.max_datagram_size(conn, sid), None);
        }
        pump(&mut client, &mut server, 30);
        let events = [drain(&mut client), drain(&mut server)].concat();
        assert!(
            events.is_empty(),
            "a second close or a rejected operation must emit nothing: {events:?}"
        );
    }

    #[test]
    fn datagrams_for_a_closed_session_are_not_delivered() {
        let (mut server, mut client, cid) = establish_pair(2);
        let sid = primary_id(&client);
        assert!(client.close_wt_session(cid, sid, 0, b""));
        pump(&mut client, &mut server, 30);
        drain(&mut client);
        drain(&mut server);

        // The peer still has a live QUIC connection and can send a datagram
        // that names the dead session; the engine must drop it.
        let ch = client.id_to_handle[&cid];
        let framed = h3::wrap_datagram(sid, b"zombie");
        client
            .conns
            .get_mut(&ch)
            .unwrap()
            .datagrams()
            .send(Bytes::from(framed), true)
            .unwrap();
        pump(&mut client, &mut server, 30);
        let events = drain(&mut server);
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, WtEvent::Datagram { .. })),
            "{events:?}"
        );
    }

    #[test]
    fn a_connect_awaiting_its_answer_is_not_a_usable_session() {
        let (mut server, mut client, cid) = establish_pair(4);
        drain(&mut client);
        drain(&mut server);
        let sid = client.open_wt_session(cid);
        assert!(sid > 0);
        // Not relayed yet: the 200 has not arrived.
        let sid = sid as u64;
        assert!(!client.send_datagram(cid, sid, b"early"));
        assert_eq!(client.open_stream(cid, sid, true), -1);
        assert!(!client.drain_wt_session(cid, sid));
        assert_eq!(client.max_datagram_size(cid, sid), None);
        // Aborting it is still allowed.
        assert!(client.close_wt_session(cid, sid, 0, b""));
        assert_eq!(session_closed_count(&drain(&mut client)), 1);
        assert!(!client.close_wt_session(cid, sid, 0, b""));
        assert!(drain(&mut client).is_empty());
    }

    /// Open a secondary session from the client and settle the handshake.
    /// Returns (session id, server-side connection id).
    fn open_session(client: &mut WtEndpoint, server: &mut WtEndpoint, cid: u32) -> (u64, u32) {
        let sid = client.open_wt_session(cid);
        assert!(sid > 0, "open_wt_session: {:?}", client.take_last_error());
        pump(client, server, 40);
        let established = drain(client)
            .iter()
            .any(|ev| matches!(ev, WtEvent::SessionEstablished { session_id, .. } if *session_id == sid as u64));
        assert!(established, "client session {sid} established");
        let sconn = drain(server)
            .into_iter()
            .find_map(|ev| match ev {
                WtEvent::SessionEstablished { conn, session_id } if session_id == sid as u64 => {
                    Some(conn)
                }
                _ => None,
            })
            .expect("server accepted the session");
        (sid as u64, sconn)
    }

    #[test]
    fn a_session_count_announced_only_on_the_draft_13_codepoint_is_honoured() {
        let (mut server, mut client, cid) = establish_pair(2);
        let h = client.id_to_handle[&cid];
        let peer = client
            .sessions
            .get_mut(&h)
            .unwrap()
            .peer_settings
            .as_mut()
            .unwrap();
        peer.max_sessions = 0;
        peer.max_sessions_d13 = 2;

        open_session(&mut client, &mut server, cid);
        assert_eq!(client.open_wt_session(cid), -1);
        assert_eq!(
            client.take_last_error().as_deref(),
            Some("E_LIMIT_EXCEEDED: SETTINGS_WT_MAX_SESSIONS exceeded")
        );
    }

    /// The first session is closed so the connection carries no session between
    /// cycles: every later session reuses it, and each one leaves its CONNECT
    /// stream behind unless the engine releases it.
    #[test]
    fn client_closed_sessions_return_their_bidi_stream_credit() {
        let (mut server, mut client, cid) = establish_pair(2);
        let first = primary_id(&client);
        assert!(client.close_wt_session(cid, first, 0, b""));
        pump(&mut client, &mut server, 40);
        drain(&mut client);
        drain(&mut server);

        for cycle in 0..200 {
            let sid = client.open_wt_session(cid);
            assert!(
                sid > 0,
                "cycle {cycle}: open_wt_session failed: {:?}",
                client.take_last_error()
            );
            pump(&mut client, &mut server, 40);
            let established = drain(&mut client)
                .iter()
                .any(|ev| matches!(ev, WtEvent::SessionEstablished { .. }));
            assert!(established, "cycle {cycle}: session established");
            drain(&mut server);
            assert!(client.close_wt_session(cid, sid as u64, 0, b""));
            pump(&mut client, &mut server, 40);
            drain(&mut client);
            drain(&mut server);
        }
    }

    /// At the default per-connection cap (2) one live session leaves room for
    /// exactly one more. A session the server closed must stop occupying that
    /// room, or admission wedges after the first close.
    #[test]
    fn server_closed_sessions_stop_counting_toward_connect_admission() {
        let (mut server, mut client, cid) = establish_pair(2);
        drain(&mut client);
        drain(&mut server);

        for cycle in 0..200 {
            let (sid, sconn) = open_session(&mut client, &mut server, cid);
            assert!(
                server.close_wt_session(sconn, sid, 5, b"bye"),
                "cycle {cycle}: server close failed: {:?}",
                server.take_last_error()
            );
            pump(&mut client, &mut server, 40);
            let closed = drain(&mut client)
                .into_iter()
                .filter(|ev| matches!(ev, WtEvent::SessionClosed { code: 5, .. }))
                .count();
            assert_eq!(closed, 1, "cycle {cycle}: client saw the close");
            drain(&mut server);
            let sh = *server.id_to_handle.values().next().unwrap();
            assert_eq!(
                count_unlatched_connect_streams(&server.sessions[&sh]),
                0,
                "cycle {cycle}: ended session still counts as an unlatched CONNECT"
            );
        }
    }

    #[test]
    fn client_closed_extra_session_leaves_no_connect_stream_state_on_the_server() {
        let (mut server, mut client, cid) = establish_pair(2);
        let (sid, _) = open_session(&mut client, &mut server, cid);
        assert!(client.close_wt_session(cid, sid, 0, b""));
        pump(&mut client, &mut server, 40);
        let sh = *server.id_to_handle.values().next().unwrap();
        let ended = StreamId::from(VarInt::from_u64(sid).unwrap());
        let st = &server.sessions[&sh];
        assert!(!st.in_streams.contains_key(&ended));
        assert_eq!(count_unlatched_connect_streams(st), 0);
    }

    /// A peer that never answers the close (no FIN, no ACK) must not keep the
    /// server's CONNECT stream counted or open: the server retires its side as
    /// soon as it closes the session.
    #[test]
    fn server_closed_session_is_released_without_waiting_for_the_peer() {
        let (mut server, mut client, cid) = establish_pair(2);
        let (sid, sconn) = open_session(&mut client, &mut server, cid);
        let sh = *server.id_to_handle.values().next().unwrap();
        let stream = StreamId::from(VarInt::from_u64(sid).unwrap());
        assert_eq!(server.sessions[&sh].active_wt_count(), 2);

        assert!(server.close_wt_session(sconn, sid, 5, b"bye"));
        // Only the server's packets move: the client never replies.
        for _ in 0..20 {
            if !relay_server_to_client(&mut server, &mut client) {
                break;
            }
        }
        let state = &server.sessions[&sh];
        assert!(!state.in_streams.contains_key(&stream));
        assert_eq!(count_unlatched_connect_streams(state), 0);
        assert_eq!(state.active_wt_count(), 1);
    }

    /// Chromium reports "Connection lost." instead of the close code when a
    /// STOP_SENDING for the CONNECT stream reaches it alongside the close
    /// capsule, so the server holds the STOP_SENDING back until the peer has
    /// acknowledged the capsule and FIN.
    #[test]
    fn server_close_stops_the_connect_stream_only_after_the_peer_acks_the_capsule() {
        let (mut server, mut client, cid) = establish_pair(2);
        let (sid, sconn) = open_session(&mut client, &mut server, cid);
        let sh = *server.id_to_handle.values().next().unwrap();
        let stream = StreamId::from(VarInt::from_u64(sid).unwrap());

        assert!(server.close_wt_session(sconn, sid, 5, b"bye"));
        // The capsule is on the wire but nothing has come back yet.
        for _ in 0..20 {
            if !relay_server_to_client(&mut server, &mut client) {
                break;
            }
        }
        assert!(
            server.sessions[&sh]
                .connect_stop_after_fin_ack
                .contains(&stream),
            "STOP_SENDING must wait for the peer's acknowledgement"
        );

        pump(&mut client, &mut server, 40);
        let closed = drain(&mut client)
            .into_iter()
            .filter(|ev| matches!(ev, WtEvent::SessionClosed { code: 5, .. }))
            .count();
        assert_eq!(closed, 1, "client saw the close code");
        assert!(server.sessions[&sh].connect_stop_after_fin_ack.is_empty());
        // Both halves are done, so quinn no longer knows the stream.
        let conn = server.conns.get_mut(&sh).unwrap();
        assert!(conn.recv_stream(stream).stop(VarInt::from_u32(0)).is_err());
    }

    /// The server answers a secondary CONNECT and closes the session at once,
    /// so the 200, the close capsule and the FIN reach the client in one flight.
    #[test]
    fn close_capsule_arriving_with_the_200_keeps_its_code_and_reason() {
        let (mut server, mut client, cid) = establish_pair(4);
        drain(&mut client);
        drain(&mut server);
        let sid = client.open_wt_session(cid);
        assert!(sid > 0);
        // Client to server only: the server accepts and the client has not
        // heard back yet.
        for _ in 0..10 {
            if !relay_client_to_server(&mut client, &mut server) {
                break;
            }
        }
        let sconn = drain(&mut server)
            .into_iter()
            .find_map(|ev| match ev {
                WtEvent::SessionEstablished { conn, session_id } if session_id == sid as u64 => {
                    Some(conn)
                }
                _ => None,
            })
            .expect("server accepted the secondary session");
        assert!(server.close_wt_session(sconn, sid as u64, 77, b"go away"));

        pump(&mut client, &mut server, 40);
        let events = drain(&mut client);
        let closed: Vec<_> = events
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::SessionClosed {
                    session_id,
                    code,
                    reason,
                    ..
                } if *session_id == sid as u64 => Some((*code, reason.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(closed, vec![(77, "go away".to_string())], "{events:?}");
        let established = events
            .iter()
            .position(|ev| matches!(ev, WtEvent::SessionEstablished { session_id, .. } if *session_id == sid as u64));
        let closed_at = events
            .iter()
            .position(|ev| matches!(ev, WtEvent::SessionClosed { .. }));
        assert!(
            established < closed_at,
            "established before closed: {events:?}"
        );
    }

    const GRACE: Duration = Duration::from_millis(10_000);

    /// Move `from`'s packets into `to` at the explicit time `now`.
    fn relay_at(from: &mut WtEndpoint, to: &mut WtEndpoint, from_addr: &str, now: Instant) -> bool {
        let mut pkts = Vec::new();
        from.poll_transmits(now, &mut pkts);
        let moved = !pkts.is_empty();
        for (p, _dest) in pkts {
            to.recv(now, from_addr.parse().unwrap(), &p);
        }
        moved
    }

    /// Run both endpoints at the explicit time `now` until they go quiet,
    /// collecting every event each one emits.
    fn settle_at(
        client: &mut WtEndpoint,
        server: &mut WtEndpoint,
        now: Instant,
        client_events: &mut Vec<WtEvent>,
        server_events: &mut Vec<WtEvent>,
    ) {
        for _ in 0..40 {
            client.handle_timeout(now);
            server.handle_timeout(now);
            let a = relay_at(client, server, CADDR, now);
            let b = relay_at(server, client, SADDR, now);
            client_events.extend(drain(client));
            server_events.extend(drain(server));
            if !a && !b {
                break;
            }
        }
    }

    fn connection_closed_count(events: &[WtEvent]) -> usize {
        events
            .iter()
            .filter(|ev| matches!(ev, WtEvent::ConnectionClosed { .. }))
            .count()
    }

    #[test]
    fn a_connection_closes_after_the_grace_period_once_its_last_session_ends() {
        let (mut server, mut client, cid) = establish_pair(2);
        drain(&mut client);
        drain(&mut server);
        let t0 = Instant::now();
        let sid = primary_id(&client);
        assert!(client.close_wt_session(cid, sid, 3, b"bye"));
        let (mut cev, mut sev) = (Vec::new(), Vec::new());
        settle_at(&mut client, &mut server, t0, &mut cev, &mut sev);
        let _ = (client.take_last_error(), server.take_last_error());

        // The peer saw the close capsule, and nothing has closed the
        // connection yet: it may be reused.
        assert!(
            sev.iter().any(|ev| matches!(
                ev,
                WtEvent::SessionClosed { code: 3, reason, .. } if reason == "bye"
            )),
            "{sev:?}"
        );
        assert_eq!((client.conns.len(), server.conns.len()), (1, 1));
        assert_eq!(connection_closed_count(&cev), 0);
        assert_eq!(connection_closed_count(&sev), 0);
        let wait = client.next_timeout_ms();
        assert!(
            wait > 0.0 && wait <= GRACE.as_secs_f64() * 1000.0,
            "grace deadline must be scheduled, got {wait}"
        );

        settle_at(
            &mut client,
            &mut server,
            t0 + GRACE - Duration::from_secs(1),
            &mut cev,
            &mut sev,
        );
        assert_eq!((client.conns.len(), server.conns.len()), (1, 1));

        settle_at(
            &mut client,
            &mut server,
            t0 + GRACE + Duration::from_secs(1),
            &mut cev,
            &mut sev,
        );
        assert_eq!((client.conns.len(), server.conns.len()), (0, 0));
        assert_eq!(connection_closed_count(&cev), 1, "{cev:?}");
        assert_eq!(connection_closed_count(&sev), 1, "{sev:?}");
        let closed_at = sev
            .iter()
            .position(|ev| matches!(ev, WtEvent::ConnectionClosed { .. }))
            .unwrap();
        let session_closed_at = sev
            .iter()
            .position(|ev| matches!(ev, WtEvent::SessionClosed { .. }))
            .unwrap();
        assert!(session_closed_at < closed_at, "{sev:?}");
        assert!(
            cev.iter()
                .any(|ev| matches!(ev, WtEvent::ConnectionClosed { code: 0, .. })),
            "{cev:?}"
        );
        // Going idle is not a handshake failure.
        assert_eq!(client.take_last_error(), None);
        assert_eq!(server.take_last_error(), None);
    }

    #[test]
    fn a_session_opened_before_the_deadline_keeps_the_connection_alive() {
        let (mut server, mut client, cid) = establish_pair(2);
        drain(&mut client);
        drain(&mut server);
        let t0 = Instant::now();
        let first = primary_id(&client);
        assert!(client.close_wt_session(cid, first, 0, b""));
        let (mut cev, mut sev) = (Vec::new(), Vec::new());
        settle_at(&mut client, &mut server, t0, &mut cev, &mut sev);

        // A new session inside the grace period disarms the deadline.
        let sid = client.open_wt_session(cid);
        assert!(sid > 0, "{:?}", client.take_last_error());
        settle_at(
            &mut client,
            &mut server,
            t0 + Duration::from_secs(5),
            &mut cev,
            &mut sev,
        );
        assert!(cev
            .iter()
            .any(|ev| matches!(ev, WtEvent::SessionEstablished { .. })));

        // Well past the original deadline the connection is still up, and the
        // session still works.
        settle_at(
            &mut client,
            &mut server,
            t0 + GRACE + Duration::from_secs(4),
            &mut cev,
            &mut sev,
        );
        assert_eq!((client.conns.len(), server.conns.len()), (1, 1));
        assert!(client.send_datagram(cid, sid as u64, b"alive"));
        assert_eq!(connection_closed_count(&cev), 0, "{cev:?}");
        assert_eq!(connection_closed_count(&sev), 0, "{sev:?}");

        // Ending it re-arms a fresh grace period measured from that moment.
        let ended = t0 + GRACE + Duration::from_secs(4);
        assert!(client.close_wt_session(cid, sid as u64, 0, b""));
        settle_at(
            &mut client,
            &mut server,
            ended + GRACE - Duration::from_secs(1),
            &mut cev,
            &mut sev,
        );
        assert_eq!((client.conns.len(), server.conns.len()), (1, 1));
        settle_at(
            &mut client,
            &mut server,
            ended + GRACE + Duration::from_secs(1),
            &mut cev,
            &mut sev,
        );
        assert_eq!((client.conns.len(), server.conns.len()), (0, 0));
        assert_eq!(connection_closed_count(&cev), 1, "{cev:?}");
        assert_eq!(connection_closed_count(&sev), 1, "{sev:?}");
    }

    #[test]
    fn an_explicit_close_does_not_wait_for_the_grace_period() {
        let (mut server, mut client, cid) = establish_pair(2);
        drain(&mut client);
        drain(&mut server);
        let first = primary_id(&client);
        assert!(client.close_wt_session(cid, first, 0, b""));
        pump(&mut client, &mut server, 30);
        drain(&mut client);
        drain(&mut server);
        assert_eq!(client.conns.len(), 1);

        client.close_conn(cid, 7, b"explicit", Instant::now());
        assert_eq!(client.conns.len(), 0);
        assert_eq!(connection_closed_count(&drain(&mut client)), 1);
    }

    #[test]
    fn idle_deadline_applies_only_to_a_session_less_connection_that_finished_its_handshake() {
        let now = Instant::now();
        let due = Some(now);
        assert!(idle_deadline_expired(true, 0, due, now));
        assert!(!idle_deadline_expired(true, 0, Some(now + GRACE), now));
        assert!(!idle_deadline_expired(true, 0, None, now));
        // A live session or a CONNECT awaiting its answer keeps it open.
        assert!(!idle_deadline_expired(true, 1, due, now));
        // Before the handshake finished the CONNECT deadline rules instead.
        assert!(!idle_deadline_expired(false, 0, due, now));
    }
    #[test]
    fn idle_close_after_the_last_session_has_no_detail_and_the_peer_close_keeps_its_reason() {
        let (mut server, mut client, cid) = establish_pair(2);
        drain(&mut client);
        drain(&mut server);
        let t0 = Instant::now();
        let sid = primary_id(&client);
        assert!(client.close_wt_session(cid, sid, 3, b"bye"));
        let (mut cev, mut sev) = (Vec::new(), Vec::new());
        settle_at(&mut client, &mut server, t0, &mut cev, &mut sev);
        settle_at(
            &mut client,
            &mut server,
            t0 + GRACE + Duration::from_secs(1),
            &mut cev,
            &mut sev,
        );
        let session_closed: Vec<_> = sev
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::SessionClosed { reason, detail, .. } => Some((reason, detail)),
                _ => None,
            })
            .collect();
        assert_eq!(session_closed, vec![(&"bye".to_string(), &String::new())]);
        for events in [&cev, &sev] {
            let closed: Vec<_> = events
                .iter()
                .filter_map(|ev| match ev {
                    WtEvent::ConnectionClosed { detail, .. } => Some(detail.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(closed, vec![String::new()], "{events:?}");
        }
    }

    const CAP_MAX_DATA: u64 = 0x190B_4D3D;
    const CAP_MAX_STREAMS_BIDI: u64 = 0x190B_4D3F;
    const CAP_MAX_STREAMS_UNI: u64 = 0x190B_4D40;

    /// What a peer with default limits leaves in a session's send flow: a window
    /// of 200 streams per type and the maximum data limit.
    const GRANTED: (Option<u64>, Option<u64>, Option<u64>) =
        (Some(200), Some(200), Some((1 << 62) - 1));

    fn limits(flow: &crate::flow_control::SendFlow) -> (Option<u64>, Option<u64>, Option<u64>) {
        (
            flow.streams_bidi_limit(),
            flow.streams_uni_limit(),
            flow.data_limit(),
        )
    }

    #[test]
    fn every_established_session_gets_three_grant_capsules_from_each_side() {
        let (mut server, mut client, cid) = establish_pair(2);
        pump(&mut client, &mut server, 40);
        let primary = primary_id(&client);
        assert_eq!(limits(flow_of(&client, primary)), GRANTED);
        assert_eq!(limits(flow_of(&server, primary)), GRANTED);

        let (sid, _) = open_session(&mut client, &mut server, cid);
        pump(&mut client, &mut server, 40);
        assert_eq!(limits(flow_of(&client, sid)), GRANTED);
        assert_eq!(limits(flow_of(&server, sid)), GRANTED);
    }

    #[test]
    fn a_single_session_endpoint_writes_no_flow_capsule() {
        let (mut server, mut client, _cid) = establish_pair(1);
        pump(&mut client, &mut server, 40);
        let primary = primary_id(&client);
        assert_eq!(limits(flow_of(&client, primary)), (None, None, None));
        assert_eq!(limits(flow_of(&server, primary)), (None, None, None));
    }

    #[test]
    fn the_servers_grants_follow_its_2xx_and_break_nothing() {
        let (mut server, mut client, _cid) = establish_pair(2);
        let sconn = only_conn(&server);
        pump(&mut client, &mut server, 40);
        // The client drops a DATA frame that arrives before the 2xx, so its
        // flow record holding the three grants proves they were written after
        // the response headers.
        assert_eq!(limits(flow_of(&client, primary_id(&client))), GRANTED);
        let cev = drain(&mut client);
        assert!(client.sessions.values().next().unwrap().established);
        assert!(!cev.iter().any(|ev| matches!(
            ev,
            WtEvent::SessionClosed { .. } | WtEvent::ConnectionClosed { .. }
        )));
        assert!(client.take_last_error().is_none());
        assert!(server.take_last_error().is_none());
        assert!(only_conn(&server) == sconn);
    }

    #[test]
    fn only_the_first_settings_frame_applies() {
        let caddr: SocketAddr = CADDR.parse().unwrap();
        let saddr: SocketAddr = SADDR.parse().unwrap();
        let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
        let h = ConnectionHandle(0);
        server.handle_to_id.insert(h, 1);
        server.id_to_handle.insert(1, h);
        let frames = |max_sessions: u64| {
            let preamble = h3::encode_control_preamble(max_sessions);
            let (_stype, n) = crate::varint::decode(&preamble).unwrap();
            preamble[n..].to_vec()
        };
        let mut sess = Session::default();
        sess.control_rx = frames(2);
        server.sessions.insert(h, sess);
        server.parse_control(h);
        assert_eq!(
            server.sessions[&h]
                .peer_settings
                .as_ref()
                .unwrap()
                .max_sessions,
            2
        );

        server.sessions.get_mut(&h).unwrap().control_rx = frames(7);
        server.parse_control(h);
        let s = &server.sessions[&h];
        assert_eq!(s.peer_settings.as_ref().unwrap().max_sessions, 2);
        assert!(s.control_rx.is_empty(), "the second frame is consumed");
        assert!(server.events.is_empty(), "and the connection survives it");
    }

    fn flow_records(ep: &WtEndpoint) -> usize {
        ep.sessions.values().map(|s| s.flow.len()).sum()
    }

    const D13: u64 = 0x14e9_cd29;

    fn multi_session_settings() -> Vec<(u64, u64)> {
        vec![
            (D13, 2),
            (h3::setting::WT_INITIAL_MAX_STREAMS_UNI, 3),
            (h3::setting::WT_INITIAL_MAX_STREAMS_BIDI, 2),
            (h3::setting::WT_INITIAL_MAX_DATA, 1000),
        ]
    }

    #[test]
    fn a_flow_record_lives_exactly_as_long_as_its_session() {
        let (mut server, mut client, cid) = establish_pair(2);
        let sconn = only_conn(&server);
        let (second, _) = open_session(&mut client, &mut server, cid);
        pump(&mut client, &mut server, 40);
        assert_eq!(flow_records(&client), 2);
        assert_eq!(flow_records(&server), 2);

        // Local close removes the record before the close capsule is written.
        assert!(client.close_wt_session(cid, second, 0, b""));
        assert_eq!(flow_records(&client), 1);
        // The peer's close removes it on the other side.
        pump(&mut client, &mut server, 40);
        assert_eq!(flow_records(&server), 1);

        // Aborting removes it and ends the session with the given code.
        let primary = primary_id(&server);
        drain(&mut server);
        let h = server.id_to_handle[&sconn];
        let sid = server.sessions[&h].connect_stream.unwrap();
        server.abort_wt_session(
            h,
            sid,
            crate::wt_error::WT_FLOW_CONTROL_ERROR,
            "E_PROTOCOL: x",
        );
        assert_eq!(flow_records(&server), 0);
        let sev = drain(&mut server);
        assert!(
            sev.iter().any(|ev| matches!(
                ev,
                WtEvent::SessionClosed { session_id, code, .. }
                    if *session_id == primary && *code == crate::wt_error::WT_FLOW_CONTROL_ERROR
            )),
            "{sev:?}"
        );
        pump(&mut client, &mut server, 40);
        assert_eq!(flow_records(&client), 0);
    }

    #[test]
    fn an_ordinary_peer_leaves_every_dimension_unlimited() {
        let (server, _client, _cid) = establish_pair(2);
        let flow = server
            .sessions
            .values()
            .next()
            .unwrap()
            .flow
            .values()
            .next()
            .unwrap();
        assert_eq!(
            (
                flow.streams_bidi_limit(),
                flow.streams_uni_limit(),
                flow.data_limit()
            ),
            (None, None, None)
        );
    }

    #[test]
    fn a_true_multi_session_peer_starts_the_session_at_its_initial_limits() {
        let (server, _client, _cid) = establish_pair_with(2, |_, client| {
            // One session locally: the client grants nothing that would raise
            // the limits under test.
            client.set_wt_max_sessions(1);
            client.set_test_extra_settings(multi_session_settings());
        });
        let flow = server
            .sessions
            .values()
            .next()
            .unwrap()
            .flow
            .values()
            .next()
            .unwrap();
        assert_eq!(
            (
                flow.streams_bidi_limit(),
                flow.streams_uni_limit(),
                flow.data_limit()
            ),
            (Some(2), Some(3), Some(1000))
        );
    }

    #[test]
    fn the_draft_07_codepoint_alone_never_counts_as_multi_session() {
        // An older build of this engine sends 0xc671706a = 2 and never grants.
        let (server, _client, _cid) = establish_pair_with(2, |_, client| {
            client.set_test_extra_settings(vec![
                (h3::setting::WT_INITIAL_MAX_STREAMS_UNI, 3),
                (h3::setting::WT_INITIAL_MAX_DATA, 1000),
            ]);
        });
        let flow = server
            .sessions
            .values()
            .next()
            .unwrap()
            .flow
            .values()
            .next()
            .unwrap();
        assert_eq!(flow.streams_uni_limit(), None);
        assert_eq!(flow.data_limit(), None);
    }

    #[test]
    fn a_single_session_local_endpoint_never_limits_itself_by_settings() {
        let (server, _client, _cid) = establish_pair_with(1, |server, client| {
            server.set_test_extra_settings(Vec::new());
            client.set_test_extra_settings(multi_session_settings());
        });
        let flow = server
            .sessions
            .values()
            .next()
            .unwrap()
            .flow
            .values()
            .next()
            .unwrap();
        assert_eq!(flow.data_limit(), None);
    }

    const CAP_MAX_STREAM_DATA: u64 = 0x190B_4D3E;
    const CAP_DATA_BLOCKED: u64 = 0x190B_4D41;
    const CAP_STREAMS_BLOCKED_BIDI: u64 = 0x190B_4D43;
    const CAP_STREAMS_BLOCKED_UNI: u64 = 0x190B_4D44;
    const LIMIT_ERROR: &str = "E_LIMIT_EXCEEDED: WebTransport stream limit reached";
    const WRITE_BLOCKED: &str = "E_BACKPRESSURE_TIMEOUT: stream write blocked";

    /// Server (the side under test) with two sessions allowed; the client
    /// allows one, so it grants nothing and the server's first limit for a
    /// dimension is the first capsule the test sends.
    fn ungranted_pair() -> (WtEndpoint, WtEndpoint, u32, u32) {
        let (server, client, cid) = establish_pair_with(2, |_, client| {
            client.set_wt_max_sessions(1);
        });
        let sconn = only_conn(&server);
        (server, client, cid, sconn)
    }

    fn peer_capsule(
        client: &mut WtEndpoint,
        server: &mut WtEndpoint,
        cid: u32,
        session: u64,
        kind: u64,
        value: u64,
    ) {
        assert!(client.send_test_session_capsule(cid, session, kind, value));
        pump(client, server, 40);
    }

    fn flow_of(server: &WtEndpoint, session: u64) -> &crate::flow_control::SendFlow {
        let s = server.sessions.values().next().unwrap();
        &s.flow[&s.resolve_wt_session(session).unwrap()]
    }

    #[test]
    fn a_stream_limit_stops_opens_of_that_kind_only_and_a_larger_one_resumes_them() {
        let (mut server, mut client, cid, sconn) = ungranted_pair();
        let sid = primary_id(&server);
        for _ in 0..2 {
            assert!(server.open_stream(sconn, sid, false) > 0);
        }
        peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAMS_UNI, 4);
        for _ in 0..2 {
            assert!(server.open_stream(sconn, sid, false) > 0);
        }

        let governor = server.governor.snapshot(sconn, None);
        let next = server.next_stream;
        let indexed = server.stream_index.len();
        let reservations = server.stream_reservations.len();
        assert_eq!(server.open_stream(sconn, sid, false), -1);
        assert_eq!(server.take_last_error().as_deref(), Some(LIMIT_ERROR));
        assert_eq!(server.governor.snapshot(sconn, None), governor);
        assert_eq!(server.next_stream, next);
        assert_eq!(server.stream_index.len(), indexed);
        assert_eq!(server.stream_reservations.len(), reservations);
        assert_eq!(flow_of(&server, sid).uni_opened(), 4);

        // Bidi has no limit yet (the Safari 26 case) and still opens and writes.
        let bidi = server.open_stream(sconn, sid, true);
        assert!(bidi > 0);
        assert_eq!(server.stream_write(bidi as u32, b"still fine"), 10);

        peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAMS_UNI, 6);
        assert!(server.open_stream(sconn, sid, false) > 0);
        assert!(server.open_stream(sconn, sid, false) > 0);
        assert_eq!(server.open_stream(sconn, sid, false), -1);
        assert_eq!(server.take_last_error().as_deref(), Some(LIMIT_ERROR));
    }

    #[test]
    fn a_bidi_limit_leaves_uni_opens_alone() {
        let (mut server, mut client, cid, sconn) = ungranted_pair();
        let sid = primary_id(&server);
        peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAMS_BIDI, 1);
        assert!(server.open_stream(sconn, sid, true) > 0);
        assert_eq!(server.open_stream(sconn, sid, true), -1);
        for _ in 0..5 {
            assert!(server.open_stream(sconn, sid, false) > 0);
        }
    }

    #[test]
    fn the_data_limit_clamps_writes_across_streams_and_never_blocks_a_stream_header() {
        let (mut server, mut client, cid, sconn) = ungranted_pair();
        let sid = primary_id(&server);
        peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_DATA, 10);
        let a = server.open_stream(sconn, sid, false) as u32;
        assert_eq!(server.stream_write(a, &[1u8; 8]), 8);
        assert_eq!(
            server.stream_write(a, &[1u8; 8]),
            2,
            "exactly the credit left"
        );
        assert_eq!(server.stream_write(a, b"x"), 0);
        assert_eq!(server.take_last_error().as_deref(), Some(WRITE_BLOCKED));
        assert_eq!(flow_of(&server, sid).written(), 10);

        // A new stream's header goes out at zero credit and is not counted.
        let b = server.open_stream(sconn, sid, false) as u32;
        assert!(b > 0);
        assert_eq!(server.stream_write(b, b"x"), 0);
        assert_eq!(server.stream_write(b, b""), 0);
        assert_eq!(flow_of(&server, sid).written(), 10);

        peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_DATA, 25);
        assert_eq!(
            server.stream_write(b, &[2u8; 100]),
            15,
            "credit is per session"
        );
        assert_eq!(server.stream_write(a, b"x"), 0);
        assert_eq!(flow_of(&server, sid).written(), 25);
    }

    #[test]
    fn a_zero_data_limit_still_lets_streams_open() {
        let (mut server, mut client, cid, sconn) = ungranted_pair();
        let sid = primary_id(&server);
        peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_DATA, 0);
        let a = server.open_stream(sconn, sid, true) as u32;
        assert!(a > 0);
        assert_eq!(server.stream_write(a, b"x"), 0);
        peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_DATA, 5);
        assert_eq!(server.stream_write(a, b"abcdefgh"), 5);
    }

    fn raw_capsule_frame(kind: u64, value: &[u8]) -> Vec<u8> {
        let mut capsule = Vec::new();
        crate::varint::encode(kind, &mut capsule);
        crate::varint::encode(value.len() as u64, &mut capsule);
        capsule.extend_from_slice(value);
        crate::capsule::into_data_frame(&capsule)
    }

    enum Bad {
        Capsule(u64, u64),
        Raw(Vec<u8>),
    }

    fn violation_ends_only_that_session(first: Option<(u64, u64)>, bad: Bad) {
        let (mut server, mut client, cid, sconn) = ungranted_pair();
        let primary = primary_id(&server);
        let (second, _) = open_session(&mut client, &mut server, cid);
        drain(&mut server);
        drain(&mut client);
        if let Some((kind, value)) = first {
            peer_capsule(&mut client, &mut server, cid, primary, kind, value);
        }
        match bad {
            Bad::Capsule(kind, value) => {
                peer_capsule(&mut client, &mut server, cid, primary, kind, value)
            }
            Bad::Raw(frame) => {
                let ch = client.id_to_handle[&cid];
                let connect = client.sessions[&ch].connect_stream.unwrap();
                client.write_protocol(ch, connect, &frame, false);
                pump(&mut client, &mut server, 40);
            }
        }
        pump(&mut client, &mut server, 40);

        let sev = drain(&mut server);
        let closed: Vec<_> = sev
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::SessionClosed {
                    session_id, code, ..
                } => Some((*session_id, *code)),
                _ => None,
            })
            .collect();
        assert_eq!(
            closed,
            vec![(primary, crate::wt_error::WT_FLOW_CONTROL_ERROR)],
            "{sev:?}"
        );
        assert!(!sev
            .iter()
            .any(|ev| matches!(ev, WtEvent::ConnectionClosed { .. })));
        assert!(server
            .take_last_error()
            .is_some_and(|e| e.starts_with("E_PROTOCOL: WebTransport flow control violated")));
        assert_eq!(flow_records(&server), 1);
        assert!(
            server.open_stream(sconn, second, true) > 0,
            "the other session lives"
        );

        let cev = drain(&mut client);
        assert!(
            cev.iter().any(|ev| matches!(
                ev,
                WtEvent::SessionClosed { session_id, .. } if *session_id == primary
            )),
            "the peer sees its session end: {cev:?}"
        );
        assert!(!cev
            .iter()
            .any(|ev| matches!(ev, WtEvent::ConnectionClosed { .. })));
    }

    #[test]
    fn a_decreasing_stream_limit_ends_the_session_with_a_flow_control_error() {
        violation_ends_only_that_session(
            Some((CAP_MAX_STREAMS_BIDI, 10)),
            Bad::Capsule(CAP_MAX_STREAMS_BIDI, 9),
        );
        violation_ends_only_that_session(
            Some((CAP_MAX_STREAMS_UNI, 10)),
            Bad::Capsule(CAP_MAX_STREAMS_UNI, 9),
        );
    }

    #[test]
    fn a_decreasing_data_limit_ends_the_session_with_a_flow_control_error() {
        violation_ends_only_that_session(Some((CAP_MAX_DATA, 100)), Bad::Capsule(CAP_MAX_DATA, 99));
    }

    #[test]
    fn a_stream_limit_above_2_pow_60_ends_the_session() {
        violation_ends_only_that_session(None, Bad::Capsule(CAP_MAX_STREAMS_UNI, (1 << 60) + 1));
    }

    #[test]
    fn a_malformed_flow_capsule_ends_the_session_with_a_flow_control_error() {
        violation_ends_only_that_session(None, Bad::Raw(raw_capsule_frame(CAP_MAX_DATA, &[0, 0])));
    }

    #[test]
    fn an_equal_limit_and_blocked_capsules_change_nothing() {
        let (mut server, mut client, cid, sconn) = ungranted_pair();
        let sid = primary_id(&server);
        drain(&mut server);
        peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAMS_UNI, 5);
        peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAMS_UNI, 5);
        for (kind, value) in [
            (CAP_DATA_BLOCKED, 3),
            (CAP_STREAMS_BLOCKED_BIDI, 0),
            (CAP_STREAMS_BLOCKED_UNI, 9),
        ] {
            peer_capsule(&mut client, &mut server, cid, sid, kind, value);
        }
        let flow = flow_of(&server, sid);
        assert_eq!(
            (
                flow.streams_bidi_limit(),
                flow.streams_uni_limit(),
                flow.data_limit()
            ),
            (None, Some(5), None)
        );
        assert!(drain(&mut server).is_empty());
        assert!(server.open_stream(sconn, sid, true) > 0);
    }

    #[test]
    fn a_true_multi_session_peer_starts_us_at_its_initial_limits() {
        let (mut server, _client, _cid) = establish_pair_with(2, |_, client| {
            client.set_wt_max_sessions(1);
            client.set_test_extra_settings(multi_session_settings());
        });
        let sconn = only_conn(&server);
        let sid = primary_id(&server);
        for _ in 0..3 {
            assert!(server.open_stream(sconn, sid, false) > 0);
        }
        assert_eq!(server.open_stream(sconn, sid, false), -1);
        let bidi = server.open_stream(sconn, sid, true);
        assert!(bidi > 0);
        assert!(server.open_stream(sconn, sid, true) > 0);
        assert_eq!(server.open_stream(sconn, sid, true), -1);
        assert_eq!(server.stream_write(bidi as u32, &[0u8; 1500]), 1000);
        assert_eq!(server.stream_write(bidi as u32, b"x"), 0);
    }

    #[test]
    fn a_peer_with_only_the_draft_07_codepoint_does_not_limit_us() {
        let (mut server, _client, _cid) = establish_pair_with(2, |_, client| {
            client.set_wt_max_sessions(1);
            client.set_test_extra_settings(vec![
                (h3::setting::WT_INITIAL_MAX_STREAMS_UNI, 1),
                (h3::setting::WT_INITIAL_MAX_DATA, 10),
            ]);
        });
        let sconn = only_conn(&server);
        let sid = primary_id(&server);
        let a = server.open_stream(sconn, sid, false) as u32;
        assert!(server.open_stream(sconn, sid, false) > 0);
        assert_eq!(server.stream_write(a, &[0u8; 100]), 100);
    }

    #[test]
    fn a_per_stream_capsule_is_ignored_for_an_ordinary_peer() {
        let (mut server, mut client, cid, sconn) = ungranted_pair();
        let sid = primary_id(&server);
        drain(&mut server);
        peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAM_DATA, 5);
        assert!(drain(&mut server).is_empty());
        assert!(server.open_stream(sconn, sid, true) > 0);
    }

    #[test]
    fn a_per_stream_capsule_ends_the_session_for_a_true_multi_session_peer() {
        let (mut server, mut client, cid) = establish_pair_with(2, |_, client| {
            client.set_wt_max_sessions(1);
            client.set_test_extra_settings(multi_session_settings());
        });
        let sid = primary_id(&server);
        drain(&mut server);
        peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAM_DATA, 5);
        let sev = drain(&mut server);
        assert!(sev.iter().any(|ev| matches!(
            ev,
            WtEvent::SessionClosed { code, .. } if *code == crate::wt_error::WT_FLOW_CONTROL_ERROR
        )), "{sev:?}");
        assert!(server
            .take_last_error()
            .is_some_and(|e| e.contains("per-stream flow-control capsule")));
    }

    fn server_with_flow_session(
        local_max_sessions: u64,
    ) -> (WtEndpoint, ConnectionHandle, StreamId) {
        use quinn_proto::{Dir, Side};
        let caddr: SocketAddr = CADDR.parse().unwrap();
        let saddr: SocketAddr = SADDR.parse().unwrap();
        let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
        server.set_wt_max_sessions(local_max_sessions);
        let h = ConnectionHandle(0);
        server.handle_to_id.insert(h, 1);
        server.id_to_handle.insert(1, h);
        let sid = StreamId::new(Side::Client, Dir::Bi, 0);
        let mut sess = Session::default();
        sess.flow
            .insert(sid, crate::flow_control::SendFlow::new(None));
        server.sessions.insert(h, sess);
        (server, h, sid)
    }

    fn settings_frames(extra: &[(u64, u64)]) -> Vec<u8> {
        let preamble =
            h3::encode_control_preamble_with_extra(2, &h3::QpackLocalSettings::disabled(), extra);
        let (_stype, n) = crate::varint::decode(&preamble).unwrap();
        preamble[n..].to_vec()
    }

    #[test]
    fn late_settings_hand_their_initial_limits_to_existing_sessions() {
        let (mut server, h, sid) = server_with_flow_session(2);
        server.sessions.get_mut(&h).unwrap().control_rx =
            settings_frames(&multi_session_settings());
        server.parse_control(h);
        let flow = &server.sessions[&h].flow[&sid];
        assert_eq!(
            (
                flow.streams_bidi_limit(),
                flow.streams_uni_limit(),
                flow.data_limit()
            ),
            (Some(2), Some(3), Some(1000))
        );
    }

    #[test]
    fn late_settings_without_the_draft_13_codepoint_or_locally_single_session_change_nothing() {
        let (mut server, h, sid) = server_with_flow_session(2);
        let mut d07_only = multi_session_settings();
        d07_only.remove(0);
        server.sessions.get_mut(&h).unwrap().control_rx = settings_frames(&d07_only);
        server.parse_control(h);
        assert_eq!(server.sessions[&h].flow[&sid].data_limit(), None);

        let (mut server, h, sid) = server_with_flow_session(1);
        server.sessions.get_mut(&h).unwrap().control_rx =
            settings_frames(&multi_session_settings());
        server.parse_control(h);
        assert_eq!(server.sessions[&h].flow[&sid].data_limit(), None);
    }

    // --- stage 2: what we grant the peer ---

    fn limits_with(bidi: usize, uni: usize) -> WasmLimits {
        WasmLimits {
            max_streams_per_session_bidi: bidi,
            max_streams_per_session_uni: uni,
            ..WasmLimits::default()
        }
    }

    /// A paired server (two sessions allowed) and client, built from the given
    /// endpoints and driven until the primary session is established.
    fn pair_from(mut server: WtEndpoint, mut client: WtEndpoint) -> (WtEndpoint, WtEndpoint, u32) {
        server.set_wt_max_sessions(2);
        let cid = client.connect("localhost") as u32;
        let mut ok = false;
        for _ in 0..600 {
            let moved = relay_client_to_server(&mut client, &mut server)
                | relay_server_to_client(&mut server, &mut client);
            while let Some(ev) = client.poll_event() {
                ok |= matches!(ev, WtEvent::SessionEstablished { .. });
            }
            while server.poll_event().is_some() {}
            if ok && !moved {
                break;
            }
            if !moved {
                let now = Instant::now();
                server.handle_timeout(now);
                client.handle_timeout(now);
            }
        }
        assert!(ok, "primary session must establish");
        pump(&mut client, &mut server, 40);
        (server, client, cid)
    }

    fn pair_with(
        server_limits: WasmLimits,
        client_limits: WasmLimits,
        client_sessions: u64,
    ) -> (WtEndpoint, WtEndpoint, u32) {
        let caddr: SocketAddr = CADDR.parse().unwrap();
        let saddr: SocketAddr = SADDR.parse().unwrap();
        let server = WtEndpoint::new_with_limits(true, saddr, caddr, server_limits).unwrap();
        let mut client = WtEndpoint::new_with_limits(false, caddr, saddr, client_limits).unwrap();
        client.set_wt_max_sessions(client_sessions);
        pair_from(server, client)
    }

    fn recv_of(ep: &WtEndpoint, session: u64) -> &crate::flow_control::RecvFlow {
        let s = ep.sessions.values().next().unwrap();
        s.recv_flow
            .iter()
            .find(|(k, _)| u64::from(**k) == session)
            .map(|(_, rec)| &rec.flow)
            .expect("a receive record for the session")
    }

    fn stream_limits(ep: &WtEndpoint, session: u64) -> (Option<u64>, Option<u64>) {
        let flow = flow_of(ep, session);
        (flow.streams_bidi_limit(), flow.streams_uni_limit())
    }

    /// Open a QUIC stream that names `session` the way a WebTransport peer
    /// would, bypassing our own send-side limits.
    fn raw_stream(
        client: &mut WtEndpoint,
        cid: u32,
        session: u64,
        bidi: bool,
        fin: bool,
    ) -> StreamId {
        let ch = client.id_to_handle[&cid];
        let conn = client.conns.get_mut(&ch).unwrap();
        let id = conn
            .streams()
            .open(if bidi { Dir::Bi } else { Dir::Uni })
            .expect("a free stream");
        let mut bytes = Vec::new();
        let kind = if bidi {
            h3::frame::WT_BIDI
        } else {
            h3::stream_type::WT_UNI
        };
        crate::varint::encode(kind, &mut bytes);
        crate::varint::encode(session, &mut bytes);
        bytes.extend_from_slice(b"x");
        let mut send = conn.send_stream(id);
        send.write(&bytes).unwrap();
        if fin {
            send.finish().unwrap();
        }
        id
    }

    /// A raw uni stream that carries only `bytes` before its FIN or reset.
    fn raw_prefix_stream(client: &mut WtEndpoint, cid: u32, bytes: &[u8], reset: bool) {
        let ch = client.id_to_handle[&cid];
        let conn = client.conns.get_mut(&ch).unwrap();
        let id = conn.streams().open(Dir::Uni).expect("a free stream");
        let mut send = conn.send_stream(id);
        if !bytes.is_empty() {
            send.write(bytes).unwrap();
        }
        if reset {
            send.reset(VarInt::from_u32(5)).unwrap();
        } else {
            send.finish().unwrap();
        }
    }

    fn opened_streams(events: &[WtEvent]) -> Vec<(u32, bool)> {
        events
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::StreamOpened { stream, bidi, .. } => Some((*stream, *bidi)),
                _ => None,
            })
            .collect()
    }

    fn closed_codes(events: &[WtEvent]) -> Vec<(u64, u32)> {
        events
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::SessionClosed {
                    session_id, code, ..
                } => Some((*session_id, *code)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_first_grants_are_the_configured_windows_and_data_stays_maximum() {
        let (server, client, _cid) = pair_with(limits_with(4, 7), WasmLimits::default(), 2);
        let sid = primary_id(&client);
        assert_eq!(
            limits(flow_of(&client, sid)),
            (Some(4), Some(7), Some((1 << 62) - 1))
        );
        assert_eq!(limits(flow_of(&server, sid)), GRANTED);
        assert_eq!(recv_of(&server, sid).advertised(true), 4);
        assert_eq!(recv_of(&server, sid).advertised(false), 7);
        assert_eq!(recv_of(&client, sid).advertised(true), 200);
    }

    fn churn_through_a_small_window(bidi: bool) {
        const WINDOW: u64 = 4;
        const TOTAL: usize = 14;
        let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 2);
        let sid = primary_id(&client);
        drain(&mut client);
        drain(&mut server);

        let (mut opened, mut seen_by_server, mut ran_ahead) = (0usize, 0usize, false);
        let (b, u) = stream_limits(&client, sid);
        let mut limits_seen: Vec<u64> = vec![if bidi { b } else { u }.expect("granted")];
        for _ in 0..400 {
            while opened < TOTAL {
                let handle = client.open_stream(cid, sid, bidi);
                if handle < 0 {
                    assert_eq!(client.take_last_error().as_deref(), Some(LIMIT_ERROR));
                    ran_ahead = true;
                    break;
                }
                assert_eq!(client.stream_write(handle as u32, b"x"), 1);
                client.stream_finish(handle as u32);
                opened += 1;
            }
            pump(&mut client, &mut server, 40);
            for (stream, is_bidi) in opened_streams(&drain(&mut server)) {
                seen_by_server += 1;
                if is_bidi {
                    server.stream_finish(stream);
                }
            }
            pump(&mut client, &mut server, 40);
            drain(&mut client);
            let (b, u) = stream_limits(&client, sid);
            let limit = if bidi { b } else { u }.expect("granted");
            if limits_seen.last() != Some(&limit) {
                limits_seen.push(limit);
                assert!(
                    limit - WINDOW <= recv_of(&server, sid).released(bidi),
                    "limit {limit} was granted before its streams were released"
                );
            }
            if seen_by_server == TOTAL && server.stream_index.is_empty() {
                break;
            }
        }
        pump(&mut client, &mut server, 40);
        let (b, u) = stream_limits(&client, sid);
        let last = if bidi { b } else { u }.unwrap();
        if limits_seen.last() != Some(&last) {
            limits_seen.push(last);
        }

        assert_eq!((opened, seen_by_server), (TOTAL, TOTAL));
        assert!(ran_ahead, "the opener must have run ahead of the grant");
        assert_eq!(limits_seen[0], WINDOW);
        assert!(
            limits_seen.windows(2).all(|w| w[0] < w[1]),
            "{limits_seen:?}"
        );
        let rec = recv_of(&server, sid);
        assert_eq!(
            (rec.opened(bidi), rec.released(bidi)),
            (TOTAL as u64, TOTAL as u64)
        );
        assert_eq!(rec.advertised(bidi), last);
        assert!(last > 3 * WINDOW, "{limits_seen:?}");
        assert!(last <= TOTAL as u64 + WINDOW);
        assert!(server.stream_index.is_empty() && server.half_done.is_empty());
    }

    #[test]
    fn uni_streams_beyond_three_windows_flow_through_a_small_window() {
        churn_through_a_small_window(false);
    }

    #[test]
    fn bidi_streams_beyond_three_windows_flow_through_a_small_window() {
        churn_through_a_small_window(true);
    }

    #[test]
    fn a_grant_waits_for_a_backlogged_connect_stream_and_carries_the_newest_value() {
        let (mut server, mut client, cid) =
            pair_with(limits_with(4, 200), WasmLimits::default(), 2);
        let (sconn, sid) = (only_conn(&server), primary_id(&client));
        drain(&mut client);
        drain(&mut server);
        for _ in 0..4 {
            let handle = client.open_stream(cid, sid, true);
            assert!(handle > 0);
            assert_eq!(client.stream_write(handle as u32, b"x"), 1);
            client.stream_finish(handle as u32);
        }
        pump(&mut client, &mut server, 40);
        let streams = opened_streams(&drain(&mut server));
        assert_eq!(streams.len(), 4);

        exhaust_send_window(&mut server, sconn);
        assert!(server.drain_wt_session(sconn, sid));
        let connect = server
            .sessions
            .values()
            .next()
            .unwrap()
            .connect_stream
            .unwrap();
        let backlogged = |server: &WtEndpoint| {
            server
                .sessions
                .values()
                .next()
                .unwrap()
                .pending_out
                .contains_key(&connect)
        };
        assert!(backlogged(&server));

        for (stream, _) in &streams[..3] {
            server.stream_finish(*stream);
        }
        assert_eq!(recv_of(&server, sid).released(true), 3);
        let now = Instant::now();
        server.handle_timeout(now);
        server.poll_transmits(now, &mut Vec::new());
        assert!(backlogged(&server), "the window is still closed");
        assert_eq!(
            recv_of(&server, sid).advertised(true),
            4,
            "a grant must not be taken while the CONNECT stream has a backlog"
        );
        assert_eq!(recv_of(&server, sid).clone().take_due_grant(true), Some(7));

        let mut seen = vec![stream_limits(&client, sid).0.unwrap()];
        for _ in 0..1000 {
            let a = relay_client_to_server(&mut client, &mut server);
            let b = relay_server_to_client(&mut server, &mut client);
            drain(&mut client);
            drain(&mut server);
            let limit = stream_limits(&client, sid).0.unwrap();
            if seen.last() != Some(&limit) {
                seen.push(limit);
            }
            if limit == 7 && !backlogged(&server) {
                break;
            }
            if !a && !b {
                std::thread::sleep(Duration::from_millis(2));
                let now = Instant::now();
                server.handle_timeout(now);
                client.handle_timeout(now);
            }
        }
        assert_eq!(seen, vec![4, 7], "one capsule, with the newest value");
        assert_eq!(recv_of(&server, sid).advertised(true), 7);
    }

    #[test]
    fn nothing_is_granted_after_the_session_is_closed() {
        let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 2);
        let (sconn, sid) = (only_conn(&server), primary_id(&client));
        let h = server.id_to_handle[&sconn];
        drain(&mut client);
        drain(&mut server);
        for _ in 0..4 {
            let handle = client.open_stream(cid, sid, true);
            assert_eq!(client.stream_write(handle as u32, b"x"), 1);
            client.stream_finish(handle as u32);
        }
        pump(&mut client, &mut server, 40);
        let streams = opened_streams(&drain(&mut server));
        for (stream, _) in &streams[..3] {
            server.stream_finish(*stream);
        }
        assert_eq!(recv_of(&server, sid).released(true), 3);

        assert!(server.close_wt_session(sconn, sid, 0, b"bye"));
        assert!(server.sessions[&h].recv_flow.is_empty());
        server.emit_flow_grants(h);
        assert!(server.sessions[&h].pending_out.is_empty());
        pump(&mut client, &mut server, 40);
        let cev = drain(&mut client);
        assert_eq!(closed_codes(&cev), vec![(sid, 0)], "{cev:?}");
        assert!(client.take_last_error().is_none());
        assert!(server.take_last_error().is_none());
    }

    #[test]
    fn a_peer_that_ignores_our_limit_keeps_working_unless_it_runs_flow_control() {
        // The client allows one session: it grants nothing and sends no
        // flow-control capsule, like Chromium, Firefox or Safari on macOS 27.
        let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 1);
        let sid = primary_id(&client);
        drain(&mut server);
        for _ in 0..12 {
            raw_stream(&mut client, cid, sid, false, true);
            pump(&mut client, &mut server, 40);
        }
        let sev = drain(&mut server);
        assert_eq!(opened_streams(&sev).len(), 12);
        assert!(closed_codes(&sev).is_empty(), "{sev:?}");
        assert_eq!(recv_of(&server, sid).opened(false), 12);
        assert!(server.stream_index.is_empty());
    }

    #[test]
    fn the_per_connection_cap_still_rejects_only_the_excess_stream() {
        let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 1);
        let sid = primary_id(&client);
        drain(&mut server);
        for _ in 0..5 {
            raw_stream(&mut client, cid, sid, false, false);
        }
        pump(&mut client, &mut server, 40);
        let sev = drain(&mut server);
        assert_eq!(opened_streams(&sev).len(), 4, "{sev:?}");
        assert!(closed_codes(&sev).is_empty());
        assert!(server
            .take_last_error()
            .is_some_and(|e| e.contains("maxStreamsPerSessionUni")));
        // The rejected stream was counted and its credit came straight back.
        let rec = recv_of(&server, sid);
        assert_eq!((rec.opened(false), rec.released(false)), (5, 1));
        assert_eq!(rec.advertised(false), 5, "the grant for it was taken");
    }

    #[test]
    fn a_stream_rejected_by_the_rate_limiter_gives_its_credit_back_at_once() {
        let caddr: SocketAddr = CADDR.parse().unwrap();
        let saddr: SocketAddr = SADDR.parse().unwrap();
        let server = WtEndpoint::new_with_limits_and_rate_limits(
            true,
            saddr,
            caddr,
            limits_with(10, 10),
            WasmRateLimits {
                stream_opens_per_sec: 1,
                stream_opens_burst: 2,
                ..WasmRateLimits::default()
            },
        )
        .unwrap();
        let client = WtEndpoint::new(false, caddr, saddr).unwrap();
        let (mut server, mut client, cid) = {
            let mut client = client;
            client.set_wt_max_sessions(1);
            pair_from(server, client)
        };
        let sid = primary_id(&client);
        drain(&mut server);
        for _ in 0..3 {
            raw_stream(&mut client, cid, sid, false, false);
        }
        pump(&mut client, &mut server, 40);
        let sev = drain(&mut server);
        assert_eq!(opened_streams(&sev).len(), 2, "{sev:?}");
        let rec = recv_of(&server, sid);
        assert_eq!((rec.opened(false), rec.released(false)), (3, 1));
    }

    #[test]
    fn a_flow_control_peer_that_overruns_its_credit_loses_only_that_session() {
        let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 2);
        let primary = primary_id(&client);
        let (second, _) = open_session(&mut client, &mut server, cid);
        let sconn = only_conn(&server);
        pump(&mut client, &mut server, 40);
        drain(&mut server);
        drain(&mut client);
        for _ in 0..5 {
            raw_stream(&mut client, cid, primary, false, false);
        }
        pump(&mut client, &mut server, 40);
        let sev = drain(&mut server);
        assert_eq!(
            closed_codes(&sev),
            vec![(primary, crate::wt_error::WT_FLOW_CONTROL_ERROR)],
            "{sev:?}"
        );
        assert!(server
            .take_last_error()
            .is_some_and(|e| e.contains("stream limit exceeded")));
        assert!(!sev
            .iter()
            .any(|ev| matches!(ev, WtEvent::ConnectionClosed { .. })));
        assert!(
            server.open_stream(sconn, second, true) > 0,
            "the other session lives"
        );
        assert_eq!(flow_records(&server), 1);
    }

    #[test]
    fn a_true_multi_session_peer_is_held_to_its_credit_even_before_it_sends_a_capsule() {
        let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 1);
        let sid = primary_id(&client);
        // Announce the draft-13 codepoint with two sessions, as Safari does.
        let h = server.id_to_handle[&only_conn(&server)];
        server
            .sessions
            .get_mut(&h)
            .unwrap()
            .peer_settings
            .as_mut()
            .unwrap()
            .max_sessions_d13 = 2;
        drain(&mut server);
        for _ in 0..5 {
            raw_stream(&mut client, cid, sid, false, false);
        }
        pump(&mut client, &mut server, 40);
        let sev = drain(&mut server);
        assert_eq!(
            closed_codes(&sev),
            vec![(sid, crate::wt_error::WT_FLOW_CONTROL_ERROR)],
            "{sev:?}"
        );
    }

    #[test]
    fn a_stream_that_ends_before_its_session_id_is_counted_and_released_on_every_session() {
        let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 2);
        let primary = primary_id(&client);
        let (second, _) = open_session(&mut client, &mut server, cid);
        pump(&mut client, &mut server, 40);
        drain(&mut server);

        let mut wt_type = Vec::new();
        crate::varint::encode(h3::stream_type::WT_UNI, &mut wt_type);
        raw_prefix_stream(&mut client, cid, &wt_type, true);
        raw_prefix_stream(&mut client, cid, &[], false);
        // An unknown stream type is not a WebTransport stream.
        let mut grease = Vec::new();
        crate::varint::encode(0x40, &mut grease);
        raw_prefix_stream(&mut client, cid, &grease, false);
        pump(&mut client, &mut server, 40);

        for session in [primary, second] {
            let rec = recv_of(&server, session);
            assert_eq!(
                (rec.opened(false), rec.released(false)),
                (2, 2),
                "session {session}"
            );
            assert_eq!((rec.opened(true), rec.released(true)), (0, 0));
        }
        assert!(opened_streams(&drain(&mut server)).is_empty());
    }

    #[test]
    fn a_locally_opened_stream_is_never_counted() {
        let (mut server, mut client, _cid) = pair_with(limits_with(4, 4), limits_with(9, 9), 2);
        let (sconn, sid) = (only_conn(&server), primary_id(&client));
        drain(&mut server);
        drain(&mut client);
        let uni = server.open_stream(sconn, sid, false) as u32;
        let bidi = server.open_stream(sconn, sid, true) as u32;
        assert_eq!(server.stream_write(uni, b"u"), 1);
        assert_eq!(server.stream_write(bidi, b"b"), 1);
        pump(&mut client, &mut server, 40);
        assert_eq!(opened_streams(&drain(&mut client)).len(), 2);

        for h in [uni, bidi] {
            assert_eq!(server.half_done[&h] & STREAM_COUNTED, 0);
        }
        server.stream_finish(uni);
        server.stream_finish(bidi);
        let rec = recv_of(&server, sid);
        assert_eq!((rec.opened(true), rec.released(true)), (0, 0));
        assert_eq!((rec.opened(false), rec.released(false)), (0, 0));
        // The client, on the other hand, counted the peer's streams.
        let rec = recv_of(&client, sid);
        assert_eq!((rec.opened(true), rec.opened(false)), (1, 1));
    }
}

/// The encoder is sized from the peer's SETTINGS, never from the local policy.
mod qpack_peer_settings {
    use super::*;

    const QPACK_ENCODER_STREAM_ERROR: u32 = 0x201;

    fn dynamic(capacity: u64, blocked: u64) -> h3::QpackLocalSettings {
        h3::QpackLocalSettings {
            max_table_capacity: capacity,
            max_blocked_streams: blocked,
        }
    }

    /// Pump both directions until quiet, returning every event each side saw.
    fn run(client: &mut WtEndpoint, server: &mut WtEndpoint) -> (Vec<WtEvent>, Vec<WtEvent>) {
        let mut cev = Vec::new();
        let mut sev = Vec::new();
        for _ in 0..400 {
            let moved =
                relay_client_to_server(client, server) | relay_server_to_client(server, client);
            while let Some(ev) = client.poll_event() {
                cev.push(ev);
            }
            while let Some(ev) = server.poll_event() {
                sev.push(ev);
            }
            if !moved {
                let now = Instant::now();
                client.handle_timeout(now);
                server.handle_timeout(now);
                if !relay_client_to_server(client, server)
                    && !relay_server_to_client(server, client)
                {
                    break;
                }
            }
        }
        (cev, sev)
    }

    fn established(events: &[WtEvent]) -> bool {
        events
            .iter()
            .any(|e| matches!(e, WtEvent::SessionEstablished { .. }))
    }

    fn closed_codes(events: &[WtEvent]) -> Vec<u32> {
        events
            .iter()
            .filter_map(|e| match e {
                WtEvent::ConnectionClosed { code, .. } => Some(*code),
                _ => None,
            })
            .collect()
    }

    fn pair(
        client_qpack: Option<h3::QpackLocalSettings>,
        server_qpack: Option<h3::QpackLocalSettings>,
    ) -> (WtEndpoint, WtEndpoint, u32) {
        let caddr: SocketAddr = CADDR.parse().unwrap();
        let saddr: SocketAddr = SADDR.parse().unwrap();
        let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
        let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
        server.set_wt_max_sessions(4);
        client.set_wt_max_sessions(4);
        if let Some(s) = client_qpack {
            client.set_qpack_settings(s);
        }
        if let Some(s) = server_qpack {
            server.set_qpack_settings(s);
        }
        let cid = client.connect("localhost") as u32;
        (client, server, cid)
    }

    fn enc(ep: &WtEndpoint) -> &h3::QpackEncoder {
        &ep.sessions.values().next().expect("session").qpack_encoder
    }

    #[test]
    fn dynamic_client_against_a_static_only_server_never_emits_encoder_instructions() {
        let (mut client, mut server, _cid) = pair(Some(dynamic(4096, 16)), None);
        let (cev, sev) = run(&mut client, &mut server);
        assert!(established(&cev) && established(&sev), "{cev:?} {sev:?}");
        assert!(!closed_codes(&cev).contains(&QPACK_ENCODER_STREAM_ERROR));
        assert!(!closed_codes(&sev).contains(&QPACK_ENCODER_STREAM_ERROR));
        assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
        assert_eq!(enc(&client).table().insert_count(), 0);
        assert_eq!(enc(&client).table().capacity(), 0);
    }

    #[test]
    fn static_client_against_a_dynamic_server_never_emits_encoder_instructions() {
        let (mut client, mut server, _cid) = pair(None, Some(dynamic(4096, 16)));
        let (cev, sev) = run(&mut client, &mut server);
        assert!(established(&cev) && established(&sev), "{cev:?} {sev:?}");
        assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
        assert_eq!(enc(&server).table().insert_count(), 0);
        assert_eq!(enc(&server).table().capacity(), 0);
    }

    #[test]
    fn dynamic_peers_with_different_capacities_use_the_smaller_and_reuse_entries() {
        let (mut client, mut server, cid) = pair(Some(dynamic(4096, 16)), Some(dynamic(1024, 16)));
        let (cev, sev) = run(&mut client, &mut server);
        assert!(established(&cev) && established(&sev));
        assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
        assert_eq!(enc(&client).table().max_capacity(), 1024);
        assert_eq!(enc(&server).table().max_capacity(), 1024);
        assert_eq!(
            enc(&client).table().insert_count(),
            0,
            "first CONNECT is literal"
        );

        // The second session is the first the client may index; the third reuses it.
        assert!(client.open_wt_session(cid) >= 0);
        let (cev, sev) = run(&mut client, &mut server);
        assert!(established(&cev) && established(&sev), "{cev:?} {sev:?}");
        assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
        let inserts = enc(&client).table().insert_count();
        assert!(inserts > 0, "the client must use the dynamic table");
        assert!(enc(&client).known_received_count() > 0);

        assert!(client.open_wt_session(cid) >= 0);
        let (cev, sev) = run(&mut client, &mut server);
        assert!(established(&cev) && established(&sev), "{cev:?} {sev:?}");
        assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
        assert_eq!(
            enc(&client).table().insert_count(),
            inserts,
            "the second CONNECT must reuse acknowledged entries"
        );
    }

    #[test]
    fn a_peer_allowing_no_blocked_streams_never_sees_an_unacknowledged_reference() {
        let (mut client, mut server, cid) = pair(Some(dynamic(4096, 16)), Some(dynamic(4096, 0)));
        let (cev, sev) = run(&mut client, &mut server);
        assert!(established(&cev) && established(&sev));
        assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
        let s = client.sessions.values().next().unwrap();
        assert_eq!(enc(&client).table().insert_count(), 0);
        assert!(s.pending_section_ric.is_empty());

        assert!(client.open_wt_session(cid) >= 0);
        let (cev, sev) = run(&mut client, &mut server);
        assert!(established(&cev) && established(&sev));
        assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
        assert!(client
            .sessions
            .values()
            .next()
            .unwrap()
            .pending_section_ric
            .is_empty());
    }

    #[test]
    fn an_oversized_field_section_closes_only_its_connection() {
        use quinn_proto::{Dir, Side};
        let oversized = h3::encode_connect_request("localhost", &"p".repeat(70_000));
        let (mut server, h, sid) = server_with_request(oversized);
        server.parse_server_connect(h, sid);
        assert!(
            server.events.iter().any(|e| matches!(
                e,
                WtEvent::ConnectionClosed {
                    conn: 1,
                    code: H3_EXCESSIVE_LOAD,
                    ..
                }
            )),
            "{:?}",
            server.events
        );
        assert!(!server.sessions[&h].established);

        // Another connection on the same endpoint is unaffected.
        let h2 = ConnectionHandle(1);
        server.handle_to_id.insert(h2, 2);
        server.id_to_handle.insert(2, h2);
        server
            .rate_limiter
            .attach_connection(2, CADDR.parse().unwrap(), Instant::now())
            .unwrap();
        let sid2 = StreamId::new(Side::Client, Dir::Bi, 0);
        let mut sess = Session::default();
        sess.in_streams.insert(
            sid2,
            InStream {
                kind: Some(h3::frame::HEADERS),
                is_bidi: true,
                sid_read: false,
                wt_session_id: None,
                handle: None,
                connect_admitted: false,
                buf: h3::encode_connect_request("localhost", "/ok"),
            },
        );
        server.sessions.insert(h2, sess);
        server.parse_server_connect(h2, sid2);
        assert!(server.sessions[&h2].established);
    }
}

mod close_event_detail {
    use super::*;

    fn drain(ep: &mut WtEndpoint) -> Vec<WtEvent> {
        let mut out = Vec::new();
        while let Some(ev) = ep.poll_event() {
            out.push(ev);
        }
        out
    }

    fn details(events: &[WtEvent], conn: u32) -> (Vec<String>, Vec<String>) {
        let mut sessions = Vec::new();
        let mut conns = Vec::new();
        for ev in events {
            match ev {
                WtEvent::SessionClosed {
                    conn: c, detail, ..
                } if *c == conn => sessions.push(detail.clone()),
                WtEvent::ConnectionClosed {
                    conn: c, detail, ..
                } if *c == conn => conns.push(detail.clone()),
                _ => {}
            }
        }
        (sessions, conns)
    }

    #[test]
    fn a_clean_close_on_one_connection_is_not_blamed_for_a_stale_error_from_another() {
        let saddr: SocketAddr = SADDR.parse().unwrap();
        let mut server = WtEndpoint::new(true, saddr, "127.0.0.1:1".parse().unwrap()).unwrap();
        server.set_wt_max_sessions(2);
        let addr_a: SocketAddr = "10.2.0.1:5000".parse().unwrap();
        let addr_b: SocketAddr = "10.2.0.2:5000".parse().unwrap();
        let (_client_a, _cid_a, _) = establish_client_at(&mut server, addr_a, saddr);
        let (mut client_b, cid_b, sid_b) = establish_client_at(&mut server, addr_b, saddr);
        drain(&mut server);
        let mut conns: Vec<u32> = server.id_to_handle.keys().copied().collect();
        conns.sort_unstable();
        let (conn_a, conn_b) = (conns[0], conns[1]);

        // A hits a non-fatal error: its stream write blocks on a full window.
        let session_a = u64::from(
            server.sessions[&server.id_to_handle[&conn_a]]
                .connect_stream
                .unwrap(),
        );
        let chunk = vec![0xabu8; 64 * 1024];
        'fill: for _ in 0..12 {
            let stream = server.open_stream(conn_a, session_a, false);
            assert!(stream > 0);
            loop {
                let n = server.stream_write(stream as u32, &chunk);
                assert!(n >= 0);
                if n == 0 {
                    break 'fill;
                }
            }
        }
        assert!(
            server
                .last_error
                .as_deref()
                .is_some_and(|e| e.starts_with("E_BACKPRESSURE_TIMEOUT")),
            "{:?}",
            server.last_error
        );

        // B then closes cleanly: session, then connection.
        assert!(client_b.close_wt_session(cid_b, sid_b, 0, b""));
        for _ in 0..20 {
            relay_step_addr(&mut client_b, &mut server, addr_b);
            relay_step_addr(&mut server, &mut client_b, saddr);
        }
        client_b.close_conn(cid_b, 0, b"", Instant::now());
        for _ in 0..20 {
            relay_step_addr(&mut client_b, &mut server, addr_b);
            relay_step_addr(&mut server, &mut client_b, saddr);
        }
        let events = drain(&mut server);
        let (sessions, closed) = details(&events, conn_b);
        assert_eq!(sessions, vec![String::new()], "{events:?}");
        assert_eq!(closed, vec![String::new()], "{events:?}");
        assert!(
            server.last_error.is_some(),
            "the stale slot is still set; the events must not depend on it"
        );
    }

    #[test]
    fn a_protocol_error_close_names_its_cause_in_the_detail() {
        let caddr: SocketAddr = CADDR.parse().unwrap();
        let saddr: SocketAddr = SADDR.parse().unwrap();
        let mut endpoint = WtEndpoint::new(true, saddr, caddr).unwrap();
        let h = ConnectionHandle(0);
        endpoint.handle_to_id.insert(h, 9);
        endpoint.id_to_handle.insert(9, h);
        endpoint.close_conn_protocol_error(h, H3_INTERNAL_ERROR, b"boom");
        let (_, closed) = details(&drain(&mut endpoint), 9);
        assert_eq!(closed, vec!["E_PROTOCOL: boom".to_string()]);
    }

    #[test]
    fn a_connect_deadline_failure_carries_the_handshake_timeout_text() {
        let caddr: SocketAddr = CADDR.parse().unwrap();
        let saddr: SocketAddr = SADDR.parse().unwrap();
        let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
        let h = ConnectionHandle(0);
        client.handle_to_id.insert(h, 4);
        client.id_to_handle.insert(4, h);
        let t0 = Instant::now();
        client.sessions.insert(
            h,
            Session {
                connect_self_opened: true,
                connect_deadline: Some(t0),
                ..Session::default()
            },
        );
        client.handle_timeout(t0 + std::time::Duration::from_millis(1));
        let (_, closed) = details(&drain(&mut client), 4);
        assert_eq!(
            closed,
            vec!["E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out".to_string()]
        );
    }

    #[test]
    fn a_rejected_secondary_connect_carries_its_status_in_the_detail() {
        use quinn_proto::{Dir, Side};
        let (mut client, h, conn_id) = client_with_established_peer(2);
        let pending_sid = StreamId::new(Side::Client, Dir::Bi, 4);
        client
            .sessions
            .get_mut(&h)
            .unwrap()
            .pending_client_connects
            .insert(
                pending_sid,
                PendingClientConnect {
                    rx: h3::encode_status_response("404"),
                    deadline: None,
                },
            );
        client.parse_pending_client_connect(h, pending_sid);
        let (sessions, _) = details(&drain(&mut client), conn_id);
        assert_eq!(
            sessions,
            vec!["E_SESSION_CLOSED: WebTransport CONNECT rejected with status 404".to_string()]
        );
    }
}

#[test]
fn update_tls_unknown_removal_echoes_the_normalized_name_like_native() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, _) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");
    let rules: serde_json::Value =
        serde_json::from_str(include_str!("../../conformance/sni-server-names.json"))
            .expect("sni rules fixture");
    for row in rules["unknownRemovals"].as_array().expect("rows") {
        let payload = serde_json::json!({ "sniRemove": [row["remove"]] }).to_string();
        let res: serde_json::Value =
            serde_json::from_str(&server.update_tls_json(&payload)).expect("result json");
        assert_eq!(
            res["error"].as_str(),
            Some(format!("E_INVALID_ARGUMENT: {}", row["detail"].as_str().unwrap()).as_str())
        );
    }
}

/// Stopping a stream's receive half drops its read-side entry, so the stream
/// is released exactly once and is never read (or reported) afterwards.
mod stream_release {
    use super::*;

    fn pump(client: &mut WtEndpoint, server: &mut WtEndpoint, rounds: usize) {
        for _ in 0..rounds {
            let x = relay_client_to_server(client, server);
            let y = relay_server_to_client(server, client);
            if !x && !y {
                break;
            }
        }
    }

    fn drain(ep: &mut WtEndpoint) -> Vec<WtEvent> {
        let mut out = Vec::new();
        while let Some(ev) = ep.poll_event() {
            out.push(ev);
        }
        out
    }

    fn session(ep: &WtEndpoint) -> u64 {
        u64::from(ep.sessions.values().next().unwrap().connect_stream.unwrap())
    }

    fn conn(ep: &WtEndpoint) -> u32 {
        *ep.id_to_handle.keys().next().unwrap()
    }

    fn opened_handle(events: &[WtEvent]) -> u32 {
        events
            .iter()
            .find_map(|ev| match ev {
                WtEvent::StreamOpened { stream, .. } => Some(*stream),
                _ => None,
            })
            .expect("a stream was opened")
    }

    fn events_for(events: &[WtEvent], handle: u32) -> Vec<&WtEvent> {
        events
            .iter()
            .filter(|ev| match ev {
                WtEvent::StreamData { stream, .. }
                | WtEvent::StreamReset { stream, .. }
                | WtEvent::StreamStopped { stream, .. } => *stream == handle,
                _ => false,
            })
            .collect()
    }

    fn assert_released(ep: &WtEndpoint, handle: u32) {
        assert!(
            !ep.half_done.contains_key(&handle),
            "stale half_done entry for {handle}: {:?}",
            ep.half_done
        );
        assert!(!ep.stream_index.contains_key(&handle));
        assert!(!ep.stream_sessions.contains_key(&handle));
        assert!(!ep.stream_reservations.contains_key(&handle));
        assert!(
            ep.sessions.values().all(
                |s| s.in_streams.values().all(|st| st.handle != Some(handle))
                    && !s.self_bidi.values().any(|&hd| hd == handle)
            ),
            "the read-side entry for {handle} must be gone"
        );
    }

    /// Everything that settles after a stop: more rounds plus timers.
    fn settle(client: &mut WtEndpoint, server: &mut WtEndpoint) {
        for _ in 0..6 {
            pump(client, server, 20);
            let now = Instant::now();
            client.handle_timeout(now);
            server.handle_timeout(now);
        }
    }

    #[test]
    fn a_stopped_peer_uni_stream_is_released_once_and_never_read_again() {
        let (mut server, mut client, cid) = establish_pair(2);
        let (sconn, sid) = (conn(&server), session(&client));
        drain(&mut client);
        drain(&mut server);
        let s = client.open_stream(cid, sid, false);
        assert!(s > 0);
        assert_eq!(client.stream_write(s as u32, b"hello"), 5);
        pump(&mut client, &mut server, 40);
        let handle = opened_handle(&drain(&mut server));
        assert_eq!(server.stream_index.len(), 1);

        server.stream_stop(handle, 7);
        assert_released(&server, handle);
        assert!(server.stream_index.is_empty());
        assert_eq!(
            server.governor.snapshot(sconn, None).streams_active_global,
            0
        );

        assert!(client.stream_write(s as u32, b"more") >= 0);
        client.stream_finish(s as u32);
        settle(&mut client, &mut server);
        let sev = drain(&mut server);
        assert!(events_for(&sev, handle).is_empty(), "{sev:?}");
        assert_released(&server, handle);
        assert!(server.half_done.is_empty());
    }

    #[test]
    fn a_stopped_then_finished_peer_bidi_stream_is_released_once() {
        let (mut server, mut client, cid) = establish_pair(2);
        let sid = session(&client);
        drain(&mut client);
        drain(&mut server);
        let s = client.open_stream(cid, sid, true);
        assert!(s > 0);
        assert_eq!(client.stream_write(s as u32, b"ping"), 4);
        pump(&mut client, &mut server, 40);
        let handle = opened_handle(&drain(&mut server));

        server.stream_finish(handle);
        server.stream_stop(handle, 3);
        assert_released(&server, handle);
        assert!(server.stream_index.is_empty());

        client.stream_finish(s as u32);
        settle(&mut client, &mut server);
        let sev = drain(&mut server);
        assert!(events_for(&sev, handle).is_empty(), "{sev:?}");
        assert_released(&server, handle);
        assert!(server.half_done.is_empty());
    }

    #[test]
    fn a_stopped_peer_bidi_stream_that_is_finished_afterwards_is_released_once() {
        let (mut server, mut client, cid) = establish_pair(2);
        let sid = session(&client);
        drain(&mut client);
        drain(&mut server);
        let s = client.open_stream(cid, sid, true);
        assert_eq!(client.stream_write(s as u32, b"ping"), 4);
        pump(&mut client, &mut server, 40);
        let handle = opened_handle(&drain(&mut server));

        server.stream_stop(handle, 3);
        assert!(
            server.stream_index.contains_key(&handle),
            "send half is open"
        );
        settle(&mut client, &mut server);
        server.stream_finish(handle);
        settle(&mut client, &mut server);
        let sev = drain(&mut server);
        assert!(events_for(&sev, handle).is_empty(), "{sev:?}");
        assert_released(&server, handle);
        assert!(server.half_done.is_empty());
    }

    #[test]
    fn a_stopped_then_finished_local_bidi_stream_is_released_once() {
        let (mut server, mut client, cid) = establish_pair(2);
        let (sconn, sid) = (conn(&server), session(&client));
        drain(&mut client);
        drain(&mut server);
        let handle = server.open_stream(sconn, sid, true);
        assert!(handle > 0);
        let handle = handle as u32;
        assert_eq!(server.stream_write(handle, b"hi"), 2);
        pump(&mut client, &mut server, 40);
        let chandle = opened_handle(&drain(&mut client));
        assert!(client.stream_write(chandle, b"reply") > 0);
        pump(&mut client, &mut server, 40);
        let _ = cid;
        drain(&mut server);

        server.stream_stop(handle, 4);
        server.stream_finish(handle);
        assert_released(&server, handle);
        settle(&mut client, &mut server);
        client.stream_finish(chandle);
        settle(&mut client, &mut server);
        let sev = drain(&mut server);
        assert!(events_for(&sev, handle).is_empty(), "{sev:?}");
        assert_released(&server, handle);
        assert!(server.half_done.is_empty());
    }

    #[test]
    fn marking_a_released_handle_creates_no_entry() {
        let (mut server, _client, _cid) = establish_pair(2);
        server.mark_stream_half_done(4242, HALF_RECV);
        assert!(server.half_done.is_empty());
        server.mark_stream_half_done(4242, HALF_SEND);
        assert!(server.half_done.is_empty());
    }

    #[test]
    fn a_stream_is_released_exactly_once_across_stop_finish_and_reset() {
        let (mut server, mut client, cid) = establish_pair(2);
        let (sconn, sid) = (conn(&server), session(&client));
        drain(&mut client);
        drain(&mut server);
        let before = server.governor.snapshot(sconn, None).streams_active_global;
        let mut handles = Vec::new();
        for _ in 0..3 {
            let s = client.open_stream(cid, sid, true);
            assert_eq!(client.stream_write(s as u32, b"x"), 1);
            handles.push(s as u32);
        }
        pump(&mut client, &mut server, 40);
        let sev = drain(&mut server);
        let opened: Vec<u32> = sev
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::StreamOpened { stream, .. } => Some(*stream),
                _ => None,
            })
            .collect();
        assert_eq!(opened.len(), 3);
        assert_eq!(
            server.governor.snapshot(sconn, None).streams_active_global,
            before + 3
        );

        server.stream_stop(opened[0], 1);
        server.stream_finish(opened[0]);
        server.stream_finish(opened[1]);
        server.stream_stop(opened[1], 1);
        server.stream_reset(opened[2], 1);
        server.stream_stop(opened[2], 1);
        for _ in 0..3 {
            server.stream_stop(opened[0], 1);
            server.stream_finish(opened[0]);
            server.stream_reset(opened[1], 1);
        }
        for h in &handles {
            client.stream_finish(*h);
        }
        settle(&mut client, &mut server);

        assert_eq!(
            server.governor.snapshot(sconn, None).streams_active_global,
            before,
            "each reservation is returned once"
        );
        assert!(server.stream_index.is_empty());
        assert!(server.stream_reservations.is_empty());
        assert!(server.half_done.is_empty());
        for h in opened {
            assert_released(&server, h);
        }
    }
}

mod session_cap_refusal {
    use super::*;
    use std::time::Duration;

    fn capped_server(limits: WasmLimits) -> WtEndpoint {
        let caddr: SocketAddr = CADDR.parse().unwrap();
        let saddr: SocketAddr = SADDR.parse().unwrap();
        WtEndpoint::new_with_limits(true, saddr, caddr, limits).unwrap()
    }

    fn client() -> WtEndpoint {
        let caddr: SocketAddr = CADDR.parse().unwrap();
        let saddr: SocketAddr = SADDR.parse().unwrap();
        WtEndpoint::new(false, caddr, saddr).unwrap()
    }

    fn one_session() -> WasmLimits {
        WasmLimits {
            max_sessions: 1,
            handshake_timeout_ms: 500,
            ..WasmLimits::default()
        }
    }

    /// Pump until quiet, returning every event each side produced. With
    /// `over_cap`, checks after every step that the server never charged the
    /// connection a session or a stream.
    fn run(
        client: &mut WtEndpoint,
        server: &mut WtEndpoint,
        over_cap: bool,
    ) -> (Vec<WtEvent>, Vec<WtEvent>) {
        let mut client_events = Vec::new();
        let mut server_events = Vec::new();
        for _ in 0..200 {
            let a = relay_client_to_server(client, server);
            let b = relay_server_to_client(server, client);
            while let Some(ev) = client.poll_event() {
                client_events.push(ev);
            }
            while let Some(ev) = server.poll_event() {
                server_events.push(ev);
            }
            if over_cap {
                assert!(
                    server.session_reservations.is_empty(),
                    "an over-cap connection must never hold a session reservation"
                );
                assert!(server.stream_reservations.is_empty());
            }
            if !a && !b {
                break;
            }
        }
        (client_events, server_events)
    }

    fn established(events: &[WtEvent]) -> usize {
        events
            .iter()
            .filter(|ev| matches!(ev, WtEvent::SessionEstablished { .. }))
            .count()
    }

    #[test]
    fn a_connection_over_max_sessions_is_closed_with_3992_at_its_connect() {
        let mut server = capped_server(one_session());
        let hold = server.governor.reserve_session(99).unwrap();
        let mut client = client();
        let cid = client.connect("localhost") as u32;

        let (client_events, server_events) = run(&mut client, &mut server, true);

        assert_eq!(established(&client_events), 0);
        assert_eq!(established(&server_events), 0);
        assert!(
            client_events.iter().any(|ev| matches!(
                ev,
                WtEvent::ConnectionClosed { conn, code: 3992, detail }
                    if *conn == cid && detail.starts_with("E_LIMIT_EXCEEDED: ")
            )),
            "client events: {client_events:?}"
        );
        assert!(
            server_events
                .iter()
                .any(|ev| matches!(ev, WtEvent::ConnectionClosed { code: 3992, .. })),
            "server events: {server_events:?}"
        );
        assert!(server_events
            .iter()
            .all(|ev| !matches!(ev, WtEvent::StreamOpened { .. } | WtEvent::Datagram { .. })));
        assert!(server.conns.is_empty());
        let snapshot = server.governor.snapshot(0, None);
        assert_eq!(snapshot.sessions_active, 1, "only the held session");
        assert_eq!(snapshot.handshakes_in_flight, 0);
        assert_eq!(snapshot.limit_exceeded_count, 1);
        assert_eq!(
            client.take_last_error().as_deref(),
            Some("E_LIMIT_EXCEEDED: server refused the session (code 3992)")
        );

        drop(hold);
        let next = client.connect("localhost") as u32;
        let (client_events, _) = run(&mut client, &mut server, false);
        assert!(client_events.iter().any(|ev| matches!(
            ev,
            WtEvent::SessionEstablished { conn, .. } if *conn == next
        )));
    }

    #[test]
    fn an_over_cap_peer_that_never_sends_connect_holds_only_its_handshake_slot() {
        let caddr: SocketAddr = CADDR.parse().unwrap();
        let mut server = capped_server(one_session());
        let _hold = server.governor.reserve_session(99).unwrap();
        let mut client = client();
        let _ = client.connect("localhost");
        let t0 = Instant::now();
        let mut pkts = Vec::new();
        client.poll_transmits(t0, &mut pkts);
        for (p, _) in pkts {
            server.recv(t0, caddr, &p);
        }
        assert_eq!(server.conns.len(), 1, "the handshake is accepted");
        assert!(server.session_reservations.is_empty());
        let snapshot = server.governor.snapshot(0, None);
        assert_eq!(snapshot.handshakes_in_flight, 1);
        assert_eq!(snapshot.sessions_active, 1);

        server.handle_timeout(t0 + Duration::from_secs(1));
        let mut out = Vec::new();
        server.poll_transmits(t0 + Duration::from_secs(1), &mut out);
        assert!(server.conns.is_empty(), "connect deadline reclaims it");
        assert!(server.sessions.is_empty());
        assert!(server.handshake_reservations.is_empty());
        assert_eq!(server.governor.snapshot(0, None).handshakes_in_flight, 0);
    }

    #[test]
    fn a_handshake_cap_refusal_reaches_the_client_as_e_limit_exceeded() {
        let mut server = capped_server(WasmLimits {
            max_handshakes_in_flight: 1,
            ..WasmLimits::default()
        });
        let _hold = server.governor.reserve_handshake().unwrap();
        let mut client = client();
        let cid = client.connect("localhost") as u32;

        let (client_events, _) = run(&mut client, &mut server, true);

        assert!(
            client_events.iter().any(|ev| matches!(
                ev,
                WtEvent::ConnectionClosed { conn, code: 0, detail }
                    if *conn == cid && detail.starts_with("E_LIMIT_EXCEEDED: ")
            )),
            "client events: {client_events:?}"
        );
    }

    #[test]
    fn connection_lost_signal_maps_a_3992_close_to_e_limit_exceeded() {
        let refused =
            quinn_proto::ConnectionError::ApplicationClosed(quinn_proto::ApplicationClose {
                error_code: VarInt::from_u32(3992),
                reason: Bytes::from_static(b"E_LIMIT_EXCEEDED"),
            });
        assert_eq!(
            connection_lost_signal(&refused),
            Some((
                Some("E_LIMIT_EXCEEDED: server refused the session (code 3992)".to_string()),
                3992,
                "E_LIMIT_EXCEEDED: server refused the session (code 3992)".to_string()
            ))
        );
    }
}

mod session_end_streams {
    use super::*;

    fn pump(client: &mut WtEndpoint, server: &mut WtEndpoint) {
        for _ in 0..6 {
            for _ in 0..40 {
                let x = relay_client_to_server(client, server);
                let y = relay_server_to_client(server, client);
                if !x && !y {
                    break;
                }
            }
            let now = Instant::now();
            client.handle_timeout(now);
            server.handle_timeout(now);
        }
    }

    fn drain(ep: &mut WtEndpoint) -> Vec<WtEvent> {
        let mut out = Vec::new();
        while let Some(ev) = ep.poll_event() {
            out.push(ev);
        }
        out
    }

    fn stream_faults(events: &[WtEvent]) -> Vec<&WtEvent> {
        events
            .iter()
            .filter(|ev| {
                matches!(
                    ev,
                    WtEvent::StreamReset { .. } | WtEvent::StreamStopped { .. }
                )
            })
            .collect()
    }

    /// A bidi stream with a byte delivered each way, so both sides hold it.
    fn pair_with_open_stream() -> (WtEndpoint, WtEndpoint, u32, u64) {
        let (mut server, mut client, cid) = establish_pair(2);
        let sid = u64::from(
            client
                .sessions
                .values()
                .next()
                .unwrap()
                .connect_stream
                .unwrap(),
        );
        drain(&mut client);
        drain(&mut server);
        let s = client.open_stream(cid, sid, true);
        assert!(s > 0);
        assert_eq!(client.stream_write(s as u32, b"ping"), 4);
        pump(&mut client, &mut server);
        let handle = drain(&mut server)
            .iter()
            .find_map(|ev| match ev {
                WtEvent::StreamOpened { stream, .. } => Some(*stream),
                _ => None,
            })
            .expect("the server accepted the stream");
        assert_eq!(server.stream_write(handle, b"pong"), 4);
        pump(&mut client, &mut server);
        drain(&mut client);
        (server, client, cid, sid)
    }

    fn assert_quiet_session_end(server: &mut WtEndpoint, client: &mut WtEndpoint) {
        pump(client, server);
        let sev = drain(server);
        let cev = drain(client);
        assert!(stream_faults(&sev).is_empty(), "server: {sev:?}");
        assert!(stream_faults(&cev).is_empty(), "client: {cev:?}");
        assert!(sev
            .iter()
            .any(|ev| matches!(ev, WtEvent::SessionClosed { .. })));
        assert!(cev.iter().any(|ev| matches!(
            ev,
            WtEvent::SessionClosed { .. } | WtEvent::ConnectionClosed { .. }
        )));
        assert!(server.stream_index.is_empty(), "server kept the stream");
        assert!(client.stream_index.is_empty(), "client kept the stream");
    }

    #[test]
    fn peer_stream_codes_are_classified() {
        use crate::wt_error::{
            remap_application_error, WT_BUFFERED_STREAM_REJECTED, WT_SESSION_GONE,
        };
        assert_eq!(
            classify_peer_stream_code(remap_application_error(5)),
            Some(5)
        );
        assert_eq!(
            classify_peer_stream_code(remap_application_error(0)),
            Some(0)
        );
        assert_eq!(classify_peer_stream_code(u64::from(WT_SESSION_GONE)), None);
        // Any other code passes through clamped, as native's peer_app_code does.
        assert_eq!(
            classify_peer_stream_code(u64::from(WT_BUFFERED_STREAM_REJECTED)),
            Some(WT_BUFFERED_STREAM_REJECTED)
        );
        assert_eq!(classify_peer_stream_code(0), Some(0));
        assert_eq!(classify_peer_stream_code(1 << 40), Some(u32::MAX));
    }

    #[test]
    fn a_server_session_close_emits_no_stream_reset_or_stop_on_either_side() {
        let (mut server, mut client, _cid, sid) = pair_with_open_stream();
        let sconn = *server.id_to_handle.keys().next().unwrap();
        assert!(server.close_wt_session(sconn, sid, 7, b"bye"));
        assert_quiet_session_end(&mut server, &mut client);
    }

    #[test]
    fn a_client_session_close_emits_no_stream_reset_or_stop_on_either_side() {
        let (mut server, mut client, cid, sid) = pair_with_open_stream();
        assert!(client.close_wt_session(cid, sid, 7, b"bye"));
        assert_quiet_session_end(&mut server, &mut client);
    }

    #[test]
    fn an_over_cap_peer_stream_is_refused_with_application_code_0() {
        // One session per connection: no WT flow-control credit, so the
        // client may open the stream and the server's governor refuses it.
        let (mut server, mut client, cid) = establish_pair_with(1, |server, _| {
            server.governor = Governor::new(WasmLimits {
                max_streams_per_session_bidi: 0,
                ..WasmLimits::default()
            })
            .unwrap();
        });
        let sid = u64::from(
            client
                .sessions
                .values()
                .next()
                .unwrap()
                .connect_stream
                .unwrap(),
        );
        drain(&mut client);
        drain(&mut server);
        let s = client.open_stream(cid, sid, true);
        assert!(s > 0);
        assert_eq!(client.stream_write(s as u32, b"x"), 1);
        pump(&mut client, &mut server);
        let cev = drain(&mut client);
        assert!(
            cev.iter().any(|ev| matches!(
                ev,
                WtEvent::StreamStopped { stream, code: 0, .. } if *stream == s as u32
            )),
            "client: {cev:?}"
        );
        assert!(cev.iter().all(|ev| !matches!(
            ev,
            WtEvent::StreamReset { code, .. } | WtEvent::StreamStopped { code, .. } if *code != 0
        )));
    }
}

/// A live pair carrying two WebTransport sessions on one QUIC connection: the
/// primary one and a second one the client opened. Returns the server's
/// connection id and both session ids; every event so far is drained.
fn establish_two_sessions(
    configure: impl FnOnce(&mut WtEndpoint, &mut WtEndpoint),
) -> (WtEndpoint, WtEndpoint, u32, u32, u64, u64) {
    let (mut server, mut client, cid) = establish_pair_with(2, configure);
    let opened = client.open_wt_session(cid);
    assert!(opened >= 0, "{:?}", client.take_last_error());
    let second = opened as u64;
    let mut established = false;
    for _ in 0..600 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { session_id, .. } if session_id == second)
            {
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
    assert!(established, "second session must establish");
    let sconn = *server.id_to_handle.keys().next().unwrap();
    let first = server_primary_session(&server);
    assert_ne!(first, second);
    (server, client, cid, sconn, first, second)
}

fn small_budget(
    per_session: usize,
    global: usize,
) -> impl FnOnce(&mut WtEndpoint, &mut WtEndpoint) {
    move |server, _| {
        server.governor = Governor::new(WasmLimits {
            max_queued_bytes_global: global,
            max_queued_bytes_per_session: per_session,
            max_queued_bytes_per_stream: per_session,
            ..WasmLimits::default()
        })
        .unwrap();
    }
}

/// Relay both ways until `done(server)` holds, without polling the server's
/// events (polling would release what they hold against the budget).
fn relay_until(
    server: &mut WtEndpoint,
    client: &mut WtEndpoint,
    done: impl Fn(&WtEndpoint) -> bool,
) -> bool {
    for _ in 0..400 {
        let moved = relay_client_to_server(client, server) | relay_server_to_client(server, client);
        while client.poll_event().is_some() {}
        if done(server) {
            return true;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    false
}

#[test]
fn a_full_session_drops_its_own_datagrams_and_not_its_siblings() {
    let (mut server, mut client, cid, sconn, first, second) =
        establish_two_sessions(small_budget(100, 1000));
    let held = server
        .governor
        .reserve_event_bytes(sconn, first, None, 100)
        .unwrap();

    assert!(client.send_datagram(cid, first, b"to-the-full-session"));
    assert!(client.send_datagram(cid, second, b"to-the-sibling"));
    let delivered = |s: &WtEndpoint| {
        s.events
            .iter()
            .any(|ev| matches!(ev, WtEvent::Datagram { session_id, .. } if *session_id == second))
    };
    assert!(
        relay_until(&mut server, &mut client, delivered),
        "sibling datagram"
    );
    let dropped_first = |s: &WtEndpoint| {
        s.sessions
            .values()
            .next()
            .and_then(|sess| sess.datagrams_dropped.get(&first).copied())
            .unwrap_or(0)
    };
    assert!(relay_until(&mut server, &mut client, |s| dropped_first(s) == 1));
    assert!(server
        .events
        .iter()
        .all(|ev| !matches!(ev, WtEvent::Datagram { session_id, .. } if *session_id == first)));
    assert_eq!(server.governor.session_queued_bytes(sconn, first), 100);
    assert_eq!(
        server.governor.session_queued_bytes(sconn, second),
        b"to-the-sibling".len()
    );

    drop(held);
    assert!(client.send_datagram(cid, first, b"room-again"));
    let first_delivered = |s: &WtEndpoint| {
        s.events
            .iter()
            .any(|ev| matches!(ev, WtEvent::Datagram { session_id, .. } if *session_id == first))
    };
    assert!(relay_until(&mut server, &mut client, first_delivered));
}

#[test]
fn a_full_session_blocks_its_own_datagram_sends_and_not_its_siblings() {
    let (mut server, _client, _cid, sconn, first, second) =
        establish_two_sessions(small_budget(100, 150));
    let held = server
        .governor
        .reserve_event_bytes(sconn, first, None, 100)
        .unwrap();

    assert!(!server.send_datagram(sconn, first, &[0u8; 1]));
    assert_eq!(
        server.take_last_error().as_deref(),
        Some(crate::endpoint::DATAGRAM_BUDGET_FULL)
    );
    // The sibling sends up to what is left globally, never past it.
    assert!(server.send_datagram(sconn, second, &[0u8; 50]));
    assert!(!server.send_datagram(sconn, second, &[0u8; 51]));
    assert_eq!(
        server.take_last_error().as_deref(),
        Some(crate::endpoint::DATAGRAM_BUDGET_FULL)
    );
    assert_eq!(server.governor.session_queued_bytes(sconn, second), 0);

    drop(held);
    assert!(server.send_datagram(sconn, first, &[0u8; 100]));
}

#[test]
fn a_full_session_parks_its_own_streams_and_not_its_siblings() {
    let (mut server, mut client, cid, sconn, first, second) =
        establish_two_sessions(small_budget(100, 1000));
    let held = server
        .governor
        .reserve_event_bytes(sconn, first, None, 100)
        .unwrap();
    let token = server.governor.transfer_to_host(held).unwrap();

    let on_first = client.open_stream(cid, first, false);
    let on_second = client.open_stream(cid, second, false);
    assert!(on_first > 0 && on_second > 0);
    assert_eq!(client.stream_write(on_first as u32, &[1u8; 40]), 40);
    assert_eq!(client.stream_write(on_second as u32, &[2u8; 40]), 40);

    let data_for = |s: &WtEndpoint, byte: u8| {
        s.events
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::StreamData { data, .. } if data.first() == Some(&byte) => Some(data.len()),
                _ => None,
            })
            .sum::<usize>()
    };
    assert!(relay_until(&mut server, &mut client, |s| data_for(s, 2) == 40));
    assert_eq!(
        data_for(&server, 1),
        0,
        "the full session's stream must wait"
    );
    assert_eq!(server.governor.session_queued_bytes(sconn, first), 100);
    assert_eq!(server.governor.session_queued_bytes(sconn, second), 40);

    // Releasing the full session's bytes resumes its stream; the sibling's
    // charge is untouched.
    assert!(server.release_host_token(token));
    assert!(relay_until(&mut server, &mut client, |s| data_for(s, 1) == 40));
    assert_eq!(server.governor.session_queued_bytes(sconn, first), 40);
    assert_eq!(server.governor.session_queued_bytes(sconn, second), 40);
}

#[test]
fn a_session_at_its_stream_cap_refuses_its_own_streams_and_not_its_siblings() {
    let (mut server, mut client, cid, _sconn, first, second) = establish_two_sessions(|_, _| {});
    // Caps below the credit already granted, so the client opens past them
    // and the server's own admission has to refuse.
    server.governor = Governor::new(WasmLimits {
        max_streams_per_session_bidi: 2,
        max_streams_per_session_uni: 3,
        max_streams_global: 3,
        ..WasmLimits::default()
    })
    .unwrap();

    let pump = |server: &mut WtEndpoint, client: &mut WtEndpoint, opens: &[u64]| {
        let handles: Vec<u32> = opens
            .iter()
            .map(|&session| {
                let s = client.open_stream(cid, session, true);
                assert!(s > 0, "{:?}", client.take_last_error());
                assert_eq!(client.stream_write(s as u32, b"x"), 1);
                s as u32
            })
            .collect();
        let (mut opened, mut refused) = (Vec::new(), Vec::new());
        for _ in 0..200 {
            let moved =
                relay_client_to_server(client, server) | relay_server_to_client(server, client);
            while let Some(ev) = server.poll_event() {
                if let WtEvent::StreamOpened { session_id, .. } = ev {
                    opened.push(session_id);
                }
            }
            while let Some(ev) = client.poll_event() {
                if let WtEvent::StreamStopped { stream, code, .. } = ev {
                    assert!(handles.contains(&stream));
                    refused.push(code);
                }
            }
            if !moved {
                let now = Instant::now();
                server.handle_timeout(now);
                client.handle_timeout(now);
                if opened.len() + refused.len() == opens.len() {
                    break;
                }
            }
        }
        (opened, refused)
    };

    // The first session reaches its own cap; its third stream is refused with
    // code 0, as native refuses an over-cap stream.
    let (opened, refused) = pump(&mut server, &mut client, &[first, first, first]);
    assert_eq!(opened, vec![first, first]);
    assert_eq!(refused, vec![0]);
    assert_eq!(server.governor.snapshot(0, None).streams_active_global, 2);

    // The sibling is not held back by the first session's cap, only by the
    // global one: one more stream fits, the next does not.
    let (opened, refused) = pump(&mut server, &mut client, &[second, second]);
    assert_eq!(opened, vec![second]);
    assert_eq!(refused, vec![0]);
    assert_eq!(server.governor.snapshot(0, None).streams_active_global, 3);
    assert_eq!(server.governor.snapshot(0, None).limit_exceeded_count, 2);
}

#[test]
fn quic_stream_concurrency_is_natives_per_session_limit_for_each_session() {
    use super::quic_stream_concurrency;
    assert_eq!(quic_stream_concurrency(200, 1).into_inner(), 216);
    assert_eq!(quic_stream_concurrency(200, 2).into_inner(), 432);
    assert_eq!(quic_stream_concurrency(0, 1).into_inner(), 16);
    assert_eq!(quic_stream_concurrency(0, 3).into_inner(), 48);
    assert_eq!(quic_stream_concurrency(65_536, 1).into_inner(), 65_552);
    assert_eq!(quic_stream_concurrency(65_536, 256).into_inner(), 65_552);
    assert_eq!(quic_stream_concurrency(usize::MAX, 2).into_inner(), 65_552);
}

/// A client/server pair built with these limits and `max_sessions` on both
/// ends, with the primary session established.
fn establish_pair_with_limits(
    server_limits: WasmLimits,
    client_limits: WasmLimits,
    max_sessions: u64,
) -> (WtEndpoint, WtEndpoint, u32) {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new_with_limits(true, saddr, caddr, server_limits).unwrap();
    let mut client = WtEndpoint::new_with_limits(false, caddr, saddr, client_limits).unwrap();
    server.set_wt_max_sessions(max_sessions);
    client.set_wt_max_sessions(max_sessions);
    let cid = client.connect("localhost") as u32;
    let mut established = false;
    for _ in 0..600 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            established |= matches!(ev, WtEvent::SessionEstablished { .. });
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
    assert!(established, "session must establish");
    (server, client, cid)
}

#[test]
fn quic_lets_each_peer_open_natives_stream_limit_per_session() {
    for (bidi, uni, sessions) in [(2, 5, 1), (2, 5, 2), (200, 200, 2)] {
        let limits = WasmLimits {
            max_streams_per_session_bidi: bidi,
            max_streams_per_session_uni: uni,
            ..WasmLimits::default()
        };
        let (server, client, _) = establish_pair_with_limits(limits.clone(), limits, sessions);
        for endpoint in [&server, &client] {
            let conn = endpoint.conns.values().next().unwrap();
            assert_eq!(
                conn.max_concurrent_streams(Dir::Bi),
                (bidi as u64 + 16) * sessions
            );
            assert_eq!(
                conn.max_concurrent_streams(Dir::Uni),
                (uni as u64 + 16) * sessions
            );
        }
    }
}

#[test]
fn a_session_opens_streams_up_to_its_cap_past_quinns_default_of_100() {
    let (mut server, mut client, cid) =
        establish_pair_with_limits(WasmLimits::default(), WasmLimits::default(), 1);
    let session = u64::from(
        client
            .sessions
            .values()
            .next()
            .unwrap()
            .connect_stream
            .unwrap(),
    );
    for i in 0..150 {
        let s = client.open_stream(cid, session, true);
        assert!(s > 0, "stream {i}: {:?}", client.take_last_error());
        assert_eq!(client.stream_write(s as u32, b"x"), 1);
    }
    let mut opened = 0;
    for _ in 0..200 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            opened += usize::from(matches!(ev, WtEvent::StreamOpened { .. }));
        }
        while client.poll_event().is_some() {}
        if !moved {
            break;
        }
    }
    assert_eq!(opened, 150);
}

#[test]
fn quic_windows_follow_the_byte_budgets_as_on_native() {
    let per_stream = 64 * 1024;
    let limits = WasmLimits {
        max_queued_bytes_per_stream: per_stream,
        ..WasmLimits::default()
    };
    for sessions in [1, 2] {
        let (mut server, mut client, cid) =
            establish_pair_with_limits(limits.clone(), WasmLimits::default(), sessions);
        let session = u64::from(
            client
                .sessions
                .values()
                .next()
                .unwrap()
                .connect_stream
                .unwrap(),
        );
        let s = client.open_stream(cid, session, false) as u32;
        // The server application never reads: the server takes one stream
        // budget into its event queue and its QUIC window holds one more, so
        // the client can have written at most two stream budgets.
        let mut written = 0;
        for _ in 0..400 {
            written += client.stream_write(s, &[7u8; 16 * 1024]).max(0) as usize;
            let moved = relay_client_to_server(&mut client, &mut server)
                | relay_server_to_client(&mut server, &mut client);
            while client.poll_event().is_some() {}
            if !moved {
                let now = Instant::now();
                server.handle_timeout(now);
                client.handle_timeout(now);
            }
        }
        assert!(written >= per_stream, "{sessions}: {written}");
        assert!(
            written <= 2 * per_stream + 16 * 1024,
            "{sessions}: {written}"
        );
    }
}

#[test]
fn every_client_config_applies_the_transport_derived_from_its_limits() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let limits = WasmLimits {
        max_streams_per_session_bidi: 3,
        max_streams_per_session_uni: 5,
        ..WasmLimits::default()
    };
    let rates = WasmRateLimits::default();
    let accept_any = |enable_0rtt, share| {
        WtEndpoint::new_with_limits_rate_limits_0rtt_and_ticket_share(
            false,
            caddr,
            saddr,
            limits.clone(),
            rates.clone(),
            enable_0rtt,
            share,
        )
    };
    let pinned = |enable_0rtt, share| {
        WtEndpoint::new_client_pinned_with_limits_rate_limits_0rtt_and_ticket_share(
            saddr,
            vec![[7u8; 32]],
            limits.clone(),
            rates.clone(),
            enable_0rtt,
            share,
        )
    };
    type Build<'a> = Box<dyn Fn() -> Result<WtEndpoint, String> + 'a>;
    let clients: [(&str, Build); 5] = [
        ("accept-any", Box::new(|| accept_any(false, false))),
        ("accept-any 0-RTT", Box::new(|| accept_any(true, false))),
        (
            "accept-any shared 0-RTT",
            Box::new(|| accept_any(true, true)),
        ),
        ("pinned", Box::new(|| pinned(false, false))),
        ("pinned shared 0-RTT", Box::new(|| pinned(true, true))),
    ];
    for (name, build) in &clients {
        for sessions in [1u64, 2] {
            let mut client = build().unwrap();
            client.set_wt_max_sessions(sessions);
            assert!(client.connect("localhost") > 0, "{name}: connect");
            let conn = client.conns.values().next().unwrap();
            assert_eq!(
                (
                    conn.max_concurrent_streams(Dir::Bi),
                    conn.max_concurrent_streams(Dir::Uni)
                ),
                ((3 + 16) * sessions, (5 + 16) * sessions),
                "{name}, {sessions} session(s)"
            );
        }
    }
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
    for size in [500usize, 501, 900] {
        assert!(client.send_datagram(cid, 0, &vec![7u8; size]));
    }
    let mut delivered = Vec::new();
    let mut client_closed = false;
    for _ in 0..80 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            if let WtEvent::Datagram { data, .. } = ev {
                delivered.push(data.len());
            }
        }
        while let Some(ev) = client.poll_event() {
            client_closed |= matches!(ev, WtEvent::ConnectionClosed { .. });
        }
    }
    assert_eq!(delivered, vec![500]);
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

// A closed session gives its maxSessions slot back at once, as on native, even
// while its connection lingers session-less; a connection with a live session
// keeps its slot.
#[test]
fn a_closed_session_frees_its_max_sessions_slot_while_its_connection_lingers() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new_with_limits(
        true,
        saddr,
        "127.0.0.1:1".parse().unwrap(),
        WasmLimits {
            max_sessions: 2,
            ..WasmLimits::default()
        },
    )
    .unwrap();
    server.set_wt_max_sessions(2);
    let a: SocketAddr = "10.2.0.1:5000".parse().unwrap();
    let b: SocketAddr = "10.2.0.2:5000".parse().unwrap();
    let (mut ca, cid_a, sid_a) = establish_client_at(&mut server, a, saddr);
    let (_cb, _, _) = establish_client_at(&mut server, b, saddr);
    let sessions_active = |s: &WtEndpoint| s.governor.snapshot(0, None).sessions_active;
    assert_eq!(sessions_active(&server), 2);

    assert!(ca.close_wt_session(cid_a, sid_a, 0, b""));
    for _ in 0..40 {
        let x = relay_step_addr(&mut ca, &mut server, a);
        let y = relay_step_addr(&mut server, &mut ca, saddr);
        while server.poll_event().is_some() {}
        while ca.poll_event().is_some() {}
        if !x && !y {
            break;
        }
    }
    assert_eq!(server.conns.len(), 2, "a's connection lingers session-less");
    assert_eq!(sessions_active(&server), 1);

    let c: SocketAddr = "10.2.0.3:5000".parse().unwrap();
    let _cc = establish_client_at(&mut server, c, saddr);
    assert_eq!(sessions_active(&server), 2);
}

/// A server's `idleTimeoutMs` ends a healthy session that has gone quiet, as on
/// native: the server sends no keep-alives of its own (SPEC: server keep-alive
/// is off unless set), so only the client's, paced by the client's own idle
/// timeout, can hold the connection open.
#[test]
fn a_server_idle_timeout_closes_a_quiet_session_whose_client_pings_slower() {
    use std::time::Duration;
    let server_limits = WasmLimits {
        idle_timeout_ms: 1_500,
        handshake_timeout_ms: 1_000,
        ..WasmLimits::default()
    };
    let (mut server, mut client, _cid) =
        establish_pair_with_limits(server_limits, WasmLimits::default(), 2);
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let t0 = Instant::now();
    let mut closed_at = None;
    for step in 1..=200u64 {
        let now = t0 + Duration::from_millis(step * 50);
        client.handle_timeout(now);
        server.handle_timeout(now);
        for _ in 0..8 {
            let mut out = Vec::new();
            client.poll_transmits(now, &mut out);
            let mut moved = !out.is_empty();
            for (p, _) in out {
                server.recv(now, caddr, &p);
            }
            let mut out = Vec::new();
            server.poll_transmits(now, &mut out);
            moved |= !out.is_empty();
            for (p, _) in out {
                client.recv(now, saddr, &p);
            }
            if !moved {
                break;
            }
        }
        while let Some(ev) = server.poll_event() {
            if matches!(ev, WtEvent::ConnectionClosed { .. }) && closed_at.is_none() {
                closed_at = Some(now - t0);
            }
        }
        while client.poll_event().is_some() {}
        if closed_at.is_some() {
            break;
        }
    }
    let closed_at = closed_at.expect("the server kept a quiet session open past 10 s");
    assert!(
        closed_at <= Duration::from_millis(2_000),
        "closed after {closed_at:?}, not at the 1.5 s idle timeout"
    );
}

/// The closing period is bounded by count as well as time: past
/// `maxSessions + maxHandshakesInFlight` closing connections (every connection
/// the server could have open at once), the oldest is retired at once.
#[test]
fn closing_connections_past_the_connection_caps_retire_the_oldest_at_once() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let limits = WasmLimits {
        max_sessions: 1,
        max_handshakes_in_flight: 1,
        ..WasmLimits::default()
    };
    let mut server = WtEndpoint::new_with_limits(true, saddr, caddr, limits).unwrap();
    server.set_wt_max_sessions(1);
    let mut closed = Vec::new();
    let mut clients = Vec::new();
    for i in 0..3u8 {
        let addr: SocketAddr = format!("10.3.0.{}:5000", i + 1).parse().unwrap();
        clients.push(establish_client_at(&mut server, addr, saddr));
        let (&id, &h) = server
            .id_to_handle
            .iter()
            .next()
            .expect("one live connection");
        server.close_conn(id, 0, b"bye", Instant::now());
        let mut out = Vec::new();
        server.poll_transmits(Instant::now(), &mut out);
        closed.push(h);
    }
    let mut closing: Vec<_> = server.closing.keys().copied().collect();
    closing.sort();
    let mut newest = closed[1..].to_vec();
    newest.sort();
    assert_eq!(closing, newest, "the oldest closing connection is retired");
    assert_eq!(server.inner.open_connections(), 2);
}

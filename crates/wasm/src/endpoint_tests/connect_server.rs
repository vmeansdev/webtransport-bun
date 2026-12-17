use super::*;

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
    assert!(
        !s.primary.established(),
        "a GET must not establish a WT session"
    );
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
            request_headers_seen: false,
            buf: vec![0x01].into(), // incomplete HEADERS frame
        },
    );
    // Parsing the partial stream must be a no-op (not wedge, not consume).
    server.parse_server_connect(h, other_sid);
    // Parsing the CONNECT stream establishes cleanly regardless.
    server.parse_server_connect(h, connect_sid);
    let s = server.sessions.get(&h).unwrap();
    assert!(
        s.primary.established(),
        "CONNECT establishes despite a concurrent stream"
    );
    assert_eq!(s.primary.stream(), Some(connect_sid));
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
    assert!(
        s.primary.established(),
        "a valid CONNECT must establish the session"
    );
    assert_eq!(
        s.primary.stream(),
        Some(stream_id),
        "CONNECT stream latched"
    );
    assert!(matches!(
        server.events.back(),
        Some(WtEvent::SessionEstablished { conn: 1, session_id, .. }) if *session_id == u64::from(stream_id)
    ));
}

/// Two Extended CONNECTs on one QUIC connection both establish when
/// `wt_max_sessions >= 2` (SETTINGS_WT_MAX_SESSIONS multi-session).
#[test]
fn two_connect_sessions_succeed_when_max_is_two() {
    use quinn_proto::{Dir, Side};
    let (mut server, h, first) = server_with_request(h3::encode_connect_request("localhost", "/a"));
    assert_eq!(server.wt_max_sessions(), 2);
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
    assert_eq!(s.active_wt_count(), 2);
    assert_eq!(s.primary.stream(), Some(first));
    assert!(s.extra_sessions.contains(&second));
    let opened: Vec<_> = server
        .events
        .iter()
        .filter_map(|e| match e {
            WtEvent::SessionEstablished {
                conn, session_id, ..
            } => Some((*conn, *session_id)),
            _ => None,
        })
        .collect();
    assert_eq!(opened, [(1, u64::from(first)), (1, u64::from(second))]);
    assert!(server.take_last_error().is_none());
}

/// A third CONNECT is rejected with stable `E_LIMIT_EXCEEDED` when max=2
/// without displacing either admitted session.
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
                request_headers_seen: false,
                buf: h3::encode_connect_request("localhost", "/b").into(),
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
                request_headers_seen: false,
                buf: h3::encode_connect_request("localhost", "/c").into(),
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
    let opened: Vec<_> = server
        .events
        .iter()
        .filter_map(|e| match e {
            WtEvent::SessionEstablished {
                conn, session_id, ..
            } => Some((*conn, *session_id)),
            _ => None,
        })
        .collect();
    assert_eq!(opened, [(1, u64::from(first)), (1, u64::from(second))]);
}

/// Control preamble advertises the configured wt_max_sessions value.
#[test]
fn control_preamble_advertises_configured_wt_max_sessions() {
    let preamble = h3::encode_control_preamble(17);
    let (st, n0) = crate::varint::decode(&preamble).unwrap();
    assert_eq!(st, 0x00);
    let rest = &preamble[n0..];
    let (ft, n1) = crate::varint::decode(rest).unwrap();
    assert_eq!(ft, 0x04);
    let rest = &rest[n1..];
    let (len, n2) = crate::varint::decode(rest).unwrap();
    let payload = &rest[n2..n2 + len as usize];
    let settings = h3::parse_settings(payload).unwrap();
    assert_eq!(settings.max_sessions, 17);

    let capped = clamp_wt_max_sessions(u64::MAX);
    assert_eq!(capped, 256);
    assert_eq!(clamp_wt_max_sessions(0), 1);
}

#[test]
fn parse_server_connect_rejects_oversized_and_drains_non_headers() {
    let (mut server, h, stream_id) = server_with_request(oversized_headers_frame());
    server.parse_server_connect(h, stream_id);
    assert!(
        server.events.iter().any(|e| matches!(
            e,
            WtEvent::ConnectionClosed {
                conn: 1,
                code: 0x107,
                ..
            }
        )),
        "oversized HEADERS must close with H3_EXCESSIVE_LOAD"
    );

    let mut buf = h3::frame_wrap(0x21, &[1, 2, 3]);
    buf.extend_from_slice(&h3::encode_connect_request("localhost", "/"));
    let (mut server2, h2, sid2) = server_with_request(buf);
    server2.parse_server_connect(h2, sid2);
    assert!(
        server2.sessions[&h2].primary.established(),
        "GREASE permits subsequent CONNECT"
    );
}

#[test]
fn parse_server_connect_rejects_invalid_qpack_and_repeated_headers() {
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
            conn: 1,
            code: 0x200,
            ..
        }
    )));

    let (mut server2, h2, sid2) = server_with_request(h3::encode_connect_request("localhost", "/"));
    server2.parse_server_connect(h2, sid2);
    // A second HEADERS frame is invalid after CONNECT (RFC 9114 §4.4).
    server2
        .sessions
        .get_mut(&h2)
        .unwrap()
        .in_streams
        .get_mut(&sid2)
        .unwrap()
        .buf = h3::encode_connect_request("localhost", "/").into();
    assert!(matches!(
        server2.poll_event(),
        Some(WtEvent::SessionEstablished {
            conn: 1,
            session_id: 0
        })
    ));
    server2.parse_server_connect(h2, sid2);
    assert!(matches!(
        server2.poll_event(),
        Some(WtEvent::ConnectionClosed {
            conn: 1,
            code: 0x105,
            ..
        })
    ));
}

#[test]
fn parse_client_connect_oversized_and_status_edges() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 1);
    client.id_to_handle.insert(1, h);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    client.sessions.insert(
        h,
        Session {
            primary: Primary::pending_opened(sid),
            connect_rx: oversized_headers_frame().into(),
            ..Session::default()
        },
    );
    client.parse_client_connect(h);
    assert!(client.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            conn: 1,
            code: 0x107,
            ..
        }
    )));

    // Interim then final non-2xx on a fresh client session.
    let mut client2 = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    client2.handle_to_id.insert(h, 2);
    client2.id_to_handle.insert(2, h);
    let mut rx = h3::encode_status_response("103");
    rx.extend_from_slice(&h3::encode_status_response("404"));
    client2.sessions.insert(
        h,
        Session {
            primary: Primary::pending_opened(sid),
            connect_rx: rx.into(),
            ..Session::default()
        },
    );
    client2.parse_client_connect(h);
    assert!(client2.sessions.get(&h).unwrap().primary.is_closed());

    // Non-headers frame is drained and ignored.
    let mut client3 = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    client3.handle_to_id.insert(h, 3);
    client3.id_to_handle.insert(3, h);
    let mut grease_then_ok = Vec::new();
    crate::varint::encode(0x21, &mut grease_then_ok);
    crate::varint::encode(1, &mut grease_then_ok);
    grease_then_ok.push(9);
    grease_then_ok.extend_from_slice(&h3::encode_connect_response_ok());
    client3.sessions.insert(
        h,
        Session {
            primary: Primary::pending_opened(sid),
            connect_rx: grease_then_ok.into(),
            ..Session::default()
        },
    );
    client3.parse_client_connect(h);
    assert!(client3.sessions.get(&h).unwrap().primary.established());
}

#[test]
fn unlatched_connect_storm_resets_without_unbounded_buffers() {
    use quinn_proto::{Dir, Side};

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    server.set_wt_max_sessions(2);
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 1);
    server.id_to_handle.insert(1, h);
    server.sessions.insert(h, Session::default());
    server
        .rate_limiter
        .attach_connection(1, caddr, Instant::now())
        .unwrap();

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
                request_headers_seen: false,
                buf: Vec::new().into(),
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
    assert_eq!(admitted, 2);
    assert_eq!(sess.in_streams.len(), 2);
    for index in 0..2 {
        let sid = StreamId::new(Side::Client, Dir::Bi, index);
        assert_eq!(sess.in_streams[&sid].buf, incomplete);
    }
}

#[test]
fn server_post_accept_connect_deadline_fires() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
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
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out")
    );
    // The failed connection is reaped by the same call.
    assert!(!server.sessions.contains_key(&h));
    assert!(server
        .events
        .iter()
        .any(|e| matches!(e, WtEvent::ConnectionClosed { conn: 9, .. })));
    // A handshake that ran out of handshakeTimeoutMs is an admission refused
    // at a cap, as on native.
    assert_eq!(server.governor.snapshot(0, None).limit_exceeded_count, 1);
}

#[test]
fn client_connect_deadline_is_not_a_limit_refusal() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 4);
    client.id_to_handle.insert(4, h);
    let t0 = Instant::now();
    client.sessions.insert(
        h,
        Session {
            primary: Primary::pending_opened(StreamId::new(Side::Client, Dir::Bi, 0)),
            connect_deadline: Some(t0),
            ..Session::default()
        },
    );
    client.handle_timeout(t0 + std::time::Duration::from_millis(1));
    assert!(!client.sessions.contains_key(&h));
    assert_eq!(client.governor.snapshot(0, None).limit_exceeded_count, 0);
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
                request_headers_seen: false,
                buf: Vec::new().into(),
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

#[test]
fn exhausted_connection_ids_refuse_new_initials_before_quic_accept() {
    let (mut server, mut client, cid) = endpoints();
    server.next_id = u32::MAX - 1;
    for _ in 0..400 {
        relay_client_to_server(&mut client, &mut server);
        relay_server_to_client(&mut server, &mut client);
        if client
            .events
            .iter()
            .any(|e| matches!(e, WtEvent::SessionEstablished { .. }))
        {
            break;
        }
    }
    assert!(server.id_to_handle.contains_key(&(u32::MAX - 1)));
    assert_eq!(server.inner.open_connections(), 1);
    let rejected = client.connect("localhost");
    assert!(rejected > i64::from(cid));
    assert!(relay_client_to_server(&mut client, &mut server));
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: connection id space exhausted")
    );
    assert_eq!(server.inner.open_connections(), 1);
    assert_eq!(server.conns.len(), 1);
    assert!(server.handshake_reservations.is_empty());
    assert_eq!(server.session_reservations.len(), 1);
    assert!(relay_server_to_client(&mut server, &mut client));
    assert!(
        client.events.iter().any(|event| matches!(event,
            WtEvent::ConnectionClosed { conn, .. } if i64::from(*conn) == rejected)),
        "{:?}",
        client.events
    );
}

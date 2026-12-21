use super::*;

/// A client non-200 CONNECT response emits exactly one Closed, marks the
/// session closed, and a later 200 on the same connection must NOT
/// resurrect it (no SessionEstablished).
#[test]
fn client_non_200_closes_once_and_blocks_resurrection() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 3);
    client.id_to_handle.insert(3, h);
    // A 404 rejection followed (later) by a stray 200.
    let sess = Session {
        primary: Primary::pending_opened(StreamId::new(Side::Client, Dir::Bi, 0)),
        connect_rx: h3::encode_status_response("404").into(),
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
    assert!(client.sessions.get(&h).unwrap().primary.is_closed());
    assert!(!client.sessions.get(&h).unwrap().primary.established());

    // A stray 200 arriving afterwards must be ignored (no resurrection).
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .connect_rx
        .extend_from_slice(&h3::encode_status_response("200"));
    client.parse_client_connect(h);
    assert!(!client.sessions.get(&h).unwrap().primary.established());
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
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 4);
    client.id_to_handle.insert(4, h);
    let t0 = Instant::now();
    let sess = Session {
        primary: Primary::pending_opened(StreamId::new(Side::Client, Dir::Bi, 0)),
        connect_deadline: Some(t0),
        ..Session::default()
    };
    client.sessions.insert(h, sess);

    // A tick past the deadline must fail the session.
    client.handle_timeout(t0 + std::time::Duration::from_millis(1));
    // The failed connection is reaped by the same call.
    assert!(!client.sessions.contains_key(&h));
    assert!(client
        .events
        .iter()
        .any(|e| matches!(e, WtEvent::ConnectionClosed { conn: 4, detail, .. } if detail.starts_with("E_HANDSHAKE_TIMEOUT"))));
}

/// A malformed :status (non-numeric, e.g. "1") is a bad response, not an
/// interim one: the session is closed rather than waited on.
#[test]
fn client_malformed_status_closes() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 6);
    client.id_to_handle.insert(6, h);
    let sess = Session {
        primary: Primary::pending_opened(StreamId::new(Side::Client, Dir::Bi, 0)),
        connect_rx: h3::encode_status_response("1").into(), // not a valid 1xx
        ..Session::default()
    };
    client.sessions.insert(h, sess);

    client.parse_client_connect(h);
    assert!(client.sessions.get(&h).unwrap().primary.is_closed());
    assert!(!client.sessions.get(&h).unwrap().primary.established());
}

/// An interim 1xx CONNECT response is not fatal: a following 200 still
/// establishes.
#[test]
fn client_interim_1xx_then_200_establishes() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 5);
    client.id_to_handle.insert(5, h);
    let mut sess = Session {
        primary: Primary::pending_opened(StreamId::new(Side::Client, Dir::Bi, 0)),
        connect_rx: h3::encode_status_response("103").into(),
        ..Session::default()
    };
    sess.connect_rx
        .extend_from_slice(&h3::encode_status_response("200"));
    client.sessions.insert(h, sess);

    client.parse_client_connect(h);
    assert!(
        client.sessions.get(&h).unwrap().primary.established(),
        "1xx is interim; the following 200 must establish"
    );
    assert!(!client.sessions.get(&h).unwrap().primary.is_closed());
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
                WtEvent::Connected { .. } | WtEvent::SessionEstablished { .. } => connected = true,
                WtEvent::ConnectionClosed { detail, .. } => {
                    assert!(detail.starts_with("E_TLS"), "{detail}");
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
            server2.handle_timeout(now);
            client2.handle_timeout(now);
        }
    }
    assert!(!connected, "wrong pin must never complete the handshake");
    assert!(closed, "wrong pin must surface a Closed event");
}

#[test]
fn connect_fails_closed_on_session_limit_and_id_space() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new_with_limits(
        Side::Client,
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
    assert!(
        client
            .take_last_error()
            .unwrap_or_default()
            .contains("maxSessions")
    );

    let mut client2 = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    client2.next_id = u32::MAX - 1;
    assert_eq!(client2.connect("localhost"), i64::from(u32::MAX - 1));
    assert_eq!(client2.connect("localhost"), -1);
    assert_eq!(client2.inner.open_connections(), 1);
    assert_eq!(client2.conns.len(), 1);
    assert_eq!(client2.handshake_reservations.len(), 1);
    assert_eq!(client2.session_reservations.len(), 1);
    assert!(
        client2
            .take_last_error()
            .unwrap_or_default()
            .contains("connection id space exhausted")
    );
}

#[test]
fn open_wt_session_error_arms_without_quic() {
    let (mut client, _h, _conn_id) = client_with_established_peer(2);
    assert_eq!(client.open_wt_session(999), -1);
    assert!(
        client
            .take_last_error()
            .unwrap()
            .contains("E_SESSION_CLOSED")
    );

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    server.handle_to_id.insert(ConnectionHandle(0), 1);
    server.id_to_handle.insert(1, ConnectionHandle(0));
    server
        .sessions
        .insert(ConnectionHandle(0), Session::default());
    assert_eq!(server.open_wt_session(1), -1);
    assert!(
        server
            .take_last_error()
            .unwrap()
            .contains("E_UNSUPPORTED_ARGUMENT")
    );

    let (mut client, h, conn_id) = client_with_established_peer(2);
    let session = client.sessions.get_mut(&h).unwrap();
    session.primary = Primary::Pending(session.primary.connect().unwrap());
    assert_eq!(client.open_wt_session(conn_id), -1);
    assert!(
        client
            .take_last_error()
            .unwrap()
            .contains("primary session not established")
    );

    let (mut client, h, conn_id) = client_with_established_peer(2);
    let session = client.sessions.get_mut(&h).unwrap();
    session.peer_settings = None;
    assert_eq!(client.open_wt_session(conn_id), -1);
    assert!(
        client
            .take_last_error()
            .unwrap()
            .contains("E_HANDSHAKE_TIMEOUT")
    );

    let (mut client, _h, conn_id) = client_with_established_peer(1);
    assert_eq!(client.open_wt_session(conn_id), -1);
    assert!(
        client
            .take_last_error()
            .unwrap()
            .contains("E_LIMIT_EXCEEDED")
    );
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
                rx: h3::encode_status_response("404").into(),
                deadline: None,
            },
        );
    client.parse_pending_client_connect(h, pending_sid);
    assert!(
        !client
            .sessions
            .get(&h)
            .unwrap()
            .pending_client_connects
            .contains_key(&pending_sid)
    );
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
                rx: h3::encode_status_response("200").into(),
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
                rx: Vec::new().into(),
                deadline: Some(t0),
            },
        );
    client.handle_timeout(t0 + std::time::Duration::from_millis(1));
    assert!(
        !client
            .sessions
            .get(&h)
            .unwrap()
            .pending_client_connects
            .contains_key(&pending_sid)
    );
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
fn parse_pending_client_connect_qpack_blocked_invalid_and_extension_skip() {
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
                rx: blocked.into(),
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
                rx: invalid.into(),
                deadline: None,
            },
        );
    client.parse_pending_client_connect(h, pending_sid);
    assert!(
        client
            .events
            .iter()
            .any(|e| matches!(e, WtEvent::ConnectionClosed { .. }))
    );

    // Unknown extension drained, then 200 establishes.
    let (mut client, h, conn_id) = client_with_established_peer(2);
    let pending_sid = StreamId::new(Side::Client, Dir::Bi, 12);
    let mut rx = h3::frame_wrap(0x21, b"xx");
    rx.extend_from_slice(&h3::encode_status_response("200"));
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(
            pending_sid,
            PendingClientConnect {
                rx: rx.into(),
                deadline: None,
            },
        );
    client.parse_pending_client_connect(h, pending_sid);
    assert!(
        client
            .sessions
            .get(&h)
            .unwrap()
            .extra_sessions
            .contains(&pending_sid)
    );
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
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 11);
    client.id_to_handle.insert(11, h);
    let mut section = Vec::new();
    h3::encode_field_section_prefix(1, 0, 4096, &mut section).unwrap();
    let sess = Session {
        primary: Primary::pending_opened(StreamId::new(Side::Client, Dir::Bi, 0)),
        connect_rx: h3::frame_wrap(h3::frame::HEADERS, &section).into(),
        qpack_decoder: h3::QpackDecoder::new(&h3::QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 0,
        }),
        ..Session::default()
    };
    client.sessions.insert(h, sess);
    client.parse_client_connect(h);
    assert!(
        client
            .events
            .iter()
            .any(|e| matches!(e, WtEvent::ConnectionClosed { .. }))
    );
}

#[test]
fn pending_connect_peer_fin_before_200_emits_session_closed() {
    check_pending_connect_fin(false);
}

#[test]
fn pending_connect_200_and_fin_in_one_delivery_establishes_then_closes() {
    check_pending_connect_fin(true);
}

fn check_pending_connect_fin(with_response: bool) {
    let (mut server, mut client, cid) = establish_pair(2);
    // Send only the HEADERS frame type. A complete CONNECT would make our
    // loopback server automatically send 200 before the injected FIN.
    let h = client.id_to_handle[&cid];
    let conn = client.conns.get_mut(&h).expect("live connection");
    let stream = conn
        .streams()
        .open(quinn_proto::Dir::Bi)
        .expect("secondary");
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(
            stream,
            PendingClientConnect {
                rx: Vec::new().into(),
                deadline: None,
            },
        );
    assert_eq!(
        conn.send_stream(stream).write(&[1]).expect("HEADERS type"),
        1
    );
    let secondary = u64::from(stream);
    let mut finished_peer = false;
    for _ in 0..400 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while let Some(event) = client.poll_event() {
            assert!(
                !matches!(event, WtEvent::SessionEstablished { session_id, .. } if session_id == secondary),
                "peer already accepted secondary CONNECT before FIN"
            );
        }

        for (&handle, session) in &server.sessions {
            if session.in_streams.contains_key(&stream) {
                let peer = server.conns.get_mut(&handle).expect("live peer");
                if with_response {
                    let response = h3::encode_status_response("200");
                    assert_eq!(
                        peer.send_stream(stream).write(&response).unwrap(),
                        response.len()
                    );
                }
                peer.send_stream(stream)
                    .finish()
                    .expect("FIN secondary CONNECT");
                finished_peer = true;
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

    if with_response {
        // Queue the complete response flight in QUIC without running the usual
        // repeated application pumps. One pending read must process both the
        // status and FIN. A later pump would conceal a stale promoted session.
        let now = Instant::now();
        let mut packets = Vec::new();
        server.poll_transmits(now, &mut packets);
        let mut response = Vec::new();
        for (packet, _) in packets {
            if let Some(DatagramEvent::ConnectionEvent(handle, event)) = client.inner.handle(
                now,
                SADDR.parse().unwrap(),
                None,
                None,
                BytesMut::from(packet.as_slice()),
                &mut response,
            ) {
                assert_eq!(handle, h);
                client.conns.get_mut(&handle).unwrap().handle_event(event);
            }
        }
        stream_read_one::PROTOCOL_READS.with_borrow_mut(Vec::clear);
        client.read_one(h, stream, now);
        assert_eq!(
            stream_read_one::PROTOCOL_READS.take(),
            [stream],
            "stop immediately after FIN"
        );
    }
    let mut established = false;
    let mut closed = false;
    for _ in 0..400 {
        if !with_response {
            let _ = relay_client_to_server(&mut client, &mut server);
            let _ = relay_server_to_client(&mut server, &mut client);
        }
        while let Some(ev) = client.poll_event() {
            if matches!(ev,WtEvent::SessionEstablished {session_id,..} if session_id==secondary) {
                assert!(
                    with_response && !closed && !established,
                    "unexpected secondary establishment"
                );
                established = true;
            }
            if let WtEvent::SessionClosed {
                conn,
                session_id,
                detail,
                ..
            } = ev
                && session_id == secondary
            {
                assert_eq!(conn, cid);
                assert_eq!(established, with_response);
                assert!(!closed);
                if with_response {
                    assert_eq!(detail, "");
                } else {
                    assert_eq!(detail, "E_SESSION_CLOSED: CONNECT ended before a response");
                }
                closed = true;
            }
        }
        while server.poll_event().is_some() {}
        if closed || with_response {
            break;
        }
        let now = Instant::now();
        server.handle_timeout(now);
        client.handle_timeout(now);
    }
    assert!(!client.sessions[&h].extra_sessions.contains(&stream));
    assert!(closed, "FIN must close the secondary CONNECT");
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
        .rx = h3::encode_status_response("404").into();
    let before = client.conns[&h].stats().frame_tx;
    client.parse_pending_client_connect(h, pending_sid);
    client.poll_transmits(Instant::now(), &mut Vec::new());
    let after = client.conns[&h].stats().frame_tx;
    assert_eq!(after.reset_stream, before.reset_stream + 1);
    assert_eq!(after.stop_sending, before.stop_sending + 1);
    assert!(client.events.iter().any(|e| matches!(
        e,
        WtEvent::SessionClosed { session_id, .. } if *session_id == u64::from(pending_sid)
    )));
    assert!(
        !client
            .sessions
            .get(&h)
            .unwrap()
            .pending_client_connects
            .contains_key(&pending_sid)
    );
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
                rx: blocked.into(),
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
fn open_wt_session_stream_capacity_unavailable_arm() {
    // The server's QUIC stream limit is below the stream credit it grants, so
    // the client runs out of QUIC credit first; open_wt_session must then fail
    // on streams().open(Dir::Bi) == None.
    let (_server, mut client, cid) = establish_pair_with(8, |server, _| {
        server.transport_settings.streams_bidi = 0;
        server.set_wt_max_sessions(8);
    });
    let mut opened = 0usize;
    for _ in 0..10_000 {
        let s = client.open_stream(cid, 0, StreamKind::Bidi);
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
fn closing_or_expiring_a_blocked_secondary_connect_retires_its_parser_and_output() {
    for expire in [true, false] {
        let (mut client, h, cid) = client_with_established_peer(2);
        let sid = StreamId::new(Side::Client, Dir::Bi, 1);
        let now = Instant::now();
        let reply = h3::encode_status_response_with(
            &mut h3::QpackEncoder::new(1024),
            u64::from(sid),
            "200",
        )
        .unwrap();
        let s = client.sessions.get_mut(&h).unwrap();
        s.qpack_decoder = h3::QpackDecoder::new(&h3::QpackLocalSettings {
            max_table_capacity: 1024,
            max_blocked_streams: 1,
        });
        s.pending_client_connects.insert(
            sid,
            PendingClientConnect {
                rx: reply.headers_frame.into(),
                deadline: Some(now),
            },
        );
        s.pending_out.insert(
            sid,
            PendingOut {
                buf: h3::encode_connect_request("localhost", "/"),
                fin: false,
            },
        );
        client.parse_pending_client_connect(h, sid);
        assert!(client.qpack_read_blocked(h, sid));

        if expire {
            client.handle_timeout(now);
        } else {
            assert!(client.close_wt_session(cid, u64::from(sid), 0, b""));
        }
        let s = client.sessions.get_mut(&h).unwrap();
        assert_eq!(s.active_wt_count(), 1);
        assert!(s.qpack_blocked_streams.is_empty());
        assert!(s.pending_out.is_empty());
        assert!(s.pending_client_connects.is_empty());
        h3::feed_encoder_stream(&mut s.qpack_decoder, &reply.encoder_stream).unwrap();
        client.retry_blocked_connects(h);
        assert!(client.sessions[&h].extra_sessions.is_empty());
        assert!(!client.close_wt_session(cid, u64::from(sid), 0, b""));
        assert_eq!(client.events.iter().filter(|e| matches!(e, WtEvent::SessionClosed { session_id, .. } if *session_id == u64::from(sid))).count(), 1);
        assert!(client.sessions[&h].resolve_wt_session(0).is_some());
    }
}

#[test]
fn rejecting_blocked_request_releases_its_qpack_slot() {
    let (mut server, h, sid) = server_with_request(Vec::new());
    server
        .sessions
        .get_mut(&h)
        .unwrap()
        .qpack_blocked_streams
        .insert(sid);
    assert!(server.qpack_read_blocked(h, sid));
    server.reject_in_stream(h, sid, true, quinn_proto::VarInt::from_u32(0));
    assert!(!server.qpack_read_blocked(h, sid));
    assert!(!server.sessions[&h].in_streams.contains_key(&sid));
}

/// RFC 9114 §§4.4 and 8.1. A tunnel cannot carry a second HEADERS
/// section. A permitted DATA type still has to obey the 1 MiB frame cap.
#[test]
fn extra_tunnel_rejects_forbidden_type_and_oversize_at_header_boundary() {
    use quinn_proto::{Dir, Side};
    let mut over = vec![0];
    crate::varint::encode((1 << 20) + 1, &mut over);
    for (wire, expected, message) in [
        (vec![1], 0x105, "E_PROTOCOL: unexpected CONNECT frame"),
        (over, 0x107, "E_PROTOCOL: H3 frame too large"),
    ] {
        let (mut server, h, primary) =
            server_with_request(h3::encode_connect_request("localhost", "/"));
        let extra = StreamId::new(Side::Client, Dir::Bi, 1);
        let sess = server.sessions.get_mut(&h).unwrap();
        sess.primary = Primary::live_accepted(primary);
        sess.extra_sessions.insert(extra);
        sess.extra_rx
            .insert(extra, wire[..wire.len() - 1].to_vec().into());
        server.parse_extra_connect_capsules(h, extra);
        assert!(
            server.events.is_empty(),
            "incomplete tunnel header {expected:x}"
        );
        server
            .sessions
            .get_mut(&h)
            .unwrap()
            .extra_rx
            .get_mut(&extra)
            .unwrap()
            .extend_from_slice(&wire[wire.len() - 1..]);
        server.parse_extra_connect_capsules(h, extra);
        server.parse_extra_connect_capsules(h, extra);
        assert_eq!(server.events.len(), 1, "one tunnel close {expected:x}");
        assert!(
            matches!(server.events.front(),
            Some(WtEvent::ConnectionClosed { conn: 1, code, detail })
            if *code == expected && detail == message),
            "tunnel close diagnostic {expected:x}"
        );
    }
}

/// Parser read-ahead may already contain another DATA frame when CLOSE
/// retires the primary session. It cannot reopen the capsule assembler.
#[test]
fn buffered_data_after_primary_close_cannot_recreate_a_session() {
    let (mut client, h, conn_id) = client_with_established_peer(2);
    let session = client.sessions.get_mut(&h).unwrap();
    let primary = session.primary.stream().unwrap();
    session.primary = Primary::live_opened(primary);
    for capsule in [
        crate::capsule::encode_close(17, b"finished"),
        crate::capsule::encode_drain(),
    ] {
        session
            .connect_rx
            .extend_from_slice(&h3::frame_wrap(0, &capsule));
    }
    client.parse_client_connect(h);
    let session = &client.sessions[&h];
    assert!(session.primary.is_closed());
    assert!(session.connect_rx.is_empty());
    assert!(
        !session.capsules.contains_key(&primary),
        "late DATA recreated assembler"
    );
    assert_eq!(client.events.len(), 1);
    assert!(matches!(client.events.front(),
        Some(WtEvent::SessionClosed {conn, session_id: 0, code: 17, reason, ..})
        if *conn == conn_id && reason == "finished"));
}

/// An endpoint mapping may outlive session teardown. A stale read must
/// not fabricate an empty session or close another connection.
#[test]
fn client_parse_after_session_removal_has_no_side_effects() {
    let (mut client, h, conn_id) = client_with_established_peer(1);
    client.sessions.remove(&h).unwrap();
    client.parse_client_connect(h);
    assert!(client.events.is_empty());
    assert!(!client.sessions.contains_key(&h));
    assert_eq!(client.handle_to_id.get(&h), Some(&conn_id));
}

#[test]
fn rejected_primary_discards_buffered_data_without_capsule_delivery() {
    let (mut client, h, conn_id) = client_with_established_peer(1);
    let s = client.sessions.get_mut(&h).unwrap();
    s.primary = Primary::pending_opened(s.primary.stream().unwrap());
    s.connect_rx = h3::encode_status_response("403").into();
    s.connect_rx
        .extend_from_slice(&h3::frame_wrap(0, &crate::capsule::encode_drain()));
    client.parse_client_connect(h);
    assert!(client.sessions[&h].primary.is_closed());
    client.parse_client_connect(h);
    assert!(client.sessions[&h].connect_rx.is_empty());
    assert!(
        client.sessions[&h].capsules.is_empty(),
        "rejected CONNECT accepted a capsule"
    );
    assert_eq!(client.events.len(), 1);
    assert!(
        matches!(client.events.front(), Some(WtEvent::ConnectionClosed { conn, detail, .. })
        if *conn == conn_id && detail.contains("403"))
    );
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "a handle for a stream with no session")]
fn unrouted_stream_rejects_a_handle_before_session_assignment() {
    let mut stream = InStream::new(None, true, FrameBuf::default());
    stream.set_handle(1);
}

#[test]
fn missing_secondary_response_cannot_change_the_primary() {
    let (mut client, h, _) = client_with_established_peer(2);
    let unknown = StreamId::new(Side::Client, Dir::Bi, 4);
    let before = client.events.len();
    client.parse_pending_client_connect(h, unknown);
    let session = &client.sessions[&h];
    assert!(session.primary.established());
    assert!(session.pending_client_connects.is_empty());
    assert!(!session.extra_sessions.contains(&unknown));
    assert_eq!(client.events.len(), before);
}

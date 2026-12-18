use super::*;

/// A graceful WT session end (CONNECT-stream FIN) on an established session
/// emits exactly one SessionClosed and leaves the QUIC connection alive.
#[test]
fn connect_stream_end_emits_session_closed_once() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 7);
    server.id_to_handle.insert(7, h);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    let sess = Session {
        primary: Primary::live_accepted(sid),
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
    assert!(server.sessions.get(&h).unwrap().primary.is_closed());
}

/// close_conn tears down exactly one connection: the closed peer sees the
/// application code, the other client keeps working, and the closer's own
/// state for that connection is pruned.
#[test]
fn close_conn_is_per_connection_and_carries_code() {
    let saddr: SocketAddr = "127.0.0.1:443".parse().unwrap();
    let a_addr: SocketAddr = "127.0.0.1:1001".parse().unwrap();
    let b_addr: SocketAddr = "127.0.0.1:1002".parse().unwrap();

    let mut server = WtEndpoint::new(Side::Server, saddr, a_addr).unwrap();
    let mut client_a = WtEndpoint::new(Side::Client, a_addr, saddr).unwrap();
    let mut client_b = WtEndpoint::new(Side::Client, b_addr, saddr).unwrap();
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
                if err.to_string()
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
fn read_stream_none_conn_and_retry_blocked_connects() {
    use quinn_proto::{Dir, Side};
    use std::collections::HashMap;
    let mut out = Vec::new();
    assert_eq!(
        read_stream(
            None,
            StreamId::new(quinn_proto::Side::Client, Dir::Bi, 0),
            &mut out,
            8,
            8
        ),
        ReadOutcome::Open
    );

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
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
                        wt_session_id: None,
                        handle: None,
                        connect_admitted: false,
                        request_headers_seen: false,
                        buf: h3::encode_connect_request("localhost", "/").into(),
                    },
                );
                m
            },
            ..Session::default()
        },
    );
    server.retry_blocked_connects(h);
    assert!(server.sessions.get(&h).unwrap().primary.established());
}

#[test]
fn close_conn_protocol_error_and_release_budget_are_safe() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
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
    assert!(!endpoint.handshake_reservations.contains_key(&h));
}

#[test]
fn poll_event_encoded_surfaces_closed_when_conn_already_gone() {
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
    // Datagram tag, connection 42, primary session, one byte, payload, first token.
    assert_eq!(endpoint.poll_event_encoded(), Some(vec![3, 42, 0, 1, 1, 1]));
    // Second transfer fails; connection 42 was never registered, so the
    // fail-closed path must still emit Closed without close_conn.
    let encoded = endpoint.poll_event_encoded().expect("closed event");
    let detail = "E_LIMIT_EXCEEDED: host reservation token space exhausted";
    // Closed tag, connection 42, two-byte H3_INTERNAL_ERROR (0x102), detail.
    let mut expected = vec![4, 42, 0x41, 0x02, detail.len() as u8];
    expected.extend_from_slice(detail.as_bytes());
    assert_eq!(encoded, expected);
    assert_eq!(endpoint.take_last_error().as_deref(), Some(detail));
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
fn on_connection_lost_emits_closed_for_timeout_and_skips_local() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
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
    let mut endpoint2 = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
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
    let mut endpoint3 = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    endpoint3.on_connection_lost(
        ConnectionHandle(9),
        quinn_proto::ConnectionError::Reset,
        Instant::now(),
    );
    assert!(endpoint3.events.is_empty());

    // ApplicationClosed carries the peer code.
    let mut endpoint4 = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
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
fn connect_stream_end_extra_session_and_datagram_demux_helpers() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    let primary = StreamId::new(Side::Client, Dir::Bi, 0);
    let extra = StreamId::new(Side::Client, Dir::Bi, 1);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let mut sess = Session {
        primary: Primary::live_accepted(primary),
        ..Session::default()
    };
    sess.extra_sessions.insert(extra);
    endpoint.sessions.insert(h, sess);

    endpoint.on_connect_stream_ended(h, extra, false);
    assert!(!endpoint.sessions[&h].extra_sessions.contains(&extra));
    assert!(endpoint.sessions[&h].primary.established());

    endpoint.on_connect_stream_ended(h, primary, true);
    assert!(endpoint.sessions[&h].primary.is_closed());

    let session = Session {
        primary: Primary::live_accepted(primary),
        ..Session::default()
    };
    let good = h3::wrap_datagram(u64::from(primary), b"hi");
    assert_eq!(
        WtEndpoint::datagram_payload_for_session(&session, &good).map(|(_, p)| p),
        Some(&b"hi"[..])
    );
    assert!(WtEndpoint::datagram_payload_for_session(&session, b"bad").is_none());
    let other = h3::wrap_datagram(999_999, b"x");
    assert!(WtEndpoint::datagram_payload_for_session(&session, &other).is_none());
}

#[test]
fn open_and_close_wt_session_live_multi_session() {
    let (mut server, mut client, cid) = establish_pair(2);
    let secondary = u64::try_from(client.open_wt_session(cid)).expect("open secondary");
    assert_ne!(secondary, 0);
    let mut server_established = false;
    let mut client_established = false;
    for _ in 0..800 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(event) = server.poll_event() {
            server_established |= matches!(event, WtEvent::SessionEstablished { session_id, .. } if session_id == secondary);
        }
        while let Some(event) = client.poll_event() {
            client_established |= matches!(event, WtEvent::SessionEstablished { conn, session_id } if conn == cid && session_id == secondary);
        }
        if client_established && server_established {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(
        client_established && server_established,
        "secondary CONNECT"
    );
    let stream =
        u32::try_from(client.open_stream(cid, secondary, StreamKind::Bidi)).expect("open stream");
    assert_eq!(client.stream_write(stream, b"x"), 1);
    assert!(client.close_wt_session(cid, secondary, 17, b"extra-done"));
    let mut local = 0;
    let mut peer = 0;
    for _ in 0..200 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(event) = client.poll_event() {
            if let WtEvent::SessionClosed {
                conn,
                session_id,
                code,
                ..
            } = event
            {
                assert_eq!((conn, session_id, code), (cid, secondary, 17));
                local += 1;
            }
        }
        while let Some(event) = server.poll_event() {
            if let WtEvent::SessionClosed {
                session_id,
                code,
                reason,
                ..
            } = event
            {
                assert_eq!(
                    (session_id, code, reason.as_str()),
                    (secondary, 17, "extra-done")
                );
                peer += 1;
            }
        }
        if !a && !b && local > 0 && peer > 0 {
            break;
        }
    }
    assert_eq!((local, peer), (1, 1));
    assert!(client.close_wt_session(cid, 0, 0, b"primary"));
    let handle = client.id_to_handle[&cid];
    assert!(client.sessions[&handle].primary.is_closed());
    assert!(client.conns.contains_key(&handle));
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
        primary: Primary::live_accepted(primary),
        ..Session::default()
    };
    session.extra_sessions.insert(extra);
    assert_eq!(
        session.live_connect_streams().collect::<Vec<_>>(),
        vec![primary, extra]
    );

    set_closed(&mut session.primary, true);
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
    assert!(
        client
            .take_last_error()
            .unwrap()
            .contains("E_SESSION_CLOSED")
    );
    assert!(!client.close_wt_session(conn_id, 99, 0, b"x"));
    assert!(
        client
            .take_last_error()
            .unwrap()
            .contains("unknown WebTransport session id")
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
    assert!(server.sessions[&h].primary.is_closed());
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
        s.primary = Primary::Pending(PrimaryConnect {
            stream: connect_sid,
            origin: ConnectOrigin::PeerOpened,
        });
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

/// §3.2: a primary session closed while its CONNECT still awaits the 2xx has
/// no capsule to write. The client aborts the CONNECT stream with the close
/// code, reports the session closed at once, and the server never
/// establishes it.
#[test]
fn closing_a_primary_session_before_its_connect_is_answered_aborts_the_connect() {
    let (mut server, mut client, cid) = endpoints();
    let h = client.id_to_handle[&cid];
    let mut connect_sent = false;
    for _ in 0..200 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        let s = &client.sessions[&h];
        assert!(
            !s.primary.established(),
            "the CONNECT must be caught before its answer"
        );
        if s.primary.stream().is_some() {
            connect_sent = true;
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(connect_sent, "the client never sent its CONNECT");
    while client.poll_event().is_some() {}

    assert!(client.close_wt_session(cid, 0, 9, b"never mind"));
    let s = &client.sessions[&h];
    assert!(s.primary.is_closed());
    assert!(
        !s.connect_stop_after_fin_ack
            .contains(&s.primary.stream().unwrap())
    );
    assert!(matches!(
        client.poll_event(),
        Some(WtEvent::SessionClosed {
            session_id: 0,
            code: 9,
            ..
        })
    ));
    // Closed once: a second close finds no session to close.
    assert!(!client.close_wt_session(cid, 0, 9, b""));

    let mut server_established = false;
    for _ in 0..200 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            server_established |= matches!(ev, WtEvent::SessionEstablished { .. });
        }
        if !a && !b {
            break;
        }
    }
    assert!(
        !server_established,
        "an aborted CONNECT must not establish a session on the server"
    );
}

#[test]
fn read_stream_allocates_nothing_for_a_stream_with_nothing_to_read() {
    let (mut server, _client, _cid) = establish_pair(1);
    let h = *server.sessions.keys().next().expect("server connection");
    let connect = server.sessions[&h]
        .primary
        .stream()
        .expect("CONNECT stream");
    let mut out = Vec::new();
    assert_eq!(
        read_stream(server.conns.get_mut(&h), connect, &mut out, 1024, 1024),
        ReadOutcome::Open
    );
    assert!(out.is_empty());
    assert_eq!(out.capacity(), 0, "no buffer before any byte is readable");
}

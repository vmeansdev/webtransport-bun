use super::*;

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
        assert!(
            ep.take_last_error()
                .is_some_and(|e| e.starts_with("E_SESSION_CLOSED")),
        );
        assert_eq!(ep.open_stream(conn, sid, StreamKind::Bidi), -1);
        assert_eq!(ep.open_stream(conn, sid, StreamKind::Uni), -1);
        assert!(!ep.drain_wt_session(conn, sid));
        assert!(!ep.close_wt_session(conn, sid, 1, b"again"));
        assert!(
            ep.take_last_error()
                .is_some_and(|e| e.starts_with("E_SESSION_CLOSED"))
        );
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
    assert_eq!(client.open_stream(cid, sid, StreamKind::Bidi), -1);
    assert!(!client.drain_wt_session(cid, sid));
    assert_eq!(client.max_datagram_size(cid, sid), None);
    // Aborting it is still allowed.
    assert!(client.close_wt_session(cid, sid, 0, b""));
    assert_eq!(session_closed_count(&drain(&mut client)), 1);
    assert!(!client.close_wt_session(cid, sid, 0, b""));
    assert!(drain(&mut client).is_empty());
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
    assert!(
        matches!(events.as_slice(), [
            WtEvent::SessionEstablished { conn, session_id },
            WtEvent::SessionClosed {conn: closed_conn, session_id: closed_sid, ..}
        ] if *conn == cid && *closed_conn == cid && *session_id == sid as u64 && *closed_sid == *session_id),
        "secondary must establish exactly once before closing: {events:?}"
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
    assert!(
        cev.iter()
            .any(|ev| matches!(ev, WtEvent::SessionEstablished { .. }))
    );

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

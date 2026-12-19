use super::*;

fn fill_with_datagram_events(ep: &mut WtEndpoint, conn: u32) {
    ep.events = std::iter::repeat_with(|| WtEvent::Datagram {
        conn,
        session_id: 0,
        data: vec![1],
    })
    .take(MAX_PENDING_EVENTS)
    .collect();
    ep.event_reservations = std::iter::repeat_with(|| None)
        .take(MAX_PENDING_EVENTS)
        .collect();
}

fn relay_until_quiet(client: &mut WtEndpoint, server: &mut WtEndpoint) {
    for _ in 0..50 {
        let moved = relay_client_to_server(client, server) | relay_server_to_client(server, client);
        if !moved {
            break;
        }
    }
}

fn is_session_closed(ev: &WtEvent, conn: u32) -> bool {
    matches!(ev, WtEvent::SessionClosed { conn: c, code: 7, .. } if *c == conn)
}

fn is_connection_closed(ev: &WtEvent, conn: u32) -> bool {
    matches!(ev, WtEvent::ConnectionClosed { conn: c, code: 9, .. } if *c == conn)
}

#[test]
fn a_close_is_queued_past_a_full_event_queue_and_reaches_the_host() {
    let (mut server, mut client, _) = establish_pair(1);
    let sconn = *server.id_to_handle.keys().next().expect("server conn");
    fill_with_datagram_events(&mut server, sconn);

    let sid = server_primary_session(&server);
    assert!(server.close_wt_session(sconn, sid, 7, b"bye"));
    server.close_conn(sconn, 9, b"gone", Instant::now());
    relay_until_quiet(&mut client, &mut server);

    assert_eq!(
        server.events.len(),
        MAX_PENDING_EVENTS + 2,
        "both closes must be queued past the cap"
    );
    assert_eq!(server.event_reservations.len(), server.events.len());
    assert_eq!(server.take_last_error(), None);

    // What the JS host reads: every queued datagram, then both closes.
    let mut tail = Vec::new();
    while let Some(encoded) = server.poll_event_encoded() {
        tail.push(encoded);
        if tail.len() > 2 {
            tail.remove(0);
        }
    }
    let expect_session = WtEvent::SessionClosed {
        conn: sconn,
        session_id: sid,
        code: 7,
        reason: String::new(),
        detail: String::new(),
    };
    let expect_conn = WtEvent::ConnectionClosed {
        conn: sconn,
        code: 9,
        detail: String::new(),
    };
    assert_eq!(tail, vec![expect_session.encode(), expect_conn.encode()]);
}

#[test]
fn a_peer_close_reaches_a_host_whose_event_queue_is_full() {
    let (mut server, mut client, cid) = establish_pair(1);
    fill_with_datagram_events(&mut client, cid);

    let sconn = *server.id_to_handle.keys().next().expect("server conn");
    server.close_conn(sconn, 9, b"gone", Instant::now());
    relay_until_quiet(&mut client, &mut server);

    assert!(client.events.len() > MAX_PENDING_EVENTS);
    assert!(
        client
            .events
            .iter()
            .skip(MAX_PENDING_EVENTS)
            .any(|ev| is_connection_closed(ev, cid)),
        "the peer's close must be queued past the cap"
    );
}

#[test]
fn data_and_control_events_still_stop_at_the_cap_beside_a_queued_close() {
    let (mut server, mut client, _) = establish_pair(1);
    let sconn = *server.id_to_handle.keys().next().expect("server conn");
    fill_with_datagram_events(&mut server, sconn);
    let sid = server_primary_session(&server);
    assert!(server.close_wt_session(sconn, sid, 7, b"bye"));
    relay_until_quiet(&mut client, &mut server);
    let closed_past_cap = |ep: &WtEndpoint| {
        ep.events
            .iter()
            .skip(MAX_PENDING_EVENTS)
            .any(|ev| is_session_closed(ev, sconn))
    };
    assert!(closed_past_cap(&server), "the close must be queued");
    let queued = server.events.len();

    for refused in [
        WtEvent::Datagram {
            conn: sconn,
            session_id: sid,
            data: vec![2],
        },
        WtEvent::Connected { conn: sconn },
    ] {
        server.push_event(refused);
        assert_eq!(
            server.events.len(),
            queued,
            "an event other than a close passed the cap"
        );
        assert_eq!(server.event_reservations.len(), queued);
        assert_eq!(
            server.take_last_error().as_deref(),
            Some("E_QUEUE_FULL: event queue item cap reached")
        );
    }
    assert!(closed_past_cap(&server));
}

/// Past the cap the queue grows by closes only, and each session and
/// connection closes once, so the growth is bounded by what is live.
#[test]
fn a_repeated_close_past_the_cap_queues_nothing_more() {
    let (mut server, mut client, _) = establish_pair(1);
    let sconn = *server.id_to_handle.keys().next().expect("server conn");
    fill_with_datagram_events(&mut server, sconn);
    let sid = server_primary_session(&server);

    for _ in 0..3 {
        server.close_wt_session(sconn, sid, 7, b"bye");
        server.close_conn(sconn, 9, b"gone", Instant::now());
        relay_until_quiet(&mut client, &mut server);
    }

    assert_eq!(
        server.events.len(),
        MAX_PENDING_EVENTS + 2,
        "a session and a connection close once each"
    );
    assert_eq!(server.event_reservations.len(), server.events.len());
}

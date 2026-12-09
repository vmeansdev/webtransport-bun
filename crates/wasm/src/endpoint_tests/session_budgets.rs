use super::*;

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

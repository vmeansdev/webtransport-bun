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
        accept_peer_streams(server);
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
            .any(|ev| matches!(ev, WtEvent::Datagram { session_id, data, .. } if *session_id == second && data == b"to-the-sibling"))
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
    assert!(
        server
            .events
            .iter()
            .all(|ev| !matches!(ev, WtEvent::Datagram { session_id, .. } if *session_id == first))
    );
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
            .any(|ev| matches!(ev, WtEvent::Datagram { session_id, data, .. } if *session_id == first && data == b"room-again"))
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
        Some("E_WOULD_BLOCK: datagram byte budget full")
    );
    // The sibling sends up to what is left globally, never past it.
    assert!(server.send_datagram(sconn, second, &[0u8; 50]));
    assert!(!server.send_datagram(sconn, second, &[0u8; 51]));
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_WOULD_BLOCK: datagram byte budget full")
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

    let on_first = client.open_stream(cid, first, StreamKind::Uni);
    let on_second = client.open_stream(cid, second, StreamKind::Uni);
    assert!(on_first > 0 && on_second > 0);
    assert_eq!(client.stream_write(on_first as u32, &[1u8; 40]), 40);
    assert_eq!(client.stream_write(on_second as u32, &[2u8; 40]), 40);

    let data_for = |s: &WtEndpoint, byte: u8| {
        s.events
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::StreamData { data, .. } if data.first() == Some(&byte) => {
                    assert!(data.iter().all(|&b| b == byte));
                    Some(data.len())
                }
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
                let s = client.open_stream(cid, session, StreamKind::Bidi);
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
        Side::Server,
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

fn queued_datagrams(s: &WtEndpoint) -> Vec<Vec<u8>> {
    s.events
        .iter()
        .filter_map(|ev| match ev {
            WtEvent::Datagram { data, .. } => Some(data.clone()),
            _ => None,
        })
        .collect()
}

// Native's server stops pulling datagrams once its session cannot take one of
// maxDatagramSize; the rest wait in quinn and arrive once the app reads.
#[test]
fn a_full_session_leaves_datagrams_in_quinn_until_the_app_reads() {
    let (mut server, mut client, cid) = establish_pair_with(1, small_budget(4096, 1 << 20));
    let sconn = *server.id_to_handle.keys().next().unwrap();
    let session = server_primary_session(&server);
    for i in 0..30u8 {
        assert!(client.send_datagram(cid, 0, &[i; 1000]));
    }
    relay_until(&mut server, &mut client, |_| false);

    assert_eq!(
        queued_datagrams(&server).len(),
        3,
        "3000 B leave no room for 1200"
    );
    assert_eq!(server.governor.session_queued_bytes(sconn, session), 3000);
    assert_eq!(server.governor.snapshot(0, None).datagrams_dropped_count, 0);
    assert_eq!(server.capacity_waiters.len(), 1);

    let mut delivered = Vec::new();
    for _ in 0..400 {
        while let Some(ev) = server.poll_event() {
            if let WtEvent::Datagram { data, .. } = ev {
                assert_eq!(data, vec![delivered.len() as u8; 1000]);
                delivered.push(data[0]);
            }
        }
        if delivered.len() == 30 {
            break;
        }
        let _ = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
    }
    assert_eq!(delivered, (0..30u8).collect::<Vec<_>>());
    assert_eq!(server.governor.snapshot(0, None).datagrams_dropped_count, 0);
}

// A connection whose full session parks it again is visited once per capacity
// change; re-popping it up to the wake cap re-read its datagrams and streams
// for nothing each time.
#[test]
fn a_parked_connection_is_visited_once_per_capacity_change() {
    let (mut server, mut client, cid) = establish_pair_with(1, small_budget(4096, 1 << 20));
    for i in 0..30u8 {
        assert!(client.send_datagram(cid, 0, &[i; 1000]));
    }
    relay_until(&mut server, &mut client, |_| false);
    assert_eq!(server.capacity_waiters.len(), 1);

    let before = server.capacity_waiter_visits;
    server.resume_waiting_after_capacity_change();
    assert_eq!(server.capacity_waiter_visits - before, 1);
    assert_eq!(server.capacity_waiters.len(), 1, "still parked");
}

// A connection carrying several sessions stops pulling only when every one of
// them is full; while a sibling has room a datagram for the full session is
// read, and dropped if it does not fit, so it never stalls the sibling.
#[test]
fn a_pooled_connection_stops_pulling_only_when_every_session_is_full() {
    let (mut server, mut client, cid, sconn, first, second) =
        establish_two_sessions(small_budget(2000, 1 << 20));
    let hold = |server: &WtEndpoint, session: u64| {
        let held = server
            .governor
            .reserve_event_bytes(sconn, session, None, 1000)
            .unwrap();
        server.governor.transfer_to_host(held).unwrap()
    };
    let dropped = |s: &WtEndpoint, session: u64| {
        s.sessions
            .values()
            .next()
            .and_then(|sess| sess.datagrams_dropped.get(&session).copied())
            .unwrap_or(0)
    };
    let first_held = hold(&server, first);

    assert!(client.send_datagram(cid, first, &[1u8; 1100]));
    assert!(client.send_datagram(cid, second, b"sib"));
    assert!(relay_until(&mut server, &mut client, |s| {
        queued_datagrams(s).contains(&b"sib".to_vec()) && dropped(s, first) == 1
    }));

    let second_held = hold(&server, second);
    assert!(client.send_datagram(cid, second, b"parked"));
    relay_until(&mut server, &mut client, |_| false);
    assert!(!queued_datagrams(&server).contains(&b"parked".to_vec()));
    assert_eq!((dropped(&server, first), dropped(&server, second)), (1, 0));
    assert_eq!(server.capacity_waiters.len(), 1);

    assert!(server.release_host_token(second_held));
    assert!(relay_until(&mut server, &mut client, |s| {
        queued_datagrams(s).contains(&b"parked".to_vec())
    }));
    assert_eq!(dropped(&server, second), 0);
    assert!(server.release_host_token(first_held));
}

// A client keeps pulling and drops what does not fit, as a native client does.
#[test]
fn a_full_client_session_keeps_pulling_and_drops_what_does_not_fit() {
    let (mut server, mut client, _cid) = establish_pair_with(1, |_, client| {
        client.governor = Governor::new(WasmLimits {
            max_queued_bytes_per_session: 4096,
            max_queued_bytes_per_stream: 4096,
            ..WasmLimits::default()
        })
        .unwrap();
    });
    let sconn = *server.id_to_handle.keys().next().unwrap();
    let session = server_primary_session(&server);
    for i in 0..30u8 {
        assert!(server.send_datagram(sconn, session, &[i; 1000]));
    }
    for _ in 0..400 {
        let _ = relay_server_to_client(&mut server, &mut client)
            | relay_client_to_server(&mut client, &mut server);
        while server.poll_event().is_some() {}
    }
    assert_eq!(
        queued_datagrams(&client),
        (0..4u8).map(|i| vec![i; 1000]).collect::<Vec<_>>()
    );
    assert_eq!(
        client.governor.snapshot(0, None).datagrams_dropped_count,
        26
    );
}

// Past the budget and quinn's receive buffer quinn evicts the oldest. A
// snapshot reports them while the session is open and nobody reads. Drain
// before closing so no transport-buffer discard is mistaken for a counted
// drop. Neither session end nor teardown may count an eviction twice.
#[test]
fn datagrams_quinn_evicts_are_counted_while_the_session_is_open() {
    let (mut server, mut client, cid) = establish_pair_with(1, small_budget(64 * 1024, 1 << 20));
    let sconn = *server.id_to_handle.keys().next().unwrap();
    let h = server.id_to_handle[&sconn];
    let snapshot = |server: &mut WtEndpoint| -> serde_json::Value {
        serde_json::from_str(&server.governor_snapshot_json()).expect("snapshot json")
    };
    const SENT: u64 = 1000;
    for i in 0..SENT {
        assert!(client.send_datagram(cid, 0, &[i as u8; 500]));
    }
    relay_until(&mut server, &mut client, |_| false);
    let evicted = server.conns[&h].stats().datagrams_dropped;
    assert!(evicted > 0, "the transport buffer must overflow");
    let open = snapshot(&mut server);
    assert_eq!(open["datagramsDroppedTransportBufferCount"], evicted);
    assert_eq!(open["datagramsDroppedCount"], evicted);
    // A second snapshot of the same evictions adds nothing.
    assert_eq!(snapshot(&mut server)["datagramsDroppedCount"], evicted);

    let mut delivered = 0u64;
    while let Some(ev) = server.poll_event() {
        delivered += u64::from(matches!(ev, WtEvent::Datagram { .. }));
    }
    assert_eq!(delivered + evicted, SENT, "drain live session before close");
    assert!(client.close_wt_session(cid, 0, 0, b""));
    for _ in 0..200 {
        let _ = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            delivered += u64::from(matches!(ev, WtEvent::Datagram { .. }));
        }
    }
    assert_eq!(server.conns.len(), 1, "the connection lingers");
    let ended = snapshot(&mut server);
    assert_eq!(ended["datagramsDroppedTransportBufferCount"], evicted);
    let dropped = ended["datagramsDroppedCount"].as_u64().unwrap();
    assert_eq!(delivered + dropped, SENT);

    server.close_conn(sconn, 0, b"", Instant::now());
    let after = server.governor.snapshot(0, None);
    assert_eq!(after.datagrams_dropped_transport_buffer_count, evicted);
    assert_eq!(after.datagrams_dropped_count, dropped);
}

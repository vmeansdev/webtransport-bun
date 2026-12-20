use super::*;

pub(super) fn pump(client: &mut WtEndpoint, server: &mut WtEndpoint, rounds: usize) {
    for _ in 0..rounds {
        let x = relay_client_to_server(client, server);
        let y = relay_server_to_client(server, client);
        if !x && !y {
            break;
        }
    }
}

pub(super) fn drain(ep: &mut WtEndpoint) -> Vec<WtEvent> {
    let mut out = Vec::new();
    while let Some(ev) = ep.poll_event() {
        out.push(ev);
    }
    out
}

pub(super) fn session(ep: &WtEndpoint) -> u64 {
    u64::from(
        ep.sessions
            .values()
            .next()
            .unwrap()
            .primary
            .stream()
            .unwrap(),
    )
}

pub(super) fn conn(ep: &WtEndpoint) -> u32 {
    *ep.id_to_handle.keys().next().unwrap()
}

pub(super) fn opened_handle(events: &[WtEvent]) -> u32 {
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

pub(super) fn assert_released(ep: &WtEndpoint, handle: u32) {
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
            |s| s.in_streams.values().all(|st| st.handle() != Some(handle))
                && !s.self_bidi.values().any(|&hd| hd == handle)
        ),
        "the read-side entry for {handle} must be gone"
    );
}

/// Everything that settles after a stop: more rounds plus timers. Real time
/// passes, so a delayed ACK (quinn's `max_ack_delay`, 25 ms) is sent and a
/// FIN it acknowledges retires its send half.
pub(super) fn settle(client: &mut WtEndpoint, server: &mut WtEndpoint) {
    for _ in 0..6 {
        pump(client, server, 20);
        std::thread::sleep(std::time::Duration::from_millis(6));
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
    let s = client.open_stream(cid, sid, StreamKind::Uni);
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

    assert_eq!(client.stream_write(s as u32, b"more"), 4);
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
    let s = client.open_stream(cid, sid, StreamKind::Bidi);
    assert!(s > 0);
    assert_eq!(client.stream_write(s as u32, b"ping"), 4);
    pump(&mut client, &mut server, 40);
    let handle = opened_handle(&drain(&mut server));

    server.stream_finish(handle);
    server.stream_stop(handle, 3);
    assert!(
        server.stream_index.contains_key(&handle),
        "the send half waits for its FIN to be acked"
    );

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
    let s = client.open_stream(cid, sid, StreamKind::Bidi);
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
    let handle = server.open_stream(sconn, sid, StreamKind::Bidi);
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
    assert!(
        server.stream_index.contains_key(&handle),
        "the send half waits for its FIN to be acked"
    );
    settle(&mut client, &mut server);
    assert_released(&server, handle);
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
    // Keep an unrelated slot live so a duplicate release cannot saturate at zero.
    let sentinel = server.open_stream(sconn, sid, StreamKind::Bidi);
    assert!(sentinel > 0);
    let before = server.governor.snapshot(sconn, None).streams_active_global;
    let mut handles = Vec::new();
    for _ in 0..3 {
        let s = client.open_stream(cid, sid, StreamKind::Bidi);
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
    assert_eq!(server.stream_index.len(), 1);
    assert!(server.stream_index.contains_key(&(sentinel as u32)));
    server.stream_reset(sentinel as u32, 0);
    server.stream_stop(sentinel as u32, 0);
    assert_eq!(
        server.governor.snapshot(sconn, None).streams_active_global,
        0
    );
    assert!(server.stream_index.is_empty());
    assert!(server.stream_reservations.is_empty());
    assert!(server.half_done.is_empty());
    for h in opened {
        assert_released(&server, h);
    }
}

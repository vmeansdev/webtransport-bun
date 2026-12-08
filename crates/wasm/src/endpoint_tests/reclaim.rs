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

#[test]
fn deadline_close_leaves_quinn_endpoint_empty() {
    let (server, _, _) = silent_client_past_deadline();
    assert_eq!(server.inner.open_connections(), 0);
}

#[test]
fn protocol_error_close_leaves_quinn_endpoint_empty() {
    let (server, _client, _, _) = protocol_error_close();
    assert_eq!(server.inner.open_connections(), 0);
}

#[test]
fn peer_close_leaves_quinn_endpoints_empty() {
    let (server, client) = peer_close();
    assert_eq!(server.inner.open_connections(), 0);
    assert_eq!(client.inner.open_connections(), 0);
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

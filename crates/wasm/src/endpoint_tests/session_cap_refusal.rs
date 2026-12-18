use super::*;
use std::time::Duration;

fn capped_server(limits: WasmLimits) -> WtEndpoint {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    WtEndpoint::new_with_limits(Side::Server, saddr, caddr, limits).unwrap()
}

fn client() -> WtEndpoint {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    WtEndpoint::new(Side::Client, caddr, saddr).unwrap()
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
    let server_closes: Vec<_> = server_events
        .iter()
        .filter_map(|ev| match ev {
            WtEvent::ConnectionClosed { code, detail, .. } => Some((*code, detail.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        server_closes,
        [(3992, "E_LIMIT_EXCEEDED: maxSessions reached")]
    );
    assert!(
        server_events
            .iter()
            .all(|ev| !matches!(ev, WtEvent::StreamOpened { .. } | WtEvent::Datagram { .. }))
    );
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
    let refused = quinn_proto::ConnectionError::ApplicationClosed(quinn_proto::ApplicationClose {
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

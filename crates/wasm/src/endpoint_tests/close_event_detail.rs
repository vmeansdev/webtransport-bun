use super::*;

fn drain(ep: &mut WtEndpoint) -> Vec<WtEvent> {
    let mut out = Vec::new();
    while let Some(ev) = ep.poll_event() {
        out.push(ev);
    }
    out
}

fn details(events: &[WtEvent], conn: u32) -> (Vec<String>, Vec<String>) {
    let mut sessions = Vec::new();
    let mut conns = Vec::new();
    for ev in events {
        match ev {
            WtEvent::SessionClosed {
                conn: c, detail, ..
            } if *c == conn => sessions.push(detail.clone()),
            WtEvent::ConnectionClosed {
                conn: c, detail, ..
            } if *c == conn => conns.push(detail.clone()),
            _ => {}
        }
    }
    (sessions, conns)
}

#[test]
fn a_clean_close_on_one_connection_is_not_blamed_for_a_stale_error_from_another() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, "127.0.0.1:1".parse().unwrap()).unwrap();
    server.set_wt_max_sessions(2);
    let addr_a: SocketAddr = "10.2.0.1:5000".parse().unwrap();
    let addr_b: SocketAddr = "10.2.0.2:5000".parse().unwrap();
    let (_client_a, _cid_a, _) = establish_client_at(&mut server, addr_a, saddr);
    let (mut client_b, cid_b, sid_b) = establish_client_at(&mut server, addr_b, saddr);
    drain(&mut server);
    let mut conns: Vec<u32> = server.id_to_handle.keys().copied().collect();
    conns.sort_unstable();
    let (conn_a, conn_b) = (conns[0], conns[1]);

    // A hits a non-fatal error: its stream write blocks on a full window.
    let session_a = u64::from(
        server.sessions[&server.id_to_handle[&conn_a]]
            .primary
            .stream()
            .unwrap(),
    );
    let chunk = vec![0xabu8; 64 * 1024];
    let stream = server.open_stream(conn_a, session_a, StreamKind::Uni);
    assert!(stream > 0);
    // No packets leave A. Bound setup even if a regression removes flow control.
    let blocked = (0..1024).any(|_| {
        let n = server.stream_write(stream as u32, &chunk);
        assert!(n >= 0);
        n == 0
    });
    assert!(blocked, "stalled peer never exhausted its write window");
    assert!(
        server
            .last_error
            .as_deref()
            .is_some_and(|e| e.starts_with("E_BACKPRESSURE_TIMEOUT")),
        "{:?}",
        server.last_error
    );

    // B then closes cleanly: session, then connection.
    assert!(client_b.close_wt_session(cid_b, sid_b, 0, b""));
    for _ in 0..20 {
        relay_step_addr(&mut client_b, &mut server, addr_b);
        relay_step_addr(&mut server, &mut client_b, saddr);
    }
    client_b.close_conn(cid_b, 0, b"", Instant::now());
    for _ in 0..20 {
        relay_step_addr(&mut client_b, &mut server, addr_b);
        relay_step_addr(&mut server, &mut client_b, saddr);
    }
    let events = drain(&mut server);
    let (sessions, closed) = details(&events, conn_b);
    assert_eq!(sessions, vec![String::new()], "{events:?}");
    assert_eq!(closed, vec![String::new()], "{events:?}");
    assert!(
        server.last_error.is_some(),
        "the stale slot is still set; the events must not depend on it"
    );
}

#[test]
fn a_protocol_error_close_names_its_cause_in_the_detail() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    endpoint.handle_to_id.insert(h, 9);
    endpoint.id_to_handle.insert(9, h);
    endpoint.close_conn_protocol_error(h, H3_INTERNAL_ERROR, b"boom");
    let (_, closed) = details(&drain(&mut endpoint), 9);
    assert_eq!(closed, vec!["E_PROTOCOL: boom".to_string()]);
}

#[test]
fn a_connect_deadline_failure_carries_the_handshake_timeout_text() {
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
    let (_, closed) = details(&drain(&mut client), 4);
    assert_eq!(
        closed,
        vec!["E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out".to_string()]
    );
}

#[test]
fn a_rejected_secondary_connect_carries_its_status_in_the_detail() {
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
    let (sessions, _) = details(&drain(&mut client), conn_id);
    assert_eq!(
        sessions,
        vec!["E_SESSION_CLOSED: WebTransport CONNECT rejected with status 404".to_string()]
    );
}

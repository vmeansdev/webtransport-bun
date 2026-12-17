use super::*;

const QPACK_ENCODER_STREAM_ERROR: u32 = 0x201;

fn dynamic(capacity: u64, blocked: u64) -> h3::QpackLocalSettings {
    h3::QpackLocalSettings {
        max_table_capacity: capacity,
        max_blocked_streams: blocked,
    }
}

/// Pump both directions until quiet, returning every event each side saw.
fn run(client: &mut WtEndpoint, server: &mut WtEndpoint) -> (Vec<WtEvent>, Vec<WtEvent>) {
    let mut cev = Vec::new();
    let mut sev = Vec::new();
    for _ in 0..400 {
        let moved = relay_client_to_server(client, server) | relay_server_to_client(server, client);
        while let Some(ev) = client.poll_event() {
            cev.push(ev);
        }
        while let Some(ev) = server.poll_event() {
            sev.push(ev);
        }
        if !moved {
            let now = Instant::now();
            client.handle_timeout(now);
            server.handle_timeout(now);
            if !relay_client_to_server(client, server) && !relay_server_to_client(server, client) {
                break;
            }
        }
    }
    (cev, sev)
}

fn established(events: &[WtEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, WtEvent::SessionEstablished { .. }))
}

fn closed_codes(events: &[WtEvent]) -> Vec<u32> {
    events
        .iter()
        .filter_map(|e| match e {
            WtEvent::ConnectionClosed { code, .. } => Some(*code),
            _ => None,
        })
        .collect()
}

fn pair(
    client_qpack: Option<h3::QpackLocalSettings>,
    server_qpack: Option<h3::QpackLocalSettings>,
) -> (WtEndpoint, WtEndpoint, u32) {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    server.set_wt_max_sessions(4);
    client.set_wt_max_sessions(4);
    if let Some(s) = client_qpack {
        client.set_qpack_settings(s);
    }
    if let Some(s) = server_qpack {
        server.set_qpack_settings(s);
    }
    let cid = client.connect("localhost") as u32;
    (client, server, cid)
}

fn enc(ep: &WtEndpoint) -> &h3::QpackEncoder {
    &ep.sessions.values().next().expect("session").qpack_encoder
}

#[test]
fn dynamic_client_against_a_static_only_server_never_emits_encoder_instructions() {
    let (mut client, mut server, _cid) = pair(Some(dynamic(4096, 16)), None);
    let (cev, sev) = run(&mut client, &mut server);
    assert!(established(&cev) && established(&sev), "{cev:?} {sev:?}");
    assert!(!closed_codes(&cev).contains(&QPACK_ENCODER_STREAM_ERROR));
    assert!(!closed_codes(&sev).contains(&QPACK_ENCODER_STREAM_ERROR));
    assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
    assert_eq!(enc(&client).table().insert_count(), 0);
    assert_eq!(enc(&client).table().capacity(), 0);
}

#[test]
fn static_client_against_a_dynamic_server_never_emits_encoder_instructions() {
    let (mut client, mut server, _cid) = pair(None, Some(dynamic(4096, 16)));
    let (cev, sev) = run(&mut client, &mut server);
    assert!(established(&cev) && established(&sev), "{cev:?} {sev:?}");
    assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
    assert_eq!(enc(&server).table().insert_count(), 0);
    assert_eq!(enc(&server).table().capacity(), 0);
}

#[test]
fn dynamic_peers_with_different_capacities_use_the_smaller_and_reuse_entries() {
    let (mut client, mut server, cid) = pair(Some(dynamic(4096, 16)), Some(dynamic(1024, 16)));
    let (cev, sev) = run(&mut client, &mut server);
    assert!(established(&cev) && established(&sev));
    assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
    assert_eq!(enc(&client).table().max_capacity(), 1024);
    assert_eq!(enc(&server).table().max_capacity(), 1024);
    assert_eq!(
        enc(&client).table().insert_count(),
        0,
        "first CONNECT is literal"
    );

    // The second session is the first the client may index; the third reuses it.
    assert_eq!(client.open_wt_session(cid), 4);
    let (cev, sev) = run(&mut client, &mut server);
    assert!(established(&cev) && established(&sev), "{cev:?} {sev:?}");
    assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
    let inserts = enc(&client).table().insert_count();
    assert!(inserts > 0, "the client must use the dynamic table");
    assert_eq!(enc(&client).known_received_count(), inserts);

    assert_eq!(client.open_wt_session(cid), 8);
    assert_eq!(enc(&client).outstanding_sections(), 1);
    let (cev, sev) = run(&mut client, &mut server);
    assert!(established(&cev) && established(&sev), "{cev:?} {sev:?}");
    assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
    assert_eq!(
        enc(&client).table().insert_count(),
        inserts,
        "the second CONNECT must reuse acknowledged entries"
    );
}

#[test]
fn a_peer_allowing_no_blocked_streams_never_sees_an_unacknowledged_reference() {
    let (mut client, mut server, cid) = pair(Some(dynamic(4096, 16)), Some(dynamic(4096, 0)));
    let (cev, sev) = run(&mut client, &mut server);
    assert!(established(&cev) && established(&sev));
    assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
    let s = client.sessions.values().next().unwrap();
    assert_eq!(enc(&client).table().insert_count(), 0);
    assert_eq!(s.qpack_encoder.outstanding_sections(), 0);

    assert_eq!(client.open_wt_session(cid), 4);
    assert_eq!(enc(&client).outstanding_sections(), 0);
    let (cev, sev) = run(&mut client, &mut server);
    assert!(established(&cev) && established(&sev));
    assert!(closed_codes(&cev).is_empty() && closed_codes(&sev).is_empty());
    assert_eq!(enc(&client).outstanding_sections(), 0);
}

#[test]
fn an_oversized_field_section_closes_only_its_connection() {
    use quinn_proto::{Dir, Side};
    let oversized = h3::encode_connect_request("localhost", &"p".repeat(70_000));
    let (mut server, h, sid) = server_with_request(oversized);
    server.parse_server_connect(h, sid);
    assert!(
        server.events.iter().any(|e| matches!(
            e,
            WtEvent::ConnectionClosed {
                conn: 1,
                code: 0x107,
                ..
            }
        )),
        "{:?}",
        server.events
    );
    assert!(!server.sessions[&h].primary.established());

    // Another connection on the same endpoint is unaffected.
    let h2 = ConnectionHandle(1);
    server.handle_to_id.insert(h2, 2);
    server.id_to_handle.insert(2, h2);
    server
        .rate_limiter
        .attach_connection(2, CADDR.parse().unwrap(), Instant::now())
        .unwrap();
    let sid2 = StreamId::new(Side::Client, Dir::Bi, 0);
    let mut sess = Session::default();
    sess.in_streams.insert(
        sid2,
        InStream {
            kind: Some(h3::frame::HEADERS),
            is_bidi: true,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: h3::encode_connect_request("localhost", "/ok").into(),
        },
    );
    server.sessions.insert(h2, sess);
    server.parse_server_connect(h2, sid2);
    assert!(server.sessions[&h2].primary.established());
}

/// Deliver a valid CONNECT section ahead of its encoder-stream instructions;
/// HTTP/3 permits either QUIC stream to arrive first.
fn connect_waiting_for_inserts(fin: bool) -> (WtEndpoint, WtEndpoint, u32, StreamId, Vec<u8>) {
    let (mut client, mut server, cid) = pair(Some(dynamic(1024, 1)), Some(dynamic(1024, 1)));
    let (ce, se) = run(&mut client, &mut server);
    assert!(established(&ce) && established(&se));
    let ch = client.id_to_handle[&cid];
    let sid = client
        .conns
        .get_mut(&ch)
        .unwrap()
        .streams()
        .open(Dir::Bi)
        .unwrap();
    let encoded = client
        .sessions
        .get_mut(&ch)
        .unwrap()
        .encode_connect_request(sid);
    assert!(encoded.ric > 0 && !encoded.encoder_stream.is_empty());
    client.write_protocol(ch, sid, &encoded.headers_frame, fin);
    let (_ce, se) = run(&mut client, &mut server);
    assert!(!established(&se));
    let ss = server.sessions.values().next().unwrap();
    assert!(ss.qpack_blocked_streams.contains(&sid));
    assert!(ss.in_streams.contains_key(&sid));
    (client, server, cid, sid, encoded.encoder_stream)
}

#[test]
fn a_request_fin_waits_for_delayed_qpack_inserts() {
    let (mut client, mut server, cid, sid, inserts) = connect_waiting_for_inserts(true);
    let ch = client.id_to_handle[&cid];
    let encoder = client.sessions[&ch].qpack_encoder_send.unwrap();
    client.write_protocol(ch, encoder, &inserts, false);
    let (_ce, se) = run(&mut client, &mut server);
    let lifecycle: Vec<_> = se
        .iter()
        .filter_map(|e| match e {
            WtEvent::SessionEstablished { session_id, .. } if *session_id == u64::from(sid) => {
                Some("established")
            }
            WtEvent::SessionClosed { session_id, .. } if *session_id == u64::from(sid) => {
                Some("closed")
            }
            _ => None,
        })
        .collect();
    assert_eq!(lifecycle, ["established", "closed"]);
    let sh = *server.sessions.keys().next().unwrap();
    assert!(server.sessions[&sh].qpack_blocked_streams.is_empty());
    assert!(!server.sessions[&sh].in_streams.contains_key(&sid));
    // The test client opened the request directly. Its QUIC FIN ACK does
    // not imply it decoded the server's 200 response.
    server.on_stream_finished(sh, sid);
    assert_eq!(enc(&server).outstanding_sections(), 1);
}

#[test]
fn resetting_a_blocked_request_releases_the_slot_on_both_peers() {
    let (mut client, mut server, cid, sid, inserts) = connect_waiting_for_inserts(false);
    let ch = client.id_to_handle[&cid];
    let known = enc(&client).known_received_count();
    client
        .conns
        .get_mut(&ch)
        .unwrap()
        .send_stream(sid)
        .reset(VarInt::from_u32(0))
        .unwrap();
    let (ce, se) = run(&mut client, &mut server);
    assert!(closed_codes(&ce).is_empty() && closed_codes(&se).is_empty());
    let ss = server.sessions.values().next().unwrap();
    assert!(ss.qpack_blocked_streams.is_empty());
    assert!(!ss.in_streams.contains_key(&sid));
    assert_eq!(enc(&client).outstanding_sections(), 0);
    assert_eq!(enc(&client).known_received_count(), known);
    // The encoder stream survives the request. Deliver its queued updates and
    // use the same table and connection for a subsequent complete exchange.
    let encoder = client.sessions[&ch].qpack_encoder_send.unwrap();
    client.write_protocol(ch, encoder, &inserts, false);
    assert!(client.open_wt_session(cid) > 0);
    let (ce, se) = run(&mut client, &mut server);
    assert!(closed_codes(&ce).is_empty() && closed_codes(&se).is_empty());
    assert!(established(&ce) && established(&se));
}

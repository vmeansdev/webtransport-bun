use super::*;

#[test]
fn outgoing_stream_limit_rejects_before_allocating_a_quic_stream_or_handle() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let server_limits = WasmLimits::default();
    let client_limits = WasmLimits {
        max_streams_per_session_bidi: 1,
        max_streams_per_session_uni: 1,
        max_streams_global: 1,
        ..WasmLimits::default()
    };
    let mut server =
        WtEndpoint::new_with_limits(Side::Server, saddr, caddr, server_limits).unwrap();
    let mut client =
        WtEndpoint::new_with_limits(Side::Client, caddr, saddr, client_limits).unwrap();
    let conn = client.connect("localhost") as u32;
    let mut established = false;
    for _ in 0..400 {
        relay_client_to_server(&mut client, &mut server);
        relay_server_to_client(&mut server, &mut client);
        while let Some(event) = client.poll_event() {
            if matches!(event, WtEvent::SessionEstablished { .. }) {
                established = true;
            }
        }
        while server.poll_event().is_some() {}
        if established {
            break;
        }
    }
    assert!(
        established,
        "session establishes before stream limit assertions"
    );

    assert!(
        client.open_stream(conn, 0, StreamKind::Bidi) > 0,
        "exact limit succeeds"
    );
    // The parser accepts both WebTransport signals. Verify what was sent
    // independently of the bidi direction already carried by the QUIC id.
    let sid = StreamId::new(quinn_proto::Side::Client, quinn_proto::Dir::Bi, 1);
    let mut signal = None;
    for _ in 0..400 {
        relay_client_to_server(&mut client, &mut server);
        relay_server_to_client(&mut server, &mut client);
        signal = server
            .sessions
            .values()
            .find_map(|s| s.in_streams.get(&sid)?.kind);
        if signal.is_some() {
            break;
        }
    }
    assert_eq!(signal, Some(0x41));
    let next_handle = client.next_stream;
    assert_eq!(
        client.open_stream(conn, 0, StreamKind::Bidi),
        -1,
        "limit+1 fails"
    );
    assert_eq!(
        client.next_stream, next_handle,
        "rejected open must not consume or expose a stream handle"
    );
    assert_eq!(client.governor.snapshot(conn, None).limit_exceeded_count, 1);
    assert_eq!(client.retry_open_stream(conn, 0, StreamKind::Bidi), -1);
    assert_eq!(client.governor.snapshot(conn, None).limit_exceeded_count, 1);
    assert_eq!(client.stream_index.len(), 1);
    assert_eq!(client.stream_reservations.len(), 1);
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: maxStreamsGlobal reached")
    );
}

#[test]
fn incoming_stream_limit_drops_parser_state_instead_of_buffering_untracked_bytes() {
    use quinn_proto::{Dir, Side};

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits {
        max_streams_per_session_bidi: 1,
        max_streams_per_session_uni: 1,
        max_streams_global: 1,
        ..WasmLimits::default()
    };
    let mut endpoint = WtEndpoint::new_with_limits(Side::Server, saddr, caddr, limits).unwrap();
    let h = ConnectionHandle(0);
    // CONNECT session id 0 (client bidi index 0); WT data arrives on a
    // different stream so session-id demux can validate against a live session.
    let session_sid = StreamId::new(Side::Client, Dir::Bi, 0);
    let stream_id = StreamId::new(Side::Client, Dir::Bi, 1);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let mut session = Session {
        primary: Primary::live_accepted(session_sid),
        ..Default::default()
    };
    session.in_streams.insert(
        stream_id,
        InStream {
            kind: None,
            is_bidi: true,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    endpoint.sessions.insert(h, session);
    let _ = endpoint
        .rate_limiter
        .attach_connection(1, caddr, Instant::now());
    let held = endpoint
        .governor
        .reserve_stream(1, u64::from(session_sid), StreamKind::Bidi)
        .expect("fill exact stream limit");
    endpoint.stream_reservations.insert(99, held);

    let mut encoded = Vec::new();
    crate::varint::encode(h3::frame::WT_BIDI, &mut encoded);
    crate::varint::encode(u64::from(session_sid), &mut encoded);
    encoded.extend_from_slice(&[7; 64]);
    endpoint.process_in_stream(h, stream_id, &encoded, false, Instant::now());

    assert!(
        !endpoint.sessions[&h].in_streams.contains_key(&stream_id),
        "rejected stream parser state and payload must be dropped"
    );
    assert_eq!(
        endpoint.next_stream, 1,
        "rejection must not consume a handle"
    );
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: maxStreamsGlobal reached")
    );
}

#[test]
fn incoming_stream_without_owner_mapping_fails_closed_without_allocating_state() {
    use quinn_proto::{Dir, Side};

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    let stream_id = StreamId::new(Side::Client, Dir::Bi, 0);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let mut session = Session::default();
    session.in_streams.insert(
        stream_id,
        InStream {
            kind: None,
            is_bidi: true,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    endpoint.sessions.insert(h, session);

    let mut encoded = Vec::new();
    crate::varint::encode(h3::frame::WT_BIDI, &mut encoded);
    crate::varint::encode(0, &mut encoded);
    encoded.extend_from_slice(&[7; 8]);
    endpoint.process_in_stream(h, stream_id, &encoded, false, Instant::now());

    assert!(
        !endpoint.sessions[&h].in_streams.contains_key(&stream_id),
        "missing owner mapping must reject and retire the parser state"
    );
    assert_eq!(
        endpoint.next_stream, 1,
        "missing owner mapping must not consume a stream handle"
    );
    assert_eq!(endpoint.stream_reservations.len(), 0);
    assert!(
        endpoint.events.is_empty(),
        "rejected stream must not emit WT events"
    );
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: unknown WebTransport session id")
    );
}

#[test]
fn peer_stream_classification_and_slot_helpers_are_exhaustive() {
    assert_eq!(
        classify_peer_stream_kind(h3::stream_type::CONTROL, false),
        PeerStreamClass::Control
    );
    assert_eq!(
        classify_peer_stream_kind(h3::frame::HEADERS, true),
        PeerStreamClass::ServerConnect
    );
    assert_eq!(
        classify_peer_stream_kind(h3::frame::HEADERS, false),
        PeerStreamClass::Ignore
    );
    assert_eq!(
        classify_peer_stream_kind(h3::stream_type::QPACK_ENCODER, false),
        PeerStreamClass::QpackEncoder
    );
    assert_eq!(
        classify_peer_stream_kind(h3::stream_type::QPACK_DECODER, true),
        PeerStreamClass::QpackDecoder
    );
    assert_eq!(
        classify_peer_stream_kind(h3::stream_type::WT_UNI, false),
        PeerStreamClass::WebTransport
    );
    assert_eq!(
        classify_peer_stream_kind(h3::frame::WT_BIDI, true),
        PeerStreamClass::WebTransport
    );
    assert_eq!(
        classify_peer_stream_kind(0x01, false),
        PeerStreamClass::Ignore
    );

    assert_eq!(required_slots_for_in_stream(None, false, false), 2);
    assert_eq!(
        required_slots_for_in_stream(Some(h3::stream_type::CONTROL), false, false),
        0
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::stream_type::QPACK_ENCODER), false, false),
        0
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::stream_type::QPACK_DECODER), false, false),
        0
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::frame::HEADERS), true, false),
        0
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::frame::HEADERS), false, false),
        0
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::stream_type::WT_UNI), false, false),
        2
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::stream_type::WT_UNI), false, true),
        1
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::frame::WT_BIDI), true, false),
        2
    );
    assert_eq!(
        required_slots_for_in_stream(Some(h3::frame::WT_BIDI), true, true),
        1
    );
    assert_eq!(required_slots_for_in_stream(Some(0x99), false, false), 0);
}

#[test]
fn required_event_slots_for_read_covers_self_bidi_and_missing() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    assert_eq!(endpoint.required_event_slots_for_read(h, sid), 0);

    let mut sess = Session::default();
    sess.self_bidi.insert(sid, 9);
    sess.in_streams.insert(
        StreamId::new(Side::Client, Dir::Uni, 1),
        InStream {
            kind: Some(h3::stream_type::WT_UNI),
            is_bidi: false,
            wt_session_id: Some(0),
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    sess.in_streams.insert(
        StreamId::new(Side::Client, Dir::Uni, 2),
        InStream {
            kind: Some(h3::stream_type::WT_UNI),
            is_bidi: false,
            wt_session_id: Some(0),
            handle: Some(3),
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    endpoint.sessions.insert(h, sess);
    assert_eq!(endpoint.required_event_slots_for_read(h, sid), 1);
    assert_eq!(
        endpoint.required_event_slots_for_read(h, StreamId::new(Side::Client, Dir::Uni, 1)),
        2
    );
    assert_eq!(
        endpoint.required_event_slots_for_read(h, StreamId::new(Side::Client, Dir::Uni, 2)),
        1
    );
    assert_eq!(
        endpoint.required_event_slots_for_read(h, StreamId::new(Side::Client, Dir::Uni, 9)),
        0
    );
}

#[test]
fn open_stream_and_write_fail_when_quic_conn_missing() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    endpoint.sessions.insert(
        h,
        Session {
            primary: Primary::live_accepted(sid),
            ..Session::default()
        },
    );
    assert_eq!(endpoint.open_stream(1, 0, StreamKind::Bidi), -1);
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: connection missing")
    );

    endpoint.index_insert(7, h, sid, 0);
    assert_eq!(endpoint.stream_write(7, b"x"), -1);
    endpoint.stream_finish(7);
    endpoint.stream_reset(7, 1);
    endpoint.stream_stop(7, 1);
}

#[test]
fn self_bidi_read_outcome_finished_reset_and_open() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let mut sess = Session::default();
    sess.self_bidi.insert(sid, 9);
    endpoint.sessions.insert(h, sess);
    endpoint.index_insert(9, h, sid, 0);
    endpoint.paused.insert(9);

    endpoint.on_self_bidi_read_outcome(h, sid, 9, 1, ReadOutcome::Open);
    assert!(endpoint.sessions[&h].self_bidi.contains_key(&sid));

    endpoint.on_self_bidi_read_outcome(h, sid, 9, 1, ReadOutcome::Reset(u64::from(u32::MAX) + 5));
    assert!(endpoint.events.iter().any(|e| matches!(
        e,
        WtEvent::StreamReset {
            conn: 1,
            stream: 9,
            code: u32::MAX
        }
    )));
    assert!(!endpoint.sessions[&h].self_bidi.contains_key(&sid));
    assert!(!endpoint.paused.contains(&9));

    // Finished path on a fresh handle.
    let sid2 = StreamId::new(Side::Client, Dir::Bi, 1);
    endpoint
        .sessions
        .get_mut(&h)
        .unwrap()
        .self_bidi
        .insert(sid2, 10);
    endpoint.index_insert(10, h, sid2, 0);
    endpoint.on_self_bidi_read_outcome(h, sid2, 10, 1, ReadOutcome::Finished);
    assert!(!endpoint.sessions[&h].self_bidi.contains_key(&sid2));
}

#[test]
fn in_stream_read_limit_covers_classification_branches() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    assert_eq!(
        endpoint.in_stream_read_limit(h, StreamId::new(Side::Client, Dir::Uni, 0)),
        0
    );
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    let mut sess = Session::default();
    let sid = StreamId::new(Side::Client, Dir::Uni, 0);
    sess.in_streams.insert(
        sid,
        InStream {
            kind: None,
            is_bidi: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    endpoint.sessions.insert(h, sess);
    assert_eq!(endpoint.in_stream_read_limit(h, sid), 1);

    endpoint
        .sessions
        .get_mut(&h)
        .unwrap()
        .in_streams
        .get_mut(&sid)
        .unwrap()
        .kind = Some(h3::stream_type::CONTROL);
    assert_eq!(endpoint.in_stream_read_limit(h, sid), 64 * 1024);

    {
        let st = endpoint
            .sessions
            .get_mut(&h)
            .unwrap()
            .in_streams
            .get_mut(&sid)
            .unwrap();
        st.kind = Some(h3::stream_type::WT_UNI);
        st.wt_session_id = None;
    }
    assert_eq!(endpoint.in_stream_read_limit(h, sid), 1);
    {
        let st = endpoint
            .sessions
            .get_mut(&h)
            .unwrap()
            .in_streams
            .get_mut(&sid)
            .unwrap();
        st.wt_session_id = Some(0);
    }
    assert_eq!(endpoint.in_stream_read_limit(h, sid), 0); // no handle yet
    endpoint
        .sessions
        .get_mut(&h)
        .unwrap()
        .in_streams
        .get_mut(&sid)
        .unwrap()
        .handle = Some(3);
    // The budget a stream reads against is its session's; a handle without a
    // session reads nothing.
    assert_eq!(endpoint.in_stream_read_limit(h, sid), 0);
    endpoint.stream_sessions.insert(3, 0);
    assert!(endpoint.in_stream_read_limit(h, sid) > 0);
}

#[test]
fn reject_wt_unknown_session_resets_live_connection_stream() {
    use quinn_proto::{Dir, Side};
    let (mut server, _client, _cid) = establish_pair(2);
    let h = *server.id_to_handle.values().next().expect("server handle");
    let wt = StreamId::new(Side::Client, Dir::Uni, 9);
    server.sessions.get_mut(&h).unwrap().in_streams.insert(
        wt,
        InStream {
            kind: None,
            is_bidi: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    let mut bytes = Vec::new();
    crate::varint::encode(h3::stream_type::WT_UNI, &mut bytes);
    crate::varint::encode(999, &mut bytes); // unknown session id
    bytes.extend_from_slice(b"x");
    server.process_in_stream(h, wt, &bytes, false, Instant::now());
    assert!(
        server
            .take_last_error()
            .unwrap_or_default()
            .contains("unknown WebTransport session id")
    );
    assert!(
        !server
            .sessions
            .get(&h)
            .unwrap()
            .in_streams
            .contains_key(&wt)
    );
}

/// §4.6: a WebTransport stream the receiver cannot associate with a session is
/// rejected with WT_BUFFERED_STREAM_REJECTED, the same codepoint the native
/// fork sends, so a sender sees one code from both backends.
#[test]
fn unassociated_wt_stream_is_rejected_with_buffered_stream_rejected() {
    use quinn_proto::{Dir, Side, WriteError};
    let (mut server, mut client, cid) = establish_pair(2);
    let ch = *client.id_to_handle.get(&cid).expect("client handle");

    // Open a raw uni stream naming a session the server has never seen.
    let sid = {
        let conn = client.conns.get_mut(&ch).expect("client conn");
        let sid = conn.streams().open(Dir::Uni).expect("uni stream");
        let mut header = Vec::new();
        crate::varint::encode(h3::stream_type::WT_UNI, &mut header);
        crate::varint::encode(999, &mut header);
        conn.send_stream(sid).write(&header).expect("write header");
        sid
    };
    assert_eq!(sid.dir(), Dir::Uni);
    assert_eq!(sid.initiator(), Side::Client);

    let mut stop_code = None;
    for _ in 0..200 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while client.poll_event().is_some() {}
        while server.poll_event().is_some() {}
        if let Some(conn) = client.conns.get_mut(&ch)
            && let Err(WriteError::Stopped(code)) = conn.send_stream(sid).write(b"payload")
        {
            stop_code = Some(code.into_inner());
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }

    assert_eq!(
        stop_code,
        Some(u64::from(crate::wt_error::WT_BUFFERED_STREAM_REJECTED)),
        "sender must see WT_BUFFERED_STREAM_REJECTED"
    );
}

/// Tearing down one connection must drop exactly its own stream state: a
/// second connection's handles, pause flags and reverse index entries survive.
#[test]
fn connection_teardown_only_drops_the_closing_connections_stream_state() {
    use quinn_proto::{Dir, Side};

    let (mut server, h, _sid) = server_with_request(h3::encode_connect_request("localhost", "/"));
    let other = ConnectionHandle(1);
    let mine = StreamId::new(Side::Client, Dir::Bi, 8);
    let theirs = StreamId::new(Side::Client, Dir::Bi, 12);
    server.index_insert(100, h, mine, 0);
    server.index_insert(200, other, theirs, 0);
    server.paused.insert(100);
    server.paused.insert(200);

    server.release_connection_budget(h);
    server.cleanup_connection(h, Instant::now());

    assert!(!server.stream_index.contains_key(&100));
    assert!(!server.paused.contains(&100));
    assert!(!server.rev_index.contains_key(&(h, mine)));
    assert!(!server.sessions.contains_key(&h));
    assert!(!server.id_to_handle.contains_key(&1));

    assert_eq!(server.stream_index.get(&200), Some(&(other, theirs)));
    assert!(
        server.paused.contains(&200),
        "another connection's paused stream must survive"
    );
    assert!(server.rev_index.contains_key(&(other, theirs)));

    // Removing a handle that was never indexed, and tearing the same
    // connection down twice, are both no-ops.
    server.index_remove(4242);
    server.cleanup_connection(h, Instant::now());
    assert_eq!(server.stream_index.len(), 1);
}

#[test]
fn stream_handles_stop_at_the_signed_abi_boundary_before_opening_a_quic_stream() {
    let (mut server, mut client, cid) = establish_pair(2);
    let h = client.id_to_handle[&cid];
    let last = i32::MAX as u32;
    client.next_stream = last;
    server.next_stream = last;
    let stream = client.open_stream(cid, 0, StreamKind::Bidi);
    assert_eq!(stream, i32::MAX);
    let quic_stream = client.stream_index[&last].1;
    assert_eq!(client.open_stream(cid, 0, StreamKind::Bidi), -1);
    assert_eq!(client.retry_open_stream(cid, 0, StreamKind::Bidi), -1);
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: stream handle space exhausted")
    );
    assert_eq!(client.stream_index.len(), 1);
    assert_eq!(client.stream_reservations.len(), 1);
    let next = client
        .conns
        .get_mut(&h)
        .unwrap()
        .streams()
        .open(Dir::Bi)
        .unwrap();
    assert_eq!(next.index(), quic_stream.index() + 1);
    assert_eq!(client.stream_write(last, b"hello"), 5);
    for _ in 0..40 {
        if !relay_client_to_server(&mut client, &mut server) {
            break;
        }
    }
    assert!(
        server
            .events
            .iter()
            .any(|e| matches!(e, WtEvent::StreamOpened { stream, .. } if *stream == last))
    );
    assert_eq!(server.next_stream, last + 1);
}

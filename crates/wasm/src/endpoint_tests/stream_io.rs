use super::*;

#[test]
fn wt_bidi_stream_echo() {
    let (mut server, mut client, cid) = endpoints();
    let mut server_est = false;
    let mut client_est = false;
    let mut client_stream: Option<u32> = None;
    let mut sent = false;
    let mut echo = Vec::new();
    // server side: map of accepted bidi stream -> echo it
    for _ in 0..600 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => server_est = true,
                WtEvent::StreamOpened { stream, .. } => server.stream_resume(stream),
                WtEvent::StreamData { stream, data, .. } if !data.is_empty() => {
                    server.stream_write(stream, &data);
                }
                _ => {}
            }
        }
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => client_est = true,
                WtEvent::StreamData { data, .. } if !data.is_empty() => {
                    echo.extend(data);
                }
                _ => {}
            }
        }
        if server_est && client_est && client_stream.is_none() {
            let s = client.open_stream(cid, 0, StreamKind::Bidi);
            assert!(s > 0);
            client_stream = Some(s as u32);
        }
        if let Some(s) = client_stream
            && !sent
        {
            client.stream_write(s, b"hello-bidi");
            sent = true;
        }
        if echo.len() >= b"hello-bidi".len() {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert_eq!(echo, b"hello-bidi");
}

#[test]
fn wt_uni_stream_oneway() {
    let (mut server, mut client, cid) = endpoints();
    let mut server_est = false;
    let mut client_est = false;
    let mut opened = false;
    let mut got: Vec<u8> = Vec::new();
    let mut got_fin = false;
    for _ in 0..600 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => server_est = true,
                WtEvent::StreamOpened { stream, .. } => server.stream_resume(stream),
                WtEvent::StreamData { data, fin, .. } => {
                    got.extend_from_slice(&data);
                    if fin {
                        got_fin = true;
                    }
                }
                _ => {}
            }
        }
        while let Some(ev) = client.poll_event() {
            if let WtEvent::SessionEstablished { .. } = ev {
                client_est = true;
            }
        }
        if server_est && client_est && !opened {
            let s = client.open_stream(cid, 0, StreamKind::Uni);
            assert!(s > 0);
            client.stream_write(s as u32, b"uni-msg");
            client.stream_finish(s as u32);
            opened = true;
        }
        if got_fin {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert_eq!(got, b"uni-msg");
    assert!(got_fin, "uni stream should signal FIN");
}

/// Per-stream recv state must be dropped once a stream finishes — a
/// long-lived connection cycling many streams must not grow endpoint maps.
#[test]
fn finished_streams_are_pruned() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let cid = client.connect("localhost") as u32;

    let mut server_est = false;
    let mut client_est = false;
    let mut fins = std::collections::HashSet::new();
    let mut opened = 0usize;
    const ROUNDS: usize = 5;

    for _ in 0..4000 {
        let a = relay_step_addr(&mut client, &mut server, caddr);
        let b = relay_step_addr(&mut server, &mut client, saddr);
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => server_est = true,
                WtEvent::StreamOpened { stream, .. } => server.stream_resume(stream),
                WtEvent::StreamData {
                    stream, fin: true, ..
                } => assert!(fins.insert(stream), "duplicate FIN"),
                _ => {}
            }
        }
        while let Some(ev) = client.poll_event() {
            if let WtEvent::SessionEstablished { .. } = ev {
                client_est = true;
            }
        }
        if server_est && client_est && opened < ROUNDS && fins.len() == opened {
            let s = client.open_stream(cid, 0, StreamKind::Uni);
            assert!(s > 0);
            client.stream_write(s as u32, b"cycle");
            client.stream_finish(s as u32);
            opened += 1;
        }
        // A send half is held until its FIN is acknowledged, and the last
        // ack can trail the server's FIN event by a delayed-ack timer.
        if fins.len() == ROUNDS && client.stream_index.is_empty() {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert_eq!(fins.len(), ROUNDS, "all {ROUNDS} uni streams should FIN");

    // Server side: every finished uni stream's recv state and index entry
    // must be gone (control/qpack/CONNECT streams legitimately remain).
    let s_session = server.sessions.values().next().expect("server session");
    assert!(
        s_session.in_streams.values().all(|st| st.handle.is_none()),
        "no finished WT stream should retain recv state"
    );
    assert!(
        server.stream_index.is_empty(),
        "server stream_index should be empty after all streams finished"
    );
    // Client side: finishing a self-opened uni stream releases its index.
    assert!(
        client.stream_index.is_empty(),
        "client stream_index should be empty after finishing its streams"
    );
}

/// Bidi streams must release their index once BOTH halves finish — the
/// uni-only pruning regression left completed bidi streams resident.
#[test]
fn finished_bidi_streams_are_pruned() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let cid = client.connect("localhost") as u32;

    let mut server_est = false;
    let mut client_est = false;
    let mut echoes = 0usize;
    let mut received = Vec::new();
    let mut opened = 0usize;
    let mut open_handle: Option<u32> = None;
    const ROUNDS: usize = 3;

    for _ in 0..6000 {
        let a = relay_step_addr(&mut client, &mut server, caddr);
        let b = relay_step_addr(&mut server, &mut client, saddr);
        while let Some(ev) = server.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => server_est = true,
                WtEvent::StreamOpened { stream, .. } => server.stream_resume(stream),
                WtEvent::StreamData {
                    stream, fin, data, ..
                } => {
                    if !data.is_empty() {
                        assert_eq!(server.stream_write(stream, &data) as usize, data.len());
                    }
                    if fin {
                        server.stream_finish(stream);
                    }
                }
                _ => {}
            }
        }
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::SessionEstablished { .. } => client_est = true,
                WtEvent::StreamData {
                    stream, data, fin, ..
                } => {
                    assert_eq!(open_handle, Some(stream));
                    received.extend(data);
                    if fin {
                        assert_eq!(received, b"bidi-cycle");
                        received.clear();
                        echoes += 1;
                        open_handle = None;
                    }
                }
                _ => {}
            }
        }
        if server_est && client_est && opened < ROUNDS && open_handle.is_none() && echoes == opened
        {
            let s = client.open_stream(cid, 0, StreamKind::Bidi);
            assert!(s > 0);
            let s = s as u32;
            client.stream_write(s, b"bidi-cycle");
            client.stream_finish(s);
            open_handle = Some(s);
            opened += 1;
        }
        if echoes == ROUNDS {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert_eq!(echoes, ROUNDS, "all {ROUNDS} bidi echoes should complete");
    // The server's last FIN is retired once the client acks it, which it
    // may delay by quinn's `max_ack_delay`.
    for _ in 0..100 {
        if server.stream_index.is_empty() {
            break;
        }
        relay_step_addr(&mut client, &mut server, caddr);
        relay_step_addr(&mut server, &mut client, saddr);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let now = Instant::now();
        server.handle_timeout(now);
        client.handle_timeout(now);
    }
    assert!(
        client.stream_index.is_empty(),
        "client bidi stream_index should be empty after both halves finish"
    );
    assert!(
        server.stream_index.is_empty(),
        "server bidi stream_index should be empty after both halves finish"
    );
    assert!(client.half_done.is_empty() && server.half_done.is_empty());
}

/// A peer-accepted uni stream whose first varint is 0x01 (H3 PUSH) must not
/// accumulate its bytes without bound.
#[test]
fn uni_push_stream_bytes_do_not_accumulate() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    client.handle_to_id.insert(h, 9);
    client.id_to_handle.insert(9, h);
    let sid = StreamId::new(Side::Server, Dir::Uni, 0);
    let mut sess = Session::default();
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
    client.sessions.insert(h, sess);

    // Stream type 0x01 (PUSH) then a lot of payload, across several reads.
    client.process_in_stream(h, sid, &[0x01], false, Instant::now());
    for _ in 0..100 {
        client.process_in_stream(h, sid, &[0xAB; 64], false, Instant::now());
    }
    let buf_len = client
        .sessions
        .get(&h)
        .unwrap()
        .in_streams
        .get(&sid)
        .unwrap()
        .buf
        .len();
    assert_eq!(buf_len, 0, "PUSH/unknown uni bytes must be discarded");
}

#[test]
fn stream_pause_resume_reset_stop_and_close_all_on_live_session() {
    let (mut server, mut client, cid) = establish_pair(1);
    let stream = u32::try_from(client.open_stream(cid, 0, StreamKind::Bidi)).expect("client bidi");
    assert_eq!(client.stream_write(stream, b"pause-me"), 8);
    let mut peer = None;
    let mut received = Vec::new();
    for _ in 0..600 {
        relay_client_to_server(&mut client, &mut server);
        relay_server_to_client(&mut server, &mut client);
        while let Some(event) = server.poll_event() {
            match event {
                WtEvent::StreamOpened { stream, .. } => {
                    assert!(peer.replace(stream).is_none());
                    server.stream_resume(stream);
                }
                WtEvent::StreamData { stream, data, .. } => {
                    assert_eq!(peer, Some(stream));
                    received.extend(data);
                }
                _ => {}
            }
        }
        if received.len() >= 8 {
            break;
        }
    }
    assert_eq!(received, b"pause-me");
    let peer = peer.expect("server accepted stream");
    server.stream_pause(peer);
    assert!(server.paused.contains(&peer));
    server.stream_resume(peer);
    assert!(!server.paused.contains(&peer));

    // Reset our send half and stop the opposite direction. Both notifications
    // must reach the peer on the accepted handle with their own code.
    client.stream_reset(stream, 0x11);
    client.stream_stop(stream, 0x22);
    let mut resets = Vec::new();
    let mut stops = Vec::new();
    for _ in 0..600 {
        relay_client_to_server(&mut client, &mut server);
        relay_server_to_client(&mut server, &mut client);
        while let Some(event) = server.poll_event() {
            match event {
                WtEvent::StreamReset { stream, code, .. } => resets.push((stream, code)),
                WtEvent::StreamStopped { stream, code, .. } => stops.push((stream, code)),
                _ => {}
            }
        }
        if !resets.is_empty() && !stops.is_empty() {
            break;
        }
    }
    assert_eq!(resets, [(peer, 0x11)]);
    assert_eq!(stops, [(peer, 0x22)]);
    let now = Instant::now();
    client.close_all(0x5c, b"bye", now);
    server.close_all(0x5c, b"bye", now);
    assert!(client.id_to_handle.is_empty());
    assert!(server.id_to_handle.is_empty());
}

#[test]
fn emit_stream_reset_and_stopped_helpers_push_events() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    endpoint.handle_to_id.insert(h, 3);
    endpoint.id_to_handle.insert(3, h);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    endpoint.index_insert(42, h, sid, 0);

    endpoint.emit_stream_reset(h, sid, 7);
    endpoint.on_stream_stopped(h, sid, remap_wt_app_error(9));
    // Unknown stream id is a no-op.
    endpoint.emit_stream_reset(h, StreamId::new(Side::Client, Dir::Bi, 9), 1);
    endpoint.on_stream_stopped(
        h,
        StreamId::new(Side::Client, Dir::Bi, 9),
        remap_wt_app_error(1),
    );

    let events: Vec<_> = endpoint.events.drain(..).collect();
    assert_eq!(events.len(), 2, "unknown IDs produce no events");
    assert!(events.iter().any(|e| matches!(
        e,
        WtEvent::StreamReset {
            conn: 3,
            stream: 42,
            code: 7
        }
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        WtEvent::StreamStopped {
            conn: 3,
            stream: 42,
            code: 9
        }
    )));
    assert_eq!(endpoint.stream_handle_for(h, sid), Some(42));
}

#[test]
fn stream_write_finish_on_unknown_and_next_timeout_without_conns() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut endpoint = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    assert_eq!(endpoint.stream_write(99, b"x"), -1);
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_STREAM_RESET: unknown stream")
    );
    endpoint.stream_finish(99);
    endpoint.stream_reset(99, 1);
    endpoint.stream_stop(99, 1);
    assert_eq!(endpoint.next_timeout_ms(), -1.0);

    let h = ConnectionHandle(0);
    endpoint.handle_to_id.insert(h, 1);
    endpoint.id_to_handle.insert(1, h);
    endpoint.sessions.insert(h, Session::default());
    assert_eq!(endpoint.open_stream(1, 0, StreamKind::Bidi), -1);
    assert_eq!(
        endpoint.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: session not established")
    );
}

#[test]
fn stream_write_blocked_and_reset_error_arms() {
    let (mut server, mut client, cid) = establish_pair(2);
    let stream = client.open_stream(cid, 0, StreamKind::Bidi);
    assert!(stream > 0);
    let stream = stream as u32;
    // Deliver STREAM frames so the stream exists, then stop pumping so the
    // send window cannot grow — subsequent large writes block.
    for _ in 0..40 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while client.poll_event().is_some() {}
    }
    let chunk = vec![0u8; 64 * 1024];
    let mut saw_blocked = false;
    for _ in 0..4_000 {
        let n = client.stream_write(stream, &chunk);
        if n == 0 {
            assert!(
                client.take_last_error().unwrap_or_default()
                    == "E_BACKPRESSURE_TIMEOUT: stream write blocked",
                "Blocked write must set backpressure diagnostic"
            );
            saw_blocked = true;
            break;
        }
        assert!(n > 0, "unexpected write failure before block");
    }
    assert!(saw_blocked, "unpumped large writes must eventually Block");

    let stream2 = client.open_stream(cid, 0, StreamKind::Bidi);
    assert!(stream2 > 0);
    let stream2 = stream2 as u32;
    for _ in 0..40 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while client.poll_event().is_some() {}
    }
    client.stream_reset(stream2, 7);
    assert_eq!(client.stream_write(stream2, b"after-reset"), -1);
    assert!(
        client
            .take_last_error()
            .unwrap_or_default()
            .starts_with("E_STREAM_RESET: ")
    );
}

/// §6 teardown must not reach for a stream half that does not exist. A
/// unidirectional stream has only one, owned by whichever side opened it, and
/// quinn-proto asserts on the other — which in wasm is an unreachable trap, not
/// a catchable error. Closing a session that owns a self-opened uni stream
/// (and one the peer opened) has to survive.
#[test]
fn closing_a_session_with_unidirectional_streams_does_not_trap() {
    let (mut server, mut client, cid) = endpoints();
    let mut established = false;

    for _ in 0..800 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                established = true;
            }
        }
        while server.poll_event().is_some() {}
        if established {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(established, "session must establish");

    // Send-only half locally, and let the peer's uni stream arrive so the
    // recv-only case is covered on the client too.
    assert!(client.open_stream(cid, 0, StreamKind::Uni) > 0);
    let scid = *server.id_to_handle.keys().next().unwrap();
    assert!(server.open_stream(scid, 0, StreamKind::Uni) > 0);
    let mut peers = [0; 2];
    for _ in 0..200 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        for (i, endpoint) in [&mut client, &mut server].into_iter().enumerate() {
            while let Some(event) = endpoint.poll_event() {
                if let WtEvent::StreamOpened { bidi: false, .. } = event {
                    peers[i] += 1;
                }
            }
        }
        if !a && !b {
            break;
        }
    }

    assert_eq!(peers, [1, 1]);
    assert!(client.close_wt_session(cid, 0, 7, b"bye"));
    assert!(server.close_wt_session(scid, 0, 7, b"bye"));
}

/// A secondary CONNECT stream past its 200 carries only session capsules: DATA
/// frames are fed to the capsule assembler, unknown extensions are skipped,
/// and an unknown stream is a no-op rather than a spin.
#[test]
fn extra_connect_stream_feeds_only_data_frames_to_the_capsule_parser() {
    use quinn_proto::{Dir, Side};

    let (mut server, h, _primary) =
        server_with_request(h3::encode_connect_request("localhost", "/"));
    let extra = StreamId::new(Side::Client, Dir::Bi, 1);

    // No buffer for this stream at all: return immediately, no events.
    server.parse_extra_connect_capsules(h, extra);
    assert!(server.events.is_empty());

    let sess = server.sessions.get_mut(&h).expect("session");
    sess.extra_sessions.insert(extra);
    // An unknown extension on a secondary CONNECT is discarded.
    sess.extra_rx
        .entry(extra)
        .or_default()
        .extend_from_slice(&h3::frame_wrap(
            0x21,
            &crate::capsule::encode_close(17, b"must be ignored"),
        ));
    server.parse_extra_connect_capsules(h, extra);
    assert!(
        server.events.is_empty(),
        "a non-DATA frame must not reach the capsule assembler"
    );
    assert!(
        server
            .sessions
            .get(&h)
            .and_then(|s| s.extra_rx.get(&extra))
            .expect("buffer retained")
            .is_empty(),
        "the discarded frame must still be consumed from the buffer"
    );

    // A DATA frame carrying CLOSE_WEBTRANSPORT_SESSION retires just this session.
    let close = crate::capsule::encode_close(9, b"done");
    server
        .sessions
        .get_mut(&h)
        .expect("session")
        .extra_rx
        .entry(extra)
        .or_default()
        .extend_from_slice(&h3::frame_wrap(h3::frame::DATA, &close));
    server.parse_extra_connect_capsules(h, extra);

    let closed = server
        .events
        .iter()
        .filter_map(|ev| match ev {
            WtEvent::SessionClosed {
                session_id,
                code,
                reason,
                ..
            } => Some((*session_id, *code, reason.clone())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(closed, vec![(u64::from(extra), 9, "done".to_string())]);
    assert!(
        !server
            .sessions
            .get(&h)
            .expect("session")
            .extra_sessions
            .contains(&extra),
        "the closed secondary session must be retired"
    );
}

/// Resuming a stream that was never paused must be a no-op, not a spurious
/// read pass over an unrelated connection.
#[test]
fn stream_resume_on_an_unpaused_stream_is_a_no_op() {
    let (mut server, _h, _sid) = server_with_request(h3::encode_connect_request("localhost", "/"));
    server.stream_resume(4242);
    assert!(server.events.is_empty());

    server.stream_pause(4242);
    assert!(
        !server.paused.contains(&4242),
        "unknown handle cannot be paused"
    );
    server.stream_resume(4242);
    assert!(
        !server.paused.contains(&4242),
        "unknown resume must remain a no-op"
    );
}

/// A live client must deliver ordinary WT data before handling CONNECT
/// capsules in the same read pass. A capsule must never become user data.
#[test]
fn read_streams_skips_self_opened_connect_streams() {
    use super::stream_release::{conn, drain, opened_handle, pump};

    let (mut server, mut client, cid) = establish_pair(2);
    let server_id = conn(&server);
    let h = client.id_to_handle[&cid];
    let sid = u64::try_from(client.open_wt_session(cid)).expect("secondary CONNECT");
    pump(&mut client, &mut server, 40);
    let extra = StreamId::from(VarInt::from_u64(sid).unwrap());
    assert!(client.sessions[&h].extra_sessions.contains(&extra));
    drain(&mut client);
    drain(&mut server);
    let plain = u32::try_from(client.open_stream(cid, 0, StreamKind::Bidi)).expect("primary bidi");
    pump(&mut client, &mut server, 40);
    let peer = opened_handle(&drain(&mut server));
    drain(&mut client);
    assert_eq!(server.stream_write(peer, b"reply"), 5);
    assert!(server.drain_wt_session(server_id, sid));

    // Queue the peer flight in QUIC without running the endpoint pump.
    let now = Instant::now();
    let mut packets = Vec::new();
    server.poll_transmits(now, &mut packets);
    for (packet, _) in packets {
        if let Some(quinn_proto::DatagramEvent::ConnectionEvent(handle, event)) =
            client.inner.handle(
                now,
                SADDR.parse().unwrap(),
                None,
                None,
                bytes::BytesMut::from(packet.as_slice()),
                &mut Vec::new(),
            )
        {
            assert_eq!(handle, h);
            client.conns.get_mut(&h).unwrap().handle_event(event);
        }
    }
    client.read_streams(h, now);
    let events = drain(&mut client);
    assert!(
        matches!(events.as_slice(), [
        WtEvent::StreamData {conn, stream, data, fin: false, ..},
        WtEvent::SessionDraining {conn: drain_conn, session_id}
    ] if *conn == cid && *stream == plain && data == b"reply" && *drain_conn == cid && *session_id == sid),
        "live WT reply must precede the secondary drain: {events:?}"
    );
    assert!(
        client.sessions[&h]
            .extra_rx
            .get(&extra)
            .is_none_or(|buf| buf.is_empty())
    );

    // Also model a stale generic index for this CONNECT. With both CONNECTs
    // now idle, each must be polled exactly once, in the protocol pass only.
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .self_bidi
        .insert(extra, 77);
    stream_read_one::PROTOCOL_READS.with_borrow_mut(Vec::clear);
    client.read_streams(h, now);
    let primary = client.sessions[&h].primary.stream().unwrap();
    assert_ne!(primary, extra);
    let mut reads = stream_read_one::PROTOCOL_READS.take();
    reads.sort_unstable();
    let mut expected = [primary, extra];
    expected.sort_unstable();
    assert_eq!(reads, expected, "missing or duplicate CONNECT read");
    assert!(drain(&mut client).is_empty());
}

#[test]
fn stream_header_opened_under_backpressure_reaches_peer_before_payload() {
    let (mut server, mut client, _cid) = establish_pair(2);
    let sconn = *server.id_to_handle.keys().next().unwrap();
    let sid = server_primary_session(&server);
    let bulk = exhaust_send_window(&mut server, sconn);

    let victim = server.open_stream(sconn, sid, StreamKind::Uni);
    assert!(
        victim > 0,
        "open must succeed or fail, never lose the header"
    );
    let (connection, wire_id) = server.stream_index[&(victim as u32)];
    assert!(
        server.sessions[&connection]
            .pending_out
            .contains_key(&wire_id),
        "the stream-type header must be queued, not dropped"
    );
    let victim = victim as u32;
    // Payload must not overtake the queued header.
    assert_eq!(server.stream_write(victim, b"IMPORTANT"), 0);

    let mut accepted = false;
    let mut opened = std::collections::HashSet::new();
    let mut receiver = None;
    let mut per_stream: HashMap<u32, Vec<u8>> = HashMap::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut quiet = 0;
    while std::time::Instant::now() < deadline {
        let a = relay_server_to_client(&mut server, &mut client);
        let b = relay_client_to_server(&mut client, &mut server);
        if !accepted && server.stream_write(victim, b"IMPORTANT") > 0 {
            accepted = true;
            server.stream_finish(victim);
        }
        for s in &bulk {
            let _ = server.stream_write(*s, &[]);
        }
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::StreamOpened { stream, .. } => {
                    assert!(opened.insert(stream));
                    if client.stream_index[&stream].1 == wire_id {
                        receiver = Some(stream);
                    }
                    client.stream_resume(stream);
                }
                WtEvent::StreamData { stream, data, .. } => {
                    per_stream.entry(stream).or_default().extend(data);
                }
                _ => {}
            }
        }
        while server.poll_event().is_some() {}
        if !a && !b && accepted {
            quiet += 1;
            if quiet > 50 {
                break;
            }
        } else {
            quiet = 0;
        }
    }
    assert!(
        accepted,
        "payload write must be accepted once the window opens"
    );
    assert_eq!(
        opened.len(),
        bulk.len() + 1,
        "peer must see every opened stream"
    );
    assert_eq!(
        per_stream[&receiver.expect("peer handle for late stream")],
        b"IMPORTANT"
    );
    assert_eq!(
        per_stream
            .values()
            .filter(|d| d.as_slice() == b"IMPORTANT")
            .count(),
        1,
        "exactly the payload, intact, on the late stream"
    );
    assert!(!has_pending_out(&server), "queued prefix fully flushed");
}

#[test]
fn pending_protocol_prefix_is_discarded_on_reset() {
    let (mut server, _client, _cid) = establish_pair(2);
    let sconn = *server.id_to_handle.keys().next().unwrap();
    let sid = server_primary_session(&server);
    let _bulk = exhaust_send_window(&mut server, sconn);
    let pending_count = |ep: &WtEndpoint| {
        ep.sessions
            .values()
            .map(|s| s.pending_out.len())
            .sum::<usize>()
    };
    let before = pending_count(&server);
    let victim =
        u32::try_from(server.open_stream(sconn, sid, StreamKind::Uni)).expect("late stream");
    let (connection, wire_id) = server.stream_index[&victim];
    assert!(
        server.sessions[&connection]
            .pending_out
            .contains_key(&wire_id)
    );
    assert_eq!(pending_count(&server), before + 1);
    server.stream_reset(victim, 5);
    assert!(
        !server.sessions[&connection]
            .pending_out
            .contains_key(&wire_id)
    );
    assert_eq!(pending_count(&server), before);
}

/// A peer stream opens paused: the host learns of it, but its bytes stay in
/// the transport, charged to no budget, until the host resumes it.
#[test]
fn a_peer_stream_delivers_nothing_until_the_host_resumes_it() {
    fn relay(server: &mut WtEndpoint, client: &mut WtEndpoint, events: &mut Vec<WtEvent>) {
        for _ in 0..40 {
            let moved =
                relay_client_to_server(client, server) | relay_server_to_client(server, client);
            while let Some(ev) = server.poll_event() {
                events.push(ev);
            }
            while client.poll_event().is_some() {}
            if !moved {
                break;
            }
        }
    }
    let data_of = |events: &[WtEvent]| -> Vec<u8> {
        events
            .iter()
            .filter_map(|ev| match ev {
                WtEvent::StreamData { data, .. } => Some(data.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    };
    let (mut server, mut client, cid) = establish_pair(1);
    let sid = server_primary_session(&server);
    let s = client.open_stream(cid, sid, StreamKind::Uni);
    assert!(s > 0);
    assert_eq!(client.stream_write(s as u32, b"held"), 4);
    client.stream_finish(s as u32);
    let mut events = Vec::new();
    relay(&mut server, &mut client, &mut events);
    let handle = events
        .iter()
        .find_map(|ev| match ev {
            WtEvent::StreamOpened { stream, .. } => Some(*stream),
            _ => None,
        })
        .expect("the host learns of the stream");
    assert!(server.paused.contains(&handle));
    assert!(data_of(&events).is_empty());
    assert_eq!(server.governor.snapshot(0, None).queued_bytes_global, 0);
    server.stream_resume(handle);
    relay(&mut server, &mut client, &mut events);
    assert_eq!(data_of(&events), b"held");
}

#[test]
fn incomplete_wt_session_id_never_routes_or_allocates_even_at_fin() {
    use crate::endpoint::stream_dispatch_wt::InStreamRoute;
    use quinn_proto::{Dir, Side};

    let h = ConnectionHandle(0);
    let id = StreamId::new(Side::Server, Dir::Uni, 0);
    // Session 64 is live: its id is the CONNECT stream's.
    let connect = StreamId::new(Side::Client, Dir::Bi, 16);
    assert_eq!(u64::from(connect), 64);
    for finished in [false, true] {
        let mut client =
            WtEndpoint::new(Side::Client, CADDR.parse().unwrap(), SADDR.parse().unwrap()).unwrap();
        client.handle_to_id.insert(h, 9);
        client.id_to_handle.insert(9, h);
        let mut session = Session {
            primary: Primary::live_opened(connect),
            ..Session::default()
        };
        session.in_streams.insert(
            id,
            InStream {
                kind: Some(h3::stream_type::WT_UNI),
                is_bidi: false,
                wt_session_id: None,
                handle: None,
                connect_admitted: false,
                request_headers_seen: false,
                // 0x40 starts a two-byte varint. The second byte is still missing.
                buf: vec![0x40].into(),
            },
        );
        client.sessions.insert(h, session);
        let next = client.next_stream;
        // Failed decode leaves the session id unread. Taking the !finished
        // return or falling through to the adjacent unread-id return is
        // equivalent.
        let route = client.route_wt_in_stream(h, id, false, finished, Instant::now());
        assert!(matches!(route, InStreamRoute::None));
        let stream = &client.sessions[&h].in_streams[&id];
        assert_eq!(stream.buf, [0x40]);
        assert_eq!(stream.wt_session_id, None);
        assert_eq!(stream.handle, None);
        assert_eq!(client.next_stream, next);
        assert!(client.stream_reservations.is_empty());
        if !finished {
            // Complete the same ID and prove that the configured owner can open.
            client
                .sessions
                .get_mut(&h)
                .unwrap()
                .in_streams
                .get_mut(&id)
                .unwrap()
                .buf
                .extend_from_slice(&[0x40]);
            let route = client.route_wt_in_stream(h, id, false, false, Instant::now());
            assert!(matches!(route, InStreamRoute::WtData {
                handle, opened: Some((9, 64, opened, false)), payload
            } if handle == next && opened == next && payload.is_empty()));
        }
    }
}

#[test]
fn a_wt_stream_naming_the_second_of_two_live_sessions_opens_on_it() {
    use crate::endpoint::stream_dispatch_wt::InStreamRoute;
    use quinn_proto::{Dir, Side};

    let h = ConnectionHandle(0);
    let id = StreamId::new(Side::Server, Dir::Uni, 0);
    let primary = StreamId::new(Side::Client, Dir::Bi, 16);
    let extra = StreamId::new(Side::Client, Dir::Bi, 20);
    assert_eq!((u64::from(primary), u64::from(extra)), (64, 80));
    let mut client =
        WtEndpoint::new(Side::Client, CADDR.parse().unwrap(), SADDR.parse().unwrap()).unwrap();
    client.handle_to_id.insert(h, 9);
    client.id_to_handle.insert(9, h);
    let mut session = Session {
        primary: Primary::live_opened(primary),
        ..Session::default()
    };
    session.extra_sessions.insert(extra);
    session.in_streams.insert(
        id,
        InStream {
            kind: Some(h3::stream_type::WT_UNI),
            is_bidi: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            // Two-byte varint 80, then one payload byte.
            buf: vec![0x40, 0x50, 7].into(),
        },
    );
    client.sessions.insert(h, session);
    let next = client.next_stream;
    let route = client.route_wt_in_stream(h, id, false, false, Instant::now());
    assert!(
        matches!(route, InStreamRoute::WtData {
            handle, opened: Some((9, 80, opened, false)), ref payload
        } if handle == next && opened == next && payload == &[7]),
        "a stream naming a live non-primary session must open on it"
    );
    assert_eq!(client.sessions[&h].in_streams[&id].wt_session_id, Some(80));
}

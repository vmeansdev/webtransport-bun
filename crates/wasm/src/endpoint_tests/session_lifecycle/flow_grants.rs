use super::*;

// --- stage 2: what we grant the peer ---

fn limits_with(bidi: usize, uni: usize) -> WasmLimits {
    WasmLimits {
        max_streams_per_session_bidi: bidi,
        max_streams_per_session_uni: uni,
        ..WasmLimits::default()
    }
}

/// A paired server (two sessions allowed) and client, built from the given
/// endpoints and driven until the primary session is established.
fn pair_from(mut server: WtEndpoint, mut client: WtEndpoint) -> (WtEndpoint, WtEndpoint, u32) {
    server.set_wt_max_sessions(2);
    let cid = client.connect("localhost") as u32;
    let mut ok = false;
    for _ in 0..600 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            ok |= matches!(ev, WtEvent::SessionEstablished { .. });
        }
        while server.poll_event().is_some() {}
        if ok && !moved {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(ok, "primary session must establish");
    pump(&mut client, &mut server, 40);
    (server, client, cid)
}

fn pair_with(
    server_limits: WasmLimits,
    client_limits: WasmLimits,
    client_sessions: u64,
) -> (WtEndpoint, WtEndpoint, u32) {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let server = WtEndpoint::new_with_limits(Side::Server, saddr, caddr, server_limits).unwrap();
    let mut client =
        WtEndpoint::new_with_limits(Side::Client, caddr, saddr, client_limits).unwrap();
    client.set_wt_max_sessions(client_sessions);
    pair_from(server, client)
}

fn recv_of(ep: &WtEndpoint, session: u64) -> &crate::flow_control::RecvFlow {
    let s = ep.sessions.values().next().unwrap();
    s.recv_flow
        .iter()
        .find(|(k, _)| u64::from(**k) == session)
        .map(|(_, rec)| &rec.flow)
        .expect("a receive record for the session")
}

fn stream_limits(ep: &WtEndpoint, session: u64) -> (Option<u64>, Option<u64>) {
    let flow = flow_of(ep, session);
    (flow.streams_bidi_limit(), flow.streams_uni_limit())
}

/// Open a QUIC stream that names `session` the way a WebTransport peer
/// would, bypassing our own send-side limits.
fn raw_stream(client: &mut WtEndpoint, cid: u32, session: u64, bidi: bool, fin: bool) -> StreamId {
    let ch = client.id_to_handle[&cid];
    let conn = client.conns.get_mut(&ch).unwrap();
    let id = conn
        .streams()
        .open(if bidi { Dir::Bi } else { Dir::Uni })
        .expect("a free stream");
    let mut bytes = Vec::new();
    let kind = if bidi {
        h3::frame::WT_BIDI
    } else {
        h3::stream_type::WT_UNI
    };
    crate::varint::encode(kind, &mut bytes);
    crate::varint::encode(session, &mut bytes);
    bytes.extend_from_slice(b"x");
    let mut send = conn.send_stream(id);
    send.write(&bytes).unwrap();
    if fin {
        send.finish().unwrap();
    }
    id
}

/// A raw uni stream that carries only `bytes` before its FIN or reset.
fn raw_prefix_stream(client: &mut WtEndpoint, cid: u32, bytes: &[u8], reset: bool) {
    let ch = client.id_to_handle[&cid];
    let conn = client.conns.get_mut(&ch).unwrap();
    let id = conn.streams().open(Dir::Uni).expect("a free stream");
    let mut send = conn.send_stream(id);
    if !bytes.is_empty() {
        send.write(bytes).unwrap();
    }
    if reset {
        send.reset(VarInt::from_u32(5)).unwrap();
    } else {
        send.finish().unwrap();
    }
}

fn opened_streams(events: &[WtEvent]) -> Vec<(u32, bool)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            WtEvent::StreamOpened { stream, bidi, .. } => Some((*stream, *bidi)),
            _ => None,
        })
        .collect()
}

fn closed_codes(events: &[WtEvent]) -> Vec<(u64, u32)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            WtEvent::SessionClosed {
                session_id, code, ..
            } => Some((*session_id, *code)),
            _ => None,
        })
        .collect()
}

#[test]
fn the_first_grants_are_the_configured_windows_and_data_stays_maximum() {
    let (server, client, _cid) = pair_with(limits_with(4, 7), WasmLimits::default(), 2);
    let sid = primary_id(&client);
    assert_eq!(
        limits(flow_of(&client, sid)),
        (Some(4), Some(7), Some((1 << 62) - 1))
    );
    assert_eq!(limits(flow_of(&server, sid)), GRANTED);
    assert_eq!(recv_of(&server, sid).advertised(StreamKind::Bidi), 4);
    assert_eq!(recv_of(&server, sid).advertised(StreamKind::Uni), 7);
    assert_eq!(recv_of(&client, sid).advertised(StreamKind::Bidi), 200);
}

fn churn_through_a_small_window(kind: StreamKind) {
    const WINDOW: u64 = 4;
    const TOTAL: usize = 14;
    let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 2);
    let sid = primary_id(&client);
    drain(&mut client);
    drain(&mut server);

    let (mut opened, mut seen_by_server, mut ran_ahead) = (0usize, 0usize, false);
    let (b, u) = stream_limits(&client, sid);
    let mut limits_seen: Vec<u64> = vec![
        match kind {
            StreamKind::Bidi => b,
            StreamKind::Uni => u,
        }
        .expect("granted"),
    ];
    for _ in 0..400 {
        while opened < TOTAL {
            let handle = client.open_stream(cid, sid, kind);
            if handle < 0 {
                assert_eq!(client.take_last_error().as_deref(), Some(LIMIT_ERROR));
                ran_ahead = true;
                break;
            }
            assert_eq!(client.stream_write(handle as u32, b"x"), 1);
            client.stream_finish(handle as u32);
            opened += 1;
        }
        pump(&mut client, &mut server, 40);
        for (stream, is_bidi) in opened_streams(&drain(&mut server)) {
            seen_by_server += 1;
            if is_bidi {
                server.stream_finish(stream);
            }
        }
        pump(&mut client, &mut server, 40);
        drain(&mut client);
        let (b, u) = stream_limits(&client, sid);
        let limit = match kind {
            StreamKind::Bidi => b,
            StreamKind::Uni => u,
        }
        .expect("granted");
        if limits_seen.last() != Some(&limit) {
            limits_seen.push(limit);
            assert!(
                limit - WINDOW <= recv_of(&server, sid).released(kind),
                "limit {limit} was granted before its streams were released"
            );
        }
        if seen_by_server == TOTAL && server.stream_index.is_empty() {
            break;
        }
        // A finished bidi half is released once its FIN is acked, and the
        // client delays that ACK by up to quinn's `max_ack_delay`.
        std::thread::sleep(Duration::from_millis(5));
        let now = Instant::now();
        server.handle_timeout(now);
        client.handle_timeout(now);
    }
    pump(&mut client, &mut server, 40);
    let (b, u) = stream_limits(&client, sid);
    let last = match kind {
        StreamKind::Bidi => b,
        StreamKind::Uni => u,
    }
    .unwrap();
    if limits_seen.last() != Some(&last) {
        limits_seen.push(last);
    }

    assert_eq!((opened, seen_by_server), (TOTAL, TOTAL));
    assert!(ran_ahead, "the opener must have run ahead of the grant");
    assert_eq!(limits_seen[0], WINDOW);
    assert!(
        limits_seen.windows(2).all(|w| w[0] < w[1]),
        "{limits_seen:?}"
    );
    let rec = recv_of(&server, sid);
    assert_eq!(
        (rec.opened(kind), rec.released(kind)),
        (TOTAL as u64, TOTAL as u64)
    );
    assert_eq!(rec.advertised(kind), last);
    assert!(last > 3 * WINDOW, "{limits_seen:?}");
    assert!(last <= TOTAL as u64 + WINDOW);
    assert!(server.stream_index.is_empty() && server.half_done.is_empty());
}

#[test]
fn uni_streams_beyond_three_windows_flow_through_a_small_window() {
    churn_through_a_small_window(StreamKind::Uni);
}

#[test]
fn bidi_streams_beyond_three_windows_flow_through_a_small_window() {
    churn_through_a_small_window(StreamKind::Bidi);
}

#[test]
fn a_grant_waits_for_a_backlogged_connect_stream_and_carries_the_newest_value() {
    let (mut server, mut client, cid) = pair_with(limits_with(4, 200), WasmLimits::default(), 2);
    let (sconn, sid) = (only_conn(&server), primary_id(&client));
    drain(&mut client);
    drain(&mut server);
    for _ in 0..4 {
        let handle = client.open_stream(cid, sid, StreamKind::Bidi);
        assert!(handle > 0);
        assert_eq!(client.stream_write(handle as u32, b"x"), 1);
        client.stream_finish(handle as u32);
    }
    pump(&mut client, &mut server, 40);
    let streams = opened_streams(&drain(&mut server));
    assert_eq!(streams.len(), 4);

    exhaust_send_window(&mut server, sconn);
    assert!(server.drain_wt_session(sconn, sid));
    let connect = server
        .sessions
        .values()
        .next()
        .unwrap()
        .primary
        .stream()
        .unwrap();
    let backlogged = |server: &WtEndpoint| {
        server
            .sessions
            .values()
            .next()
            .unwrap()
            .pending_out
            .contains_key(&connect)
    };
    assert!(backlogged(&server));

    // Reset, not finished: a finished half is released only once its FIN is
    // acked, and this window lets nothing through.
    for (stream, _) in &streams[..3] {
        server.stream_reset(*stream, 0);
    }
    assert_eq!(recv_of(&server, sid).released(StreamKind::Bidi), 3);
    let now = Instant::now();
    server.handle_timeout(now);
    server.poll_transmits(now, &mut Vec::new());
    assert!(backlogged(&server), "the window is still closed");
    assert_eq!(
        recv_of(&server, sid).advertised(StreamKind::Bidi),
        4,
        "a grant must not be taken while the CONNECT stream has a backlog"
    );
    assert_eq!(
        recv_of(&server, sid)
            .clone()
            .take_due_grant(StreamKind::Bidi),
        Some(7)
    );

    let mut seen = vec![stream_limits(&client, sid).0.unwrap()];
    for _ in 0..1000 {
        let a = relay_client_to_server(&mut client, &mut server);
        let b = relay_server_to_client(&mut server, &mut client);
        accept_peer_streams(&mut client);
        drain(&mut client);
        drain(&mut server);
        let limit = stream_limits(&client, sid).0.unwrap();
        if seen.last() != Some(&limit) {
            seen.push(limit);
        }
        if limit == 7 && !backlogged(&server) {
            break;
        }
        if !a && !b {
            std::thread::sleep(Duration::from_millis(2));
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert_eq!(seen, vec![4, 7], "only the newest grant becomes visible");
    assert_eq!(recv_of(&server, sid).advertised(StreamKind::Bidi), 7);
}

#[test]
fn nothing_is_granted_after_the_session_is_closed() {
    let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 2);
    let (sconn, sid) = (only_conn(&server), primary_id(&client));
    let h = server.id_to_handle[&sconn];
    drain(&mut client);
    drain(&mut server);
    for _ in 0..4 {
        let handle = client.open_stream(cid, sid, StreamKind::Bidi);
        assert_eq!(client.stream_write(handle as u32, b"x"), 1);
        client.stream_finish(handle as u32);
    }
    pump(&mut client, &mut server, 40);
    let streams = opened_streams(&drain(&mut server));
    for (stream, _) in &streams[..3] {
        server.stream_reset(*stream, 0);
    }
    assert_eq!(recv_of(&server, sid).released(StreamKind::Bidi), 3);

    assert!(server.close_wt_session(sconn, sid, 0, b"bye"));
    assert!(server.sessions[&h].recv_flow.is_empty());
    server.emit_flow_grants(h);
    assert!(server.sessions[&h].pending_out.is_empty());
    pump(&mut client, &mut server, 40);
    let cev = drain(&mut client);
    assert_eq!(closed_codes(&cev), vec![(sid, 0)], "{cev:?}");
    assert!(client.take_last_error().is_none());
    assert!(server.take_last_error().is_none());
}

#[test]
fn a_peer_that_ignores_our_limit_keeps_working_unless_it_runs_flow_control() {
    // The client allows one session: it grants nothing and sends no
    // flow-control capsule, like Chromium, Firefox or Safari on macOS 27.
    let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 1);
    let sid = primary_id(&client);
    drain(&mut server);
    for _ in 0..12 {
        raw_stream(&mut client, cid, sid, false, true);
        pump(&mut client, &mut server, 40);
    }
    let sev = drain(&mut server);
    assert_eq!(opened_streams(&sev).len(), 12);
    assert!(closed_codes(&sev).is_empty(), "{sev:?}");
    assert_eq!(recv_of(&server, sid).opened(StreamKind::Uni), 12);
    assert!(server.stream_index.is_empty());
}

#[test]
fn the_per_session_cap_still_rejects_only_the_excess_stream() {
    let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 1);
    let sid = primary_id(&client);
    drain(&mut server);
    for _ in 0..5 {
        raw_stream(&mut client, cid, sid, false, false);
    }
    pump(&mut client, &mut server, 40);
    let sev = drain(&mut server);
    assert_eq!(opened_streams(&sev).len(), 4, "{sev:?}");
    assert!(closed_codes(&sev).is_empty());
    assert!(
        server
            .take_last_error()
            .is_some_and(|e| e.contains("maxStreamsPerSessionUni"))
    );
    // The rejected stream was counted and its credit came straight back.
    let rec = recv_of(&server, sid);
    assert_eq!(
        (rec.opened(StreamKind::Uni), rec.released(StreamKind::Uni)),
        (5, 1)
    );
    assert_eq!(
        rec.advertised(StreamKind::Uni),
        5,
        "the grant for it was taken"
    );
}

#[test]
fn a_stream_rejected_by_the_rate_limiter_gives_its_credit_back_at_once() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let server = WtEndpoint::with_options(
        Side::Server,
        saddr,
        caddr,
        EndpointOptions {
            limits: limits_with(10, 10),
            rate_limits: WasmRateLimits {
                stream_opens_per_sec: 1,
                stream_opens_burst: 2,
                ..WasmRateLimits::default()
            },
            ..EndpointOptions::default()
        },
    )
    .unwrap();
    let client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let (mut server, mut client, cid) = {
        let mut client = client;
        client.set_wt_max_sessions(1);
        pair_from(server, client)
    };
    let sid = primary_id(&client);
    drain(&mut server);
    for _ in 0..3 {
        raw_stream(&mut client, cid, sid, false, false);
    }
    pump(&mut client, &mut server, 40);
    let sev = drain(&mut server);
    assert_eq!(opened_streams(&sev).len(), 2, "{sev:?}");
    assert!(
        server
            .take_last_error()
            .is_some_and(|e| e.starts_with("E_RATE_LIMITED"))
    );
    let rec = recv_of(&server, sid);
    assert_eq!(
        (rec.opened(StreamKind::Uni), rec.released(StreamKind::Uni)),
        (3, 1)
    );
}

#[test]
fn a_flow_control_peer_that_overruns_its_credit_loses_only_that_session() {
    let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 2);
    let primary = primary_id(&client);
    let (second, _) = open_session(&mut client, &mut server, cid);
    let sconn = only_conn(&server);
    pump(&mut client, &mut server, 40);
    drain(&mut server);
    drain(&mut client);
    for _ in 0..5 {
        raw_stream(&mut client, cid, primary, false, false);
    }
    pump(&mut client, &mut server, 40);
    let sev = drain(&mut server);
    assert_eq!(
        closed_codes(&sev),
        vec![(primary, crate::wt_error::WT_FLOW_CONTROL_ERROR)],
        "{sev:?}"
    );
    assert!(
        server
            .take_last_error()
            .is_some_and(|e| e.contains("stream limit exceeded"))
    );
    assert!(
        !sev.iter()
            .any(|ev| matches!(ev, WtEvent::ConnectionClosed { .. }))
    );
    assert!(
        server.open_stream(sconn, second, StreamKind::Bidi) > 0,
        "the other session lives"
    );
    assert_eq!(flow_records(&server), 1);
}

#[test]
fn a_true_multi_session_peer_is_held_to_its_credit_even_before_it_sends_a_capsule() {
    let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 1);
    let sid = primary_id(&client);
    // Announce the draft-13 codepoint with two sessions, as Safari does.
    let h = server.id_to_handle[&only_conn(&server)];
    server
        .sessions
        .get_mut(&h)
        .unwrap()
        .peer_settings
        .as_mut()
        .unwrap()
        .max_sessions_d13 = 2;
    drain(&mut server);
    for _ in 0..5 {
        raw_stream(&mut client, cid, sid, false, false);
    }
    pump(&mut client, &mut server, 40);
    let sev = drain(&mut server);
    assert_eq!(
        closed_codes(&sev),
        vec![(sid, crate::wt_error::WT_FLOW_CONTROL_ERROR)],
        "{sev:?}"
    );
}

#[test]
fn a_stream_that_ends_before_its_session_id_is_counted_and_released_on_every_session() {
    let (mut server, mut client, cid) = pair_with(limits_with(4, 4), WasmLimits::default(), 2);
    let primary = primary_id(&client);
    let (second, _) = open_session(&mut client, &mut server, cid);
    pump(&mut client, &mut server, 40);
    drain(&mut server);

    let mut wt_type = Vec::new();
    crate::varint::encode(h3::stream_type::WT_UNI, &mut wt_type);
    raw_prefix_stream(&mut client, cid, &wt_type, true);
    raw_prefix_stream(&mut client, cid, &[], false);
    // An unknown stream type is not a WebTransport stream.
    let mut grease = Vec::new();
    crate::varint::encode(0x40, &mut grease);
    raw_prefix_stream(&mut client, cid, &grease, false);
    pump(&mut client, &mut server, 40);

    for session in [primary, second] {
        let rec = recv_of(&server, session);
        assert_eq!(
            (rec.opened(StreamKind::Uni), rec.released(StreamKind::Uni)),
            (2, 2),
            "session {session}"
        );
        assert_eq!(
            (rec.opened(StreamKind::Bidi), rec.released(StreamKind::Bidi)),
            (0, 0)
        );
    }
    assert!(opened_streams(&drain(&mut server)).is_empty());
}

#[test]
fn a_locally_opened_stream_is_never_counted() {
    let (mut server, mut client, _cid) = pair_with(limits_with(4, 4), limits_with(9, 9), 2);
    let (sconn, sid) = (only_conn(&server), primary_id(&client));
    drain(&mut server);
    drain(&mut client);
    let uni = server.open_stream(sconn, sid, StreamKind::Uni) as u32;
    let bidi = server.open_stream(sconn, sid, StreamKind::Bidi) as u32;
    assert_eq!(server.stream_write(uni, b"u"), 1);
    assert_eq!(server.stream_write(bidi, b"b"), 1);
    pump(&mut client, &mut server, 40);
    assert_eq!(opened_streams(&drain(&mut client)).len(), 2);

    for h in [uni, bidi] {
        assert_eq!(server.half_done[&h] & STREAM_COUNTED, 0);
    }
    server.stream_finish(uni);
    server.stream_finish(bidi);
    let rec = recv_of(&server, sid);
    assert_eq!(
        (rec.opened(StreamKind::Bidi), rec.released(StreamKind::Bidi)),
        (0, 0)
    );
    assert_eq!(
        (rec.opened(StreamKind::Uni), rec.released(StreamKind::Uni)),
        (0, 0)
    );
    // The client, on the other hand, counted the peer's streams.
    let rec = recv_of(&client, sid);
    assert_eq!(
        (rec.opened(StreamKind::Bidi), rec.opened(StreamKind::Uni)),
        (1, 1)
    );
}

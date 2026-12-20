use super::*;

#[test]
fn every_established_session_gets_three_grant_capsules_from_each_side() {
    let (mut server, mut client, cid) = establish_pair(2);
    pump(&mut client, &mut server, 40);
    let primary = primary_id(&client);
    assert_eq!(limits(flow_of(&client, primary)), GRANTED);
    assert_eq!(limits(flow_of(&server, primary)), GRANTED);

    let (sid, _) = open_session(&mut client, &mut server, cid);
    pump(&mut client, &mut server, 40);
    assert_eq!(limits(flow_of(&client, sid)), GRANTED);
    assert_eq!(limits(flow_of(&server, sid)), GRANTED);
}

#[test]
fn a_single_session_endpoint_writes_no_flow_capsule() {
    let (mut server, mut client, _cid) = establish_pair(1);
    pump(&mut client, &mut server, 40);
    let primary = primary_id(&client);
    assert_eq!(limits(flow_of(&client, primary)), (None, None, None));
    assert_eq!(limits(flow_of(&server, primary)), (None, None, None));
}

#[test]
fn the_servers_grants_follow_its_2xx_and_break_nothing() {
    let (mut server, mut client, _cid) = establish_pair(2);
    let sconn = only_conn(&server);
    pump(&mut client, &mut server, 40);
    // The client rejects DATA before the 2xx, so its
    // flow record holding the three grants proves they were written after
    // the response headers.
    assert_eq!(limits(flow_of(&client, primary_id(&client))), GRANTED);
    let cev = drain(&mut client);
    assert!(
        client
            .sessions
            .values()
            .next()
            .unwrap()
            .primary
            .established()
    );
    assert!(!cev.iter().any(|ev| matches!(
        ev,
        WtEvent::SessionClosed { .. } | WtEvent::ConnectionClosed { .. }
    )));
    assert!(client.take_last_error().is_none());
    assert!(server.take_last_error().is_none());
    assert!(only_conn(&server) == sconn);
}

fn assert_control_close(server: &mut WtEndpoint, code: u32) {
    let events = drain(server);
    assert!(
        matches!(events.as_slice(), [WtEvent::ConnectionClosed { conn: 1, code: actual, detail }] if *actual == code && detail.starts_with("E_PROTOCOL: ")),
        "{events:?}"
    );
}

fn settings_with_credit() -> Vec<u8> {
    let preamble = h3::encode_control_preamble_with_extra(
        2,
        &h3::QpackLocalSettings {
            max_table_capacity: 256,
            max_blocked_streams: 1,
        },
        &multi_session_settings(),
    );
    let (_, n) = crate::varint::decode(&preamble).unwrap();
    preamble[n..].to_vec()
}

#[test]
fn second_settings_closes_once_without_replacing_credit_for_any_split() {
    let first = settings_with_credit();
    let second = [0x04, 0x00]; // legal empty SETTINGS in isolation
    let frames = [first.as_slice(), &second].concat();
    for split in 0..=frames.len() {
        let (mut server, h, sid) = server_with_flow_session(2);
        server.sessions.get_mut(&h).unwrap().qpack_encoder = h3::QpackEncoder::awaiting_peer(512);
        server.sessions.get_mut(&h).unwrap().control_rx = frames[..split].to_vec().into();
        server.parse_control(h);
        if split < frames.len() {
            assert!(server.events.is_empty(), "premature close at {split}");
            let s = &server.sessions[&h];
            if split < first.len() {
                assert_eq!(s.control_rx, &first[..split]);
                assert!(s.peer_settings.is_none());
                assert_eq!(s.qpack_encoder.table().max_capacity(), 0);
                assert_eq!(limits(&s.flow[&sid]), (None, None, None));
            } else {
                assert_eq!(s.control_rx, &second[..split - first.len()]);
                assert!(s.peer_settings.is_some());
            }
            server
                .sessions
                .get_mut(&h)
                .unwrap()
                .control_rx
                .extend_from_slice(&frames[split..]);
            server.parse_control(h);
        }
        let s = &server.sessions[&h];
        assert_eq!(
            s.peer_settings.as_ref().map(|p| p.max_sessions),
            Some(2),
            "a second SETTINGS must not replace the first (split {split})"
        );
        assert_eq!(s.qpack_encoder.table().max_capacity(), 256);
        assert_eq!(limits(&s.flow[&sid]), (Some(2), Some(3), Some(1000)));
        assert!(s.control_rx.is_empty());
        assert_control_close(&mut server, 0x105);
    }
}

#[test]
fn invalid_first_settings_never_commits_partial_state_or_accepts_a_later_frame() {
    for tail in [&[0x40][..], &[0x21][..], &[0x21, 0x40][..]] {
        let (mut server, h, sid) = server_with_flow_session(2);
        let first = settings_with_credit();
        let (_, ty) = crate::varint::decode(&first).unwrap();
        let (_, width) = crate::varint::decode(&first[ty..]).unwrap();
        let payload = &first[ty + width..];
        let s = server.sessions.get_mut(&h).unwrap();
        s.qpack_encoder = h3::QpackEncoder::awaiting_peer(512);
        let mut header = vec![0x04];
        crate::varint::encode((payload.len() + tail.len()) as u64, &mut header);
        s.control_rx.extend_from_slice(&header);
        s.control_rx.extend_from_slice(payload);
        s.control_rx.extend_from_slice(tail);
        s.control_rx.extend_from_slice(&first);
        server.parse_control(h);
        assert!(server.locally_closed.contains(&h));
        server.sessions.get_mut(&h).unwrap().control_rx = first.into();
        server.parse_control(h);
        let s = &server.sessions[&h];
        assert!(
            s.peer_settings.is_none(),
            "a valid SETTINGS after a malformed one must not be applied"
        );
        assert_eq!(s.qpack_encoder.table().max_capacity(), 0);
        assert_eq!(limits(&s.flow[&sid]), (None, None, None));
        assert!(s.control_rx.is_empty());
        assert_control_close(&mut server, 0x106);
    }
}

#[test]
fn closing_connection_ignores_its_first_settings_frame() {
    let (mut server, h, sid) = server_with_flow_session(2);
    server.close_conn_protocol_error(h, 0x107, b"earlier frame too large");
    let s = server.sessions.get_mut(&h).unwrap();
    s.control_rx = settings_with_credit().into();
    server.parse_control(h);
    let s = &server.sessions[&h];
    assert!(s.peer_settings.is_none());
    assert_eq!(limits(&s.flow[&sid]), (None, None, None));
    assert!(s.control_rx.is_empty());
    assert_control_close(&mut server, 0x107);
}

#[test]
fn duplicate_settings_reaches_only_the_offending_peer() {
    let (mut server, mut client, cid) = establish_pair(2);
    let offending = only_conn(&server);
    let ch = client.id_to_handle[&cid];
    let ctrl = client.sessions[&ch].control_send_stream.unwrap();
    let other_addr = "127.0.0.1:5566".parse().unwrap();
    let (_other, _, sid) = establish_client_at(&mut server, other_addr, SADDR.parse().unwrap());
    let other_id = *server
        .id_to_handle
        .keys()
        .find(|&&id| id != offending)
        .unwrap();
    drain(&mut client);
    drain(&mut server);
    client.write_protocol(ch, ctrl, &[0x04, 0x00], false);
    pump(&mut client, &mut server, 40);
    let closes = |ep: &mut WtEndpoint| {
        drain(ep)
            .into_iter()
            .filter_map(|event| match event {
                WtEvent::ConnectionClosed { conn, code, .. } => Some((conn, code)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(closes(&mut server), vec![(offending, 0x105)]);
    assert_eq!(closes(&mut client), vec![(cid, 0x105)]);
    assert!(server.open_stream(other_id, sid, StreamKind::Bidi) > 0);
}

#[test]
fn a_flow_record_lives_exactly_as_long_as_its_session() {
    let (mut server, mut client, cid) = establish_pair(2);
    let sconn = only_conn(&server);
    let (second, _) = open_session(&mut client, &mut server, cid);
    pump(&mut client, &mut server, 40);
    assert_eq!(flow_records(&client), 2);
    assert_eq!(flow_records(&server), 2);

    // Local close removes the record before the close capsule is written.
    assert!(client.close_wt_session(cid, second, 0, b""));
    assert_eq!(flow_records(&client), 1);
    // The peer's close removes it on the other side.
    pump(&mut client, &mut server, 40);
    assert_eq!(flow_records(&server), 1);

    // Aborting removes it and ends the session with the given code.
    let primary = primary_id(&server);
    drain(&mut server);
    let h = server.id_to_handle[&sconn];
    let sid = server.sessions[&h].primary.stream().unwrap();
    server.abort_wt_session(
        h,
        sid,
        crate::wt_error::WT_FLOW_CONTROL_ERROR,
        "E_PROTOCOL: x",
    );
    assert_eq!(flow_records(&server), 0);
    let sev = drain(&mut server);
    assert!(
        sev.iter().any(|ev| matches!(
            ev,
            WtEvent::SessionClosed { session_id, code, .. }
                if *session_id == primary && *code == crate::wt_error::WT_FLOW_CONTROL_ERROR
        )),
        "{sev:?}"
    );
    pump(&mut client, &mut server, 40);
    assert_eq!(flow_records(&client), 0);
}

#[test]
fn an_ordinary_peer_leaves_every_dimension_unlimited() {
    let (server, _client, _cid) = establish_pair(2);
    let flow = server
        .sessions
        .values()
        .next()
        .unwrap()
        .flow
        .values()
        .next()
        .unwrap();
    assert_eq!(
        (
            flow.streams_bidi_limit(),
            flow.streams_uni_limit(),
            flow.data_limit()
        ),
        (None, None, None)
    );
}

#[test]
fn a_true_multi_session_peer_starts_the_session_at_its_initial_limits() {
    let (server, _client, _cid) = establish_pair_with(2, |_, client| {
        // One session locally: the client grants nothing that would raise
        // the limits under test.
        client.set_wt_max_sessions(1);
        client.set_test_extra_settings(multi_session_settings());
    });
    let flow = server
        .sessions
        .values()
        .next()
        .unwrap()
        .flow
        .values()
        .next()
        .unwrap();
    assert_eq!(
        (
            flow.streams_bidi_limit(),
            flow.streams_uni_limit(),
            flow.data_limit()
        ),
        (Some(2), Some(3), Some(1000))
    );
}

#[test]
fn the_draft_07_codepoint_alone_never_counts_as_multi_session() {
    // An older build of this engine sends 0xc671706a = 2 and never grants.
    let (server, _client, _cid) = establish_pair_with(2, |_, client| {
        client.set_test_extra_settings(vec![
            (h3::setting::WT_INITIAL_MAX_STREAMS_UNI, 3),
            (h3::setting::WT_INITIAL_MAX_DATA, 1000),
        ]);
    });
    let flow = server
        .sessions
        .values()
        .next()
        .unwrap()
        .flow
        .values()
        .next()
        .unwrap();
    assert_eq!(flow.streams_uni_limit(), None);
    assert_eq!(flow.data_limit(), None);
}

#[test]
fn a_single_session_local_endpoint_never_limits_itself_by_settings() {
    let (server, _client, _cid) = establish_pair_with(1, |server, client| {
        server.set_test_extra_settings(Vec::new());
        client.set_test_extra_settings(multi_session_settings());
    });
    let flow = server
        .sessions
        .values()
        .next()
        .unwrap()
        .flow
        .values()
        .next()
        .unwrap();
    assert_eq!(flow.data_limit(), None);
}

const CAP_MAX_STREAM_DATA: u64 = 0x190B_4D3E;

const CAP_DATA_BLOCKED: u64 = 0x190B_4D41;

const CAP_STREAMS_BLOCKED_BIDI: u64 = 0x190B_4D43;

const CAP_STREAMS_BLOCKED_UNI: u64 = 0x190B_4D44;

const WRITE_BLOCKED: &str = "E_BACKPRESSURE_TIMEOUT: stream write blocked";

/// Server (the side under test) with two sessions allowed; the client
/// allows one, so it grants nothing and the server's first limit for a
/// dimension is the first capsule the test sends.
fn ungranted_pair() -> (WtEndpoint, WtEndpoint, u32, u32) {
    let (server, client, cid) = establish_pair_with(2, |_, client| {
        client.set_wt_max_sessions(1);
    });
    let sconn = only_conn(&server);
    (server, client, cid, sconn)
}

fn peer_capsule(
    client: &mut WtEndpoint,
    server: &mut WtEndpoint,
    cid: u32,
    session: u64,
    kind: u64,
    value: u64,
) {
    assert!(client.send_test_session_capsule(cid, session, kind, value));
    pump(client, server, 40);
}

#[test]
fn a_stream_limit_stops_opens_of_that_kind_only_and_a_larger_one_resumes_them() {
    let (mut server, mut client, cid, sconn) = ungranted_pair();
    let sid = primary_id(&server);
    for _ in 0..2 {
        assert!(server.open_stream(sconn, sid, StreamKind::Uni) > 0);
    }
    peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAMS_UNI, 4);
    for _ in 0..2 {
        assert!(server.open_stream(sconn, sid, StreamKind::Uni) > 0);
    }

    let governor = server.governor.snapshot(sconn, None);
    let next = server.next_stream;
    let indexed = server.stream_index.len();
    let reservations = server.stream_reservations.len();
    assert_eq!(server.open_stream(sconn, sid, StreamKind::Uni), -1);
    assert_eq!(server.take_last_error().as_deref(), Some(LIMIT_ERROR));
    assert_eq!(server.governor.snapshot(sconn, None), governor);
    assert_eq!(server.next_stream, next);
    assert_eq!(server.stream_index.len(), indexed);
    assert_eq!(server.stream_reservations.len(), reservations);
    assert_eq!(flow_of(&server, sid).uni_opened(), 4);

    // Bidi has no limit yet (the Safari 26 case) and still opens and writes.
    let bidi = server.open_stream(sconn, sid, StreamKind::Bidi);
    assert!(bidi > 0);
    assert_eq!(server.stream_write(bidi as u32, b"still fine"), 10);

    peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAMS_UNI, 6);
    assert!(server.open_stream(sconn, sid, StreamKind::Uni) > 0);
    assert!(server.open_stream(sconn, sid, StreamKind::Uni) > 0);
    assert_eq!(server.open_stream(sconn, sid, StreamKind::Uni), -1);
    assert_eq!(server.take_last_error().as_deref(), Some(LIMIT_ERROR));
}

#[test]
fn a_bidi_limit_leaves_uni_opens_alone() {
    let (mut server, mut client, cid, sconn) = ungranted_pair();
    let sid = primary_id(&server);
    peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAMS_BIDI, 1);
    assert!(server.open_stream(sconn, sid, StreamKind::Bidi) > 0);
    assert_eq!(server.open_stream(sconn, sid, StreamKind::Bidi), -1);
    for _ in 0..5 {
        assert!(server.open_stream(sconn, sid, StreamKind::Uni) > 0);
    }
}

#[test]
fn the_data_limit_clamps_writes_across_streams_and_never_blocks_a_stream_header() {
    let (mut server, mut client, cid, sconn) = ungranted_pair();
    let sid = primary_id(&server);
    peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_DATA, 10);
    let a = server.open_stream(sconn, sid, StreamKind::Uni) as u32;
    assert_eq!(server.stream_write(a, &[1u8; 8]), 8);
    assert_eq!(
        server.stream_write(a, &[1u8; 8]),
        2,
        "exactly the credit left"
    );
    assert_eq!(server.stream_write(a, b"x"), 0);
    assert_eq!(server.take_last_error().as_deref(), Some(WRITE_BLOCKED));
    assert_eq!(flow_of(&server, sid).written(), 10);

    // A new stream's header goes out at zero credit and is not counted.
    let b = server.open_stream(sconn, sid, StreamKind::Uni);
    assert!(b > 0, "exhausted data credit must allow a uni header");
    let b = b as u32;
    assert_eq!(server.stream_write(b, b"x"), 0);
    assert_eq!(server.stream_write(b, b""), 0);
    assert_eq!(flow_of(&server, sid).written(), 10);

    peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_DATA, 25);
    assert_eq!(
        server.stream_write(b, &[2u8; 100]),
        15,
        "credit is per session"
    );
    assert_eq!(server.stream_write(a, b"x"), 0);
    assert_eq!(flow_of(&server, sid).written(), 25);
}

#[test]
fn a_zero_data_limit_still_lets_streams_open() {
    let (mut server, mut client, cid, sconn) = ungranted_pair();
    let sid = primary_id(&server);
    peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_DATA, 0);
    let a = server.open_stream(sconn, sid, StreamKind::Bidi);
    assert!(a > 0, "zero data credit must allow a bidi header");
    let a = a as u32;
    assert_eq!(server.stream_write(a, b"x"), 0);
    peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_DATA, 5);
    assert_eq!(server.stream_write(a, b"abcdefgh"), 5);
}

fn raw_capsule_frame(kind: u64, value: &[u8]) -> Vec<u8> {
    let mut capsule = Vec::new();
    crate::varint::encode(kind, &mut capsule);
    crate::varint::encode(value.len() as u64, &mut capsule);
    capsule.extend_from_slice(value);
    crate::capsule::into_data_frame(&capsule)
}

enum Bad {
    Capsule(u64, u64),
    Raw(Vec<u8>),
}

fn violation_ends_only_that_session(first: Option<(u64, u64)>, bad: Bad) {
    let (mut server, mut client, cid, sconn) = ungranted_pair();
    let primary = primary_id(&server);
    let (second, _) = open_session(&mut client, &mut server, cid);
    drain(&mut server);
    drain(&mut client);
    if let Some((kind, value)) = first {
        peer_capsule(&mut client, &mut server, cid, primary, kind, value);
    }
    match bad {
        Bad::Capsule(kind, value) => {
            peer_capsule(&mut client, &mut server, cid, primary, kind, value)
        }
        Bad::Raw(frame) => {
            let ch = client.id_to_handle[&cid];
            let connect = client.sessions[&ch].primary.stream().unwrap();
            client.write_protocol(ch, connect, &frame, false);
            pump(&mut client, &mut server, 40);
        }
    }
    pump(&mut client, &mut server, 40);

    let sev = drain(&mut server);
    let closed: Vec<_> = sev
        .iter()
        .filter_map(|ev| match ev {
            WtEvent::SessionClosed {
                session_id, code, ..
            } => Some((*session_id, *code)),
            _ => None,
        })
        .collect();
    assert_eq!(
        closed,
        vec![(primary, crate::wt_error::WT_FLOW_CONTROL_ERROR)],
        "{sev:?}"
    );
    assert!(
        !sev.iter()
            .any(|ev| matches!(ev, WtEvent::ConnectionClosed { .. }))
    );
    assert!(
        server
            .take_last_error()
            .is_some_and(|e| e.starts_with("E_PROTOCOL: WebTransport flow control violated"))
    );
    assert_eq!(flow_records(&server), 1);
    assert!(
        server.open_stream(sconn, second, StreamKind::Bidi) > 0,
        "the other session lives"
    );

    let cev = drain(&mut client);
    assert!(
        cev.iter().any(|ev| matches!(
            ev,
            WtEvent::SessionClosed { session_id, .. } if *session_id == primary
        )),
        "the peer sees its session end: {cev:?}"
    );
    assert!(
        !cev.iter()
            .any(|ev| matches!(ev, WtEvent::ConnectionClosed { .. }))
    );
}

#[test]
fn a_decreasing_stream_limit_ends_the_session_with_a_flow_control_error() {
    violation_ends_only_that_session(
        Some((CAP_MAX_STREAMS_BIDI, 10)),
        Bad::Capsule(CAP_MAX_STREAMS_BIDI, 9),
    );
    violation_ends_only_that_session(
        Some((CAP_MAX_STREAMS_UNI, 10)),
        Bad::Capsule(CAP_MAX_STREAMS_UNI, 9),
    );
}

#[test]
fn a_decreasing_data_limit_ends_the_session_with_a_flow_control_error() {
    violation_ends_only_that_session(Some((CAP_MAX_DATA, 100)), Bad::Capsule(CAP_MAX_DATA, 99));
}

#[test]
fn a_stream_limit_above_2_pow_60_ends_the_session() {
    violation_ends_only_that_session(None, Bad::Capsule(CAP_MAX_STREAMS_UNI, (1 << 60) + 1));
}

#[test]
fn a_malformed_flow_capsule_ends_the_session_with_a_flow_control_error() {
    violation_ends_only_that_session(None, Bad::Raw(raw_capsule_frame(CAP_MAX_DATA, &[0, 0])));
}

#[test]
fn an_equal_limit_and_blocked_capsules_change_nothing() {
    let (mut server, mut client, cid, sconn) = ungranted_pair();
    let sid = primary_id(&server);
    drain(&mut server);
    peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAMS_UNI, 5);
    peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAMS_UNI, 5);
    for (kind, value) in [
        (CAP_DATA_BLOCKED, 3),
        (CAP_STREAMS_BLOCKED_BIDI, 0),
        (CAP_STREAMS_BLOCKED_UNI, 9),
    ] {
        peer_capsule(&mut client, &mut server, cid, sid, kind, value);
    }
    let flow = flow_of(&server, sid);
    assert_eq!(
        (
            flow.streams_bidi_limit(),
            flow.streams_uni_limit(),
            flow.data_limit()
        ),
        (None, Some(5), None)
    );
    assert!(drain(&mut server).is_empty());
    assert!(server.open_stream(sconn, sid, StreamKind::Bidi) > 0);
}

#[test]
fn a_true_multi_session_peer_starts_us_at_its_initial_limits() {
    let (mut server, _client, _cid) = establish_pair_with(2, |_, client| {
        client.set_wt_max_sessions(1);
        client.set_test_extra_settings(multi_session_settings());
    });
    let sconn = only_conn(&server);
    let sid = primary_id(&server);
    for _ in 0..3 {
        assert!(server.open_stream(sconn, sid, StreamKind::Uni) > 0);
    }
    assert_eq!(server.open_stream(sconn, sid, StreamKind::Uni), -1);
    let bidi = server.open_stream(sconn, sid, StreamKind::Bidi);
    assert!(bidi > 0);
    assert!(server.open_stream(sconn, sid, StreamKind::Bidi) > 0);
    assert_eq!(server.open_stream(sconn, sid, StreamKind::Bidi), -1);
    assert_eq!(server.stream_write(bidi as u32, &[0u8; 1500]), 1000);
    assert_eq!(server.stream_write(bidi as u32, b"x"), 0);
}

#[test]
fn a_peer_with_only_the_draft_07_codepoint_does_not_limit_us() {
    let (mut server, _client, _cid) = establish_pair_with(2, |_, client| {
        client.set_wt_max_sessions(1);
        client.set_test_extra_settings(vec![
            (h3::setting::WT_INITIAL_MAX_STREAMS_UNI, 1),
            (h3::setting::WT_INITIAL_MAX_DATA, 10),
        ]);
    });
    let sconn = only_conn(&server);
    let sid = primary_id(&server);
    let a = server.open_stream(sconn, sid, StreamKind::Uni) as u32;
    assert!(server.open_stream(sconn, sid, StreamKind::Uni) > 0);
    assert_eq!(server.stream_write(a, &[0u8; 100]), 100);
}

#[test]
fn a_per_stream_capsule_is_ignored_for_an_ordinary_peer() {
    let (mut server, mut client, cid, sconn) = ungranted_pair();
    let sid = primary_id(&server);
    drain(&mut server);
    peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAM_DATA, 5);
    assert!(drain(&mut server).is_empty());
    assert!(server.open_stream(sconn, sid, StreamKind::Bidi) > 0);
}

#[test]
fn a_per_stream_capsule_ends_the_session_for_a_true_multi_session_peer() {
    let (mut server, mut client, cid) = establish_pair_with(2, |_, client| {
        client.set_wt_max_sessions(1);
        client.set_test_extra_settings(multi_session_settings());
    });
    let sid = primary_id(&server);
    drain(&mut server);
    peer_capsule(&mut client, &mut server, cid, sid, CAP_MAX_STREAM_DATA, 5);
    let sev = drain(&mut server);
    assert!(
        sev.iter().any(|ev| matches!(
            ev,
            WtEvent::SessionClosed { code, .. } if *code == crate::wt_error::WT_FLOW_CONTROL_ERROR
        )),
        "{sev:?}"
    );
    assert!(
        server
            .take_last_error()
            .is_some_and(|e| e.contains("per-stream flow-control capsule"))
    );
}

fn server_with_flow_session(local_max_sessions: u64) -> (WtEndpoint, ConnectionHandle, StreamId) {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    server.set_wt_max_sessions(local_max_sessions);
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 1);
    server.id_to_handle.insert(1, h);
    let sid = StreamId::new(Side::Client, Dir::Bi, 0);
    let mut sess = Session::default();
    sess.flow
        .insert(sid, crate::flow_control::SendFlow::new(None));
    server.sessions.insert(h, sess);
    (server, h, sid)
}

fn settings_frames(extra: &[(u64, u64)]) -> Vec<u8> {
    let preamble =
        h3::encode_control_preamble_with_extra(2, &h3::QpackLocalSettings::disabled(), extra);
    let (_stype, n) = crate::varint::decode(&preamble).unwrap();
    preamble[n..].to_vec()
}

#[test]
fn late_settings_hand_their_initial_limits_to_existing_sessions() {
    let (mut server, h, sid) = server_with_flow_session(2);
    server.sessions.get_mut(&h).unwrap().control_rx =
        settings_frames(&multi_session_settings()).into();
    server.parse_control(h);
    let flow = &server.sessions[&h].flow[&sid];
    assert_eq!(
        (
            flow.streams_bidi_limit(),
            flow.streams_uni_limit(),
            flow.data_limit()
        ),
        (Some(2), Some(3), Some(1000))
    );
}

#[test]
fn late_settings_without_the_draft_13_codepoint_or_locally_single_session_change_nothing() {
    let (mut server, h, sid) = server_with_flow_session(2);
    let mut d07_only = multi_session_settings();
    d07_only.remove(0);
    server.sessions.get_mut(&h).unwrap().control_rx = settings_frames(&d07_only).into();
    server.parse_control(h);
    assert_eq!(server.sessions[&h].flow[&sid].data_limit(), None);

    let (mut server, h, sid) = server_with_flow_session(1);
    server.sessions.get_mut(&h).unwrap().control_rx =
        settings_frames(&multi_session_settings()).into();
    server.parse_control(h);
    assert_eq!(server.sessions[&h].flow[&sid].data_limit(), None);
}

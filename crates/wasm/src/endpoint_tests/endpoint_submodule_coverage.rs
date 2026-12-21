use super::*;

fn establish_loopback_pair() -> (WtEndpoint, WtEndpoint, u32, u32) {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let cid = client.connect("localhost") as u32;
    let mut t = Instant::now();
    let mut tx = Vec::new();
    for _ in 0..32 {
        t += std::time::Duration::from_millis(5);
        tx.clear();
        client.poll_transmits(t, &mut tx);
        for (pkt, _) in &tx {
            server.recv(t, caddr, pkt);
        }
        tx.clear();
        server.poll_transmits(t, &mut tx);
        for (pkt, _) in &tx {
            client.recv(t, saddr, pkt);
        }
    }
    let sid = *server.id_to_handle.keys().next().expect("server conn");
    while client.poll_event().is_some() {}
    while server.poll_event().is_some() {}
    (client, server, cid, sid)
}

// On Connected each side opens exactly three unidirectional streams, in order:
// control (carrying SETTINGS), QPACK encoder, QPACK decoder; and records each.
#[test]
fn connected_opens_control_then_qpack_encoder_then_decoder_streams() {
    use quinn_proto::{Dir, Side};
    let (client, server, cid, sid) = establish_loopback_pair();
    for (ep, id, side) in [(&client, cid, Side::Client), (&server, sid, Side::Server)] {
        let h = ep.id_to_handle[&id];
        let s = &ep.sessions[&h];
        assert_eq!(
            [
                s.control_send_stream,
                s.qpack_encoder_send,
                s.qpack_decoder_send
            ],
            [0, 1, 2].map(|n| Some(StreamId::new(side, Dir::Uni, n))),
            "{side:?}"
        );
    }
}

#[test]
fn conn_handshake_confirmed_is_false_while_handshaking_and_true_once_established() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let cid = client.connect("localhost") as u32;
    assert!(!client.conn_handshake_confirmed(cid));

    let (client, server, cid, sid) = establish_loopback_pair();
    assert!(client.conn_handshake_confirmed(cid));
    assert!(server.conn_handshake_confirmed(sid));
    assert!(client.conn_handshake_confirmed(999_999));
}

#[test]
fn conn_accepted_0rtt_reports_false_without_0rtt_and_update_tls_combines_sni_and_upsert() {
    let (client, _server, cid, _sid) = establish_loopback_pair();
    assert!(!client.conn_accepted_0rtt(cid));
    assert!(!client.conn_accepted_0rtt(999_999));

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, _) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("server");
    let generated = crate::cert::generate("combo.example", 14, now_unix).expect("cert");
    let payload = serde_json::json!({
        "sni": [{
            "serverName": "base.example",
            "certPem": generated.cert_pem,
            "keyPem": generated.key_pem,
        }],
        "sniUpsert": [{
            "serverName": "extra.example",
            "certPem": generated.cert_pem,
            "keyPem": generated.key_pem,
        }]
    })
    .to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("json");
    assert_eq!(res["ok"], true);
    let remove = serde_json::json!({"sniRemove":["base.example","extra.example"]});
    let removed: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&remove.to_string())).unwrap();
    assert_eq!(removed["sniRemoved"], 2);
}

#[test]
fn protocol_write_backlog_overflow_and_queued_finish_are_enforced() {
    let (mut client, mut server, cid, server_id) = establish_loopback_pair();
    let h = *client.id_to_handle.get(&cid).expect("handle");
    let sid = client
        .sessions
        .get(&h)
        .and_then(|s| s.primary.stream())
        .expect("connect sid");

    // Split a close capsule across both queued paths. The peer must receive
    // both the original prefix and the appended bytes before FIN.
    let frame = crate::capsule::close_data_frame(77, b"ordered");
    let last = frame.len() - 1;
    client.sessions.get_mut(&h).unwrap().pending_out.insert(
        sid,
        PendingOut {
            buf: frame[..3].to_vec(),
            fin: false,
        },
    );
    client.write_protocol(h, sid, &frame[3..last], false);
    // The loopback sender has credit, so write_protocol flushes immediately.
    assert!(!client.sessions[&h].pending_out.contains_key(&sid));
    client.sessions.get_mut(&h).unwrap().pending_out.insert(
        sid,
        PendingOut {
            buf: frame[last..].to_vec(),
            fin: false,
        },
    );
    client.finish_protocol(h, sid);
    assert!(!client.sessions[&h].pending_out.contains_key(&sid));
    assert!(matches!(
        client
            .conns
            .get_mut(&h)
            .unwrap()
            .send_stream(sid)
            .write(&[6]),
        Err(quinn_proto::WriteError::ClosedStream)
    ));

    let mut closes = Vec::new();
    for _ in 0..32 {
        relay_client_to_server(&mut client, &mut server);
        relay_server_to_client(&mut server, &mut client);
        while let Some(event) = server.poll_event() {
            if let WtEvent::SessionClosed {
                conn, code, reason, ..
            } = event
            {
                closes.push((conn, code, reason));
            }
        }
        if !closes.is_empty() {
            break;
        }
    }
    assert_eq!(closes, [(server_id, 77, "ordered".to_string())]);

    assert_eq!(MAX_PENDING_PROTOCOL_BYTES, 65_536);
    // Now force pending_out past MAX_PENDING_PROTOCOL_BYTES so overflow closes locally.
    client.sessions.get_mut(&h).unwrap().pending_out.insert(
        sid,
        PendingOut {
            buf: vec![0u8; MAX_PENDING_PROTOCOL_BYTES],
            fin: false,
        },
    );
    client.write_protocol(h, sid, &[0], false);
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_LIMIT_EXCEEDED: protocol write backlog")
    );
    assert!(client.locally_closed.contains(&h));
}

#[test]
fn primary_connect_ended_before_establish_fails_connection_and_stale_waiter_is_skipped() {
    let (mut client, _server, cid, _sid) = establish_loopback_pair();
    let h = *client.id_to_handle.get(&cid).expect("handle");
    let sid = client
        .sessions
        .get(&h)
        .and_then(|s| s.primary.stream())
        .expect("connect sid");

    // Exercise required_event_slots_for_read on missing stream and missing handle.
    assert_eq!(
        client.required_event_slots_for_read(h, StreamId::from(VarInt::from_u32(999))),
        0
    );
    // Exercise stale waiter skipped during resume_waiting_after_capacity_change.
    client.capacity_waiters.enqueue(999_999);
    assert_eq!(client.capacity_waiters.len(), 1);
    client.resume_waiting_after_capacity_change();
    assert_eq!(client.capacity_waiters.len(), 0);

    // Simulate primary CONNECT ending before session establishment.
    set_established(&mut client.sessions.get_mut(&h).unwrap().primary, false);
    client.on_connect_stream_ended(h, sid, true);
    let closed = std::iter::from_fn(|| client.poll_event()).any(|e| {
        matches!(
            e,
            WtEvent::ConnectionClosed { detail, .. }
                if detail.contains("CONNECT ended before a response")
        )
    });
    assert!(closed);
}

#[test]
fn pending_client_connect_skips_non_headers_handles_interim_and_rejects_bad_status() {
    let (mut client, _server, cid, _sid) = establish_loopback_pair();
    let h = *client.id_to_handle.get(&cid).expect("handle");
    let stream_id = StreamId::from(VarInt::from_u32(12));

    // Build a GREASE frame, followed by 103 interim, followed by a missing-status HEADERS frame.
    let mut rx = Vec::new();
    // DATA frame: type 0x00, len 2, payload "hi"
    rx.extend_from_slice(&[0x21, 0x02, b'h', b'i']);
    // 103 interim HEADERS frame
    rx.extend_from_slice(&h3::encode_status_response("103"));

    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(
            stream_id,
            PendingClientConnect {
                rx: rx.into(),
                deadline: None,
            },
        );
    client.parse_pending_client_connect(h, stream_id);
    assert!(
        client.sessions[&h].pending_client_connects[&stream_id]
            .rx
            .is_empty()
    );
    assert!(client.poll_event().is_none());
    // Only the final field section is missing :status.
    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .get_mut(&stream_id)
        .unwrap()
        .rx
        .extend_from_slice(&[h3::frame::HEADERS as u8, 0x02, 0x00, 0x00]);
    client.parse_pending_client_connect(h, stream_id);
    assert!(
        !client.sessions[&h]
            .pending_client_connects
            .contains_key(&stream_id)
    );
    let closed = std::iter::from_fn(|| client.poll_event()).any(|e| {
        matches!(
            e,
            WtEvent::SessionClosed { conn, session_id, detail, .. }
                if conn == cid && session_id == u64::from(stream_id) && detail.contains("no valid status")
        )
    });
    assert!(closed);
}

#[test]
fn connect_parsers_events_and_capsules_enforce_idempotency_and_edge_guards() {
    let (mut client, mut server, cid, sid) = establish_loopback_pair();
    let ch = *client.id_to_handle.get(&cid).expect("client handle");
    let sh = *server.id_to_handle.get(&sid).expect("server handle");
    let c_connect = client
        .sessions
        .get(&ch)
        .and_then(|s| s.primary.stream())
        .expect("c connect");
    let s_connect = server
        .sessions
        .get(&sh)
        .and_then(|s| s.primary.stream())
        .expect("s connect");

    while client.poll_event().is_some() {}
    while server.poll_event().is_some() {}
    client
        .sessions
        .get_mut(&ch)
        .unwrap()
        .connect_rx
        .extend_from_slice(&h3::frame_wrap(0x21, b"extension"));
    client.parse_client_connect(ch);
    let s = &client.sessions[&ch];
    assert!(s.primary.established() && !s.primary.is_closed());
    assert_eq!(s.primary.stream(), Some(c_connect));
    assert!(s.connect_rx.is_empty());
    assert!(client.poll_event().is_none());
    {
        let s = client.sessions.get_mut(&ch).unwrap();
        set_closed(&mut s.primary, true);
        s.capsules.remove(&c_connect);
        s.connect_rx.extend_from_slice(&[0x00, 0x01, 0x00]);
    }
    client.parse_client_connect(ch);

    assert!(client.sessions[&ch].primary.is_closed());
    assert!(client.sessions[&ch].connect_rx.is_empty());
    assert!(!client.sessions[&ch].capsules.contains_key(&c_connect));
    assert!(client.poll_event().is_none());

    // connect_server: non-DATA frame on established CONNECT stream is ignored without capsule feed.
    {
        let s = server.sessions.get_mut(&sh).unwrap();
        s.capsules.remove(&s_connect);
        {
            let st = s.in_streams.get_mut(&s_connect).expect("live CONNECT");
            st.buf.extend_from_slice(&[0x21, 0x01, 0x00]); // reserved/GREASE frame
        }
    }
    server.parse_server_connect(sh, s_connect);

    let session = &server.sessions[&sh];
    assert!(session.in_streams[&s_connect].buf.is_empty());
    assert!(!session.capsules.contains_key(&s_connect));
    assert!(session.primary.established() && !session.primary.is_closed());
    assert!(server.poll_event().is_none());

    // events: poll_transmits drops stale nst_flush_remaining entry for missing connection,
    // and next_timeout_ms handles pending_client_connects with deadline = None.
    let fake_h = ConnectionHandle(999_999);
    client.enable_0rtt = true;
    client.nst_flush_remaining.insert(fake_h, 2);
    let mut tx = Vec::new();
    client.poll_transmits(Instant::now(), &mut tx);
    assert!(!client.nst_flush_remaining.contains_key(&fake_h));
    client
        .sessions
        .get_mut(&ch)
        .unwrap()
        .pending_client_connects
        .insert(
            StreamId::from(VarInt::from_u32(20)),
            PendingClientConnect {
                rx: Vec::new().into(),
                deadline: None,
            },
        );
    // Remove unrelated transport timers from the comparison.
    let conns = std::mem::take(&mut client.conns);
    assert_eq!(client.next_timeout_ms(), -1.0);
    client
        .sessions
        .get_mut(&ch)
        .unwrap()
        .pending_client_connects
        .values_mut()
        .next()
        .unwrap()
        .deadline = Some(Instant::now());
    assert_eq!(client.next_timeout_ms(), 0.0);
    client.conns = conns;
    assert!(client.poll_event().is_none());

    // connect_client + connect_pending + connect_server: unknown ConnectionHandle is a safe no-op.
    client.parse_client_connect(fake_h);
    client.parse_pending_client_connect(fake_h, StreamId::from(VarInt::from_u32(20)));
    server.parse_server_connect(fake_h, s_connect);
    server.feed_session_capsules(fake_h, s_connect, &[]);
    server.end_wt_session(fake_h, s_connect, 0, String::new(), String::new());

    for endpoint in [&mut client, &mut server] {
        assert!(!endpoint.sessions.contains_key(&fake_h));
        assert!(!endpoint.locally_closed.contains(&fake_h));
        assert!(endpoint.poll_event().is_none());
    }
    assert_eq!(client.sessions[&ch].pending_client_connects.len(), 1);

    // session_capsules: PerStreamFlow ignored when wt_max_sessions == 1,
    // ending a pending session latches closure without publishing a close event, and
    // fail_session_before_establish is idempotent if locally_closed already contains h.
    server.wt_max_sessions = 1;
    let per_stream_capsule =
        crate::capsule::varint_capsule_data_frame(crate::capsule::CAPSULE_WT_MAX_STREAM_DATA, 1);
    // Strip DATA frame header (type + len varints) to pass capsule payload directly.
    server.feed_session_capsules(sh, s_connect, &per_stream_capsule[2..]);
    assert!(
        server.sessions[&sh].primary.established() && !server.sessions[&sh].primary.is_closed()
    );
    assert!(server.poll_event().is_none());

    set_established(&mut client.sessions.get_mut(&ch).unwrap().primary, false);
    set_closed(&mut client.sessions.get_mut(&ch).unwrap().primary, false);
    client.end_wt_session(ch, c_connect, 0, String::new(), String::new());

    assert!(client.sessions[&ch].primary.is_closed());
    assert!(client.poll_event().is_none());
    client.locally_closed.insert(ch);
    set_closed(&mut client.sessions.get_mut(&ch).unwrap().primary, false);
    client.fail_session_before_establish(ch, "duplicate".into());
    assert!(client.sessions[&ch].primary.is_closed());
    assert!(client.poll_event().is_none());
}

fn assert_unexpected_frame(ep: &mut WtEndpoint, id: u32) {
    let events = super::stream_release::drain(ep);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, WtEvent::SessionEstablished { .. })),
        "unexpected frame established a session: {events:?}"
    );
    let closes: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            WtEvent::ConnectionClosed { conn, code, .. } => Some((*conn, *code)),
            _ => None,
        })
        .collect();
    assert_eq!(
        closes,
        [(id, 0x105)],
        "expected one H3_FRAME_UNEXPECTED connection close: {events:?}"
    );
}

#[test]
fn connect_response_frame_order_before_and_after_success() {
    // Primary response parser in isolation, including an interim response
    // and a legal unknown extension. A later 200 cannot cure a bad sequence.
    for prefix in [
        vec![],
        h3::encode_status_response("103"),
        h3::frame_wrap(0x21, b"ext"),
    ] {
        let (mut client, h, id) = client_with_established_peer(2);
        let s = client.sessions.get_mut(&h).unwrap();
        s.primary = Primary::pending_opened(s.primary.stream().unwrap());
        s.connect_rx = [prefix, vec![0, 0], h3::encode_status_response("200")]
            .concat()
            .into();
        client.parse_client_connect(h);
        assert_unexpected_frame(&mut client, id);
    }
    for status in ["200", "400"] {
        let (mut client, h, id) = client_with_established_peer(2);
        client.sessions.get_mut(&h).unwrap().connect_rx = h3::encode_status_response(status).into();
        client.parse_client_connect(h);
        assert_unexpected_frame(&mut client, id);
    }
    // Known frames are prohibited without waiting for a length or payload.
    // 0x41 (WT_STREAM) has no length, and only starts a new bidi stream.
    for ty in [1, 2, 3, 4, 5, 6, 7, 8, 9, 13, 0x41] {
        let mut bytes = Vec::new();
        crate::varint::encode(ty, &mut bytes);
        for n in 0..bytes.len() {
            assert!(matches!(
                decode_connect_header(&bytes[..n], ConnectPhase::Tunnel),
                FrameHdr::Incomplete
            ));
        }
        assert!(
            matches!(
                decode_connect_header(&bytes, ConnectPhase::Tunnel),
                FrameHdr::Unexpected
            ),
            "prohibited tunnel type {ty}"
        );
    }
}

#[test]
fn request_data_before_headers_fails_on_wire_even_after_grease() {
    use super::stream_release::{conn, drain, pump};
    for prefix in [vec![], h3::frame_wrap(0x21, b"extension")] {
        let (mut server, mut client, cid) = establish_pair(2);
        let server_id = conn(&server);
        drain(&mut client);
        drain(&mut server);
        let ch = client.id_to_handle[&cid];
        let request = client
            .conns
            .get_mut(&ch)
            .unwrap()
            .streams()
            .open(quinn_proto::Dir::Bi)
            .unwrap();
        let data = [
            prefix,
            vec![0, 1, 42],
            h3::encode_connect_request("localhost", "/"),
        ]
        .concat();
        client.write_protocol(ch, request, &data, false);
        pump(&mut client, &mut server, 40);
        assert_unexpected_frame(&mut server, server_id);
        assert_unexpected_frame(&mut client, cid);
    }
}

#[test]
fn secondary_response_data_before_final_headers_closes_both_endpoints() {
    use super::stream_release::{conn, drain, pump};
    for interim in [false, true] {
        let (mut server, mut client, cid) = establish_pair(2);
        let server_id = conn(&server);
        let ch = client.id_to_handle[&cid];
        let sh = server.id_to_handle[&server_id];
        drain(&mut client);
        drain(&mut server);
        let request = client
            .conns
            .get_mut(&ch)
            .unwrap()
            .streams()
            .open(quinn_proto::Dir::Bi)
            .unwrap();
        client
            .sessions
            .get_mut(&ch)
            .unwrap()
            .pending_client_connects
            .insert(
                request,
                PendingClientConnect {
                    rx: Vec::new().into(),
                    deadline: None,
                },
            );
        // Only the type, so the real peer cannot automatically answer 200.
        client.write_protocol(ch, request, &[1], false);
        pump(&mut client, &mut server, 40);
        assert!(server.sessions[&sh].in_streams.contains_key(&request));
        let mut response = h3::frame_wrap(0x21, b"extension");
        if interim {
            response.extend(h3::encode_status_response("103"));
        }
        response.extend([0, 0]);
        response.extend(h3::encode_status_response("200"));
        server.write_protocol(sh, request, &response, false);
        pump(&mut client, &mut server, 40);
        assert_unexpected_frame(&mut client, cid);
        assert_unexpected_frame(&mut server, server_id);
    }
}

#[test]
fn established_connect_rejects_headers_on_wire_in_both_directions() {
    use super::stream_release::{conn, drain, pump};
    for sessions in [1, 2] {
        for from_server in [false, true] {
            let (mut server, mut client, cid) = establish_pair(sessions);
            let server_id = conn(&server);
            let ch = client.id_to_handle[&cid];
            let sh = server.id_to_handle[&server_id];
            let sid = if sessions == 2 {
                let sid = client.open_wt_session(cid);
                assert!(sid > 0);
                pump(&mut client, &mut server, 40);
                let sid = StreamId::from(VarInt::from_u64(sid as u64).unwrap());
                assert!(client.sessions[&ch].extra_sessions.contains(&sid));
                assert!(server.sessions[&sh].extra_sessions.contains(&sid));
                sid
            } else {
                client.sessions[&ch].primary.stream().unwrap()
            };
            drain(&mut client);
            drain(&mut server);
            let mut frames = h3::frame_wrap(0x21, b"extension");
            frames.extend([0, 0]);
            client.write_protocol(ch, sid, &frames, false);
            server.write_protocol(sh, sid, &frames, false);
            pump(&mut client, &mut server, 40);
            assert!(
                drain(&mut client).is_empty(),
                "client rejected GREASE or DATA"
            );
            assert!(
                drain(&mut server).is_empty(),
                "server rejected GREASE or DATA"
            );
            if from_server {
                server.write_protocol(sh, sid, &h3::encode_status_response("200"), false);
            } else {
                client.write_protocol(
                    ch,
                    sid,
                    &h3::encode_connect_request("localhost", "/"),
                    false,
                );
            }
            pump(&mut client, &mut server, 40);
            assert_unexpected_frame(&mut server, server_id);
            assert_unexpected_frame(&mut client, cid);
        }
    }
}

#[test]
fn initial_request_allows_extensions_and_optimistic_capsules_after_headers() {
    use super::stream_release::{conn, drain, pump};
    let (mut server, mut client, cid) = establish_pair(2);
    let server_id = conn(&server);
    let ch = client.id_to_handle[&cid];
    drain(&mut client);
    drain(&mut server);
    let request = client
        .conns
        .get_mut(&ch)
        .unwrap()
        .streams()
        .open(quinn_proto::Dir::Bi)
        .unwrap();
    let data = [
        h3::frame_wrap(0x21, b"ext"),
        h3::encode_connect_request("localhost", "/"),
        crate::capsule::close_data_frame(7, b"early"),
    ]
    .concat();
    client.write_protocol(ch, request, &data, false);
    pump(&mut client, &mut server, 40);
    let events = drain(&mut server);
    assert!(
        matches!(events.as_slice(), [
        WtEvent::SessionEstablished { conn, session_id },
        WtEvent::SessionClosed {conn: closed_conn, session_id: closed_sid, code: 7, reason, ..}
    ] if *conn == server_id && *closed_conn == server_id && *session_id == u64::from(request) && *closed_sid == *session_id && reason == "early"),
        "optimistic capsule must follow acceptance: {events:?}"
    );
    let (mut server, h, id) = server_with_request(
        [
            h3::encode_get_request("localhost", "/"),
            h3::frame_wrap(0, b"body"),
        ]
        .concat(),
    );
    server.parse_server_connect(h, id);
    assert!(
        !server.locally_closed.contains(&h),
        "ordinary request body mistaken for pre-HEADERS DATA"
    );
    assert!(server.sessions[&h].in_streams[&id].buf.is_empty());
}

#[test]
fn secondary_promotion_keeps_the_next_protocol_read_in_the_same_pump() {
    use super::stream_release::{conn, drain, pump, settle};
    let (mut server, mut client, cid) = establish_pair(2);
    let server_id = conn(&server);
    let ch = client.id_to_handle[&cid];
    let sh = server.id_to_handle[&server_id];
    drain(&mut client);
    drain(&mut server);
    let request = client
        .conns
        .get_mut(&ch)
        .unwrap()
        .streams()
        .open(quinn_proto::Dir::Bi)
        .unwrap();
    client.write_protocol(ch, request, &[1], false);
    pump(&mut client, &mut server, 40);
    // Hold off registering the reader until the real QUIC peer has sent
    // both chunks. Place the second HEADERS at the next read boundary.
    let mut response = h3::encode_status_response("200");
    let padding = PROTOCOL_READ_CHUNK - response.len() - 5;
    response.extend(h3::frame_wrap(0x21, &vec![0; padding]));
    assert_eq!(response.len(), PROTOCOL_READ_CHUNK);
    response.extend(h3::encode_status_response("400"));
    server.write_protocol(sh, request, &response, true);
    // Before registering the reader, require transport acknowledgement
    // of the entire response and FIN, independent of host timing.
    let delivered = (0..20).any(|_| {
        settle(&mut client, &mut server);
        server
            .conns
            .get_mut(&sh)
            .unwrap()
            .send_stream(request)
            .stopped()
            .is_err()
    });
    assert!(
        delivered,
        "peer never acknowledged the complete test response"
    );
    client
        .sessions
        .get_mut(&ch)
        .unwrap()
        .pending_client_connects
        .insert(
            request,
            PendingClientConnect {
                rx: Vec::new().into(),
                deadline: None,
            },
        );
    client.read_one(ch, request, Instant::now());
    let events = drain(&mut client);
    assert!(
        matches!(events.as_slice(), [
        WtEvent::SessionEstablished {conn, session_id},
        WtEvent::ConnectionClosed {conn: closed_conn, code: 0x105, ..}
    ] if *conn == cid && *closed_conn == cid && *session_id == u64::from(request)),
        "late HEADERS lost after secondary promotion: {events:?}"
    );
}

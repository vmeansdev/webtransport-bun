use super::*;

fn establish_loopback_pair() -> (WtEndpoint, WtEndpoint, u32, u32) {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(true, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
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
    let mut client = WtEndpoint::new(false, caddr, saddr).unwrap();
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
    let gen = crate::cert::generate("combo.example", 14, now_unix).expect("cert");
    let payload = serde_json::json!({
        "sni": [{
            "serverName": "base.example",
            "certPem": gen.cert_pem,
            "keyPem": gen.key_pem,
        }],
        "sniUpsert": [{
            "serverName": "extra.example",
            "certPem": gen.cert_pem,
            "keyPem": gen.key_pem,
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
        .and_then(|s| s.connect_stream)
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
        .and_then(|s| s.connect_stream)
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
    client.sessions.get_mut(&h).unwrap().established = false;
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

    // Build a DATA frame (non-HEADERS), followed by 103 interim, followed by a missing-status HEADERS frame.
    let mut rx = Vec::new();
    // DATA frame: type 0x00, len 2, payload "hi"
    rx.extend_from_slice(&[0x00, 0x02, b'h', b'i']);
    // 103 interim HEADERS frame
    rx.extend_from_slice(&h3::encode_status_response("103"));

    client
        .sessions
        .get_mut(&h)
        .unwrap()
        .pending_client_connects
        .insert(stream_id, PendingClientConnect { rx, deadline: None });
    client.parse_pending_client_connect(h, stream_id);
    assert!(client.sessions[&h].pending_client_connects[&stream_id]
        .rx
        .is_empty());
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
    assert!(!client.sessions[&h]
        .pending_client_connects
        .contains_key(&stream_id));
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
        .and_then(|s| s.connect_stream)
        .expect("c connect");
    let s_connect = server
        .sessions
        .get(&sh)
        .and_then(|s| s.connect_stream)
        .expect("s connect");

    while client.poll_event().is_some() {}
    while server.poll_event().is_some() {}
    for status in ["200", "400"] {
        client
            .sessions
            .get_mut(&ch)
            .unwrap()
            .connect_rx
            .extend_from_slice(&h3::encode_status_response(status));
        client.parse_client_connect(ch);
        let s = &client.sessions[&ch];
        assert!(s.established && !s.connect_closed, "late {status}");
        assert_eq!(s.connect_stream, Some(c_connect));
        assert!(s.connect_rx.is_empty());
        assert!(
            client.poll_event().is_none(),
            "unexpected event after {status}"
        );
    }
    {
        let s = client.sessions.get_mut(&ch).unwrap();
        s.connect_closed = true;
        s.capsules.remove(&c_connect);
        s.connect_rx.extend_from_slice(&[0x00, 0x01, 0x00]);
    }
    client.parse_client_connect(ch);

    assert!(client.sessions[&ch].connect_closed);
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
    assert!(session.established && !session.connect_closed);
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
                rx: Vec::new(),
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
    assert!(server.sessions[&sh].established && !server.sessions[&sh].connect_closed);
    assert!(server.poll_event().is_none());

    client.sessions.get_mut(&ch).unwrap().established = false;
    client.sessions.get_mut(&ch).unwrap().connect_closed = false;
    client.end_wt_session(ch, c_connect, 0, String::new(), String::new());

    assert!(client.sessions[&ch].connect_closed);
    assert!(client.poll_event().is_none());
    client.locally_closed.insert(ch);
    client.sessions.get_mut(&ch).unwrap().connect_closed = false;
    client.fail_session_before_establish(ch, "duplicate".into());
    assert!(client.sessions[&ch].connect_closed);
    assert!(client.poll_event().is_none());
}

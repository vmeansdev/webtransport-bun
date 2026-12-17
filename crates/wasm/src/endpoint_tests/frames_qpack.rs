use super::*;

#[test]
fn decode_frame_header_never_panics_on_random_input() {
    // Robustness fuzz: random byte sequences must never panic the frame
    // header decoder (varint overflow, oversized length, truncation).
    let mut state = 0x1234_5678_9abc_def0u64;
    let mut next = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_f491_4f6c_dd1d)
    };
    for _ in 0..100_000 {
        let len = (next() as usize) % 32;
        let buf: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        let _ = decode_connect_header(&buf, ConnectPhase::Other);
    }
}

#[test]
fn decode_frame_header_rejects_oversized_frame() {
    // A frame advertising a length beyond MAX_H3_FRAME_SIZE must be flagged
    // TooLarge so the connection is closed rather than buffered unbounded.
    let mut buf = Vec::new();
    crate::varint::encode(0x00, &mut buf); // ftype
    crate::varint::encode(MAX_H3_FRAME_SIZE + 1, &mut buf); // oversized length
    assert!(matches!(
        decode_connect_header(&buf, ConnectPhase::Other),
        FrameHdr::TooLarge
    ));

    // A within-cap frame whose payload hasn't fully arrived is Incomplete.
    let mut small = Vec::new();
    crate::varint::encode(0x00, &mut small);
    crate::varint::encode(100, &mut small);
    assert!(matches!(
        decode_connect_header(&small, ConnectPhase::Other),
        FrameHdr::Incomplete
    ));
}

#[test]
fn decode_frame_header_ready_path_and_incomplete_splits() {
    let mut buf = Vec::new();
    crate::varint::encode(h3::frame::HEADERS, &mut buf);
    crate::varint::encode(3, &mut buf);
    buf.extend_from_slice(&[1, 2, 3]);
    assert!(matches!(
        decode_connect_header(&buf, ConnectPhase::Other),
        FrameHdr::Ready {
            ftype: h3::frame::HEADERS,
            total: 5,
            header: 2
        }
    ));

    assert!(matches!(
        decode_connect_header(&[], ConnectPhase::Other),
        FrameHdr::Incomplete
    ));
    assert!(matches!(
        decode_connect_header(&[0x40], ConnectPhase::Other),
        FrameHdr::Incomplete
    ));
}

#[test]
fn process_in_stream_routes_control_qpack_and_rejects_unknown_wt_session() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 1);
    server.id_to_handle.insert(1, h);
    let connect = StreamId::new(Side::Client, Dir::Bi, 0);
    let mut sess = Session {
        primary: Primary::live_accepted(connect),
        ..Session::default()
    };

    let ctrl = StreamId::new(Side::Client, Dir::Uni, 0);
    sess.in_streams.insert(
        ctrl,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    let qenc = StreamId::new(Side::Client, Dir::Uni, 1);
    sess.in_streams.insert(
        qenc,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    let qdec = StreamId::new(Side::Client, Dir::Uni, 2);
    sess.in_streams.insert(
        qdec,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    let wt = StreamId::new(Side::Client, Dir::Uni, 3);
    sess.in_streams.insert(
        wt,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    server.sessions.insert(h, sess);

    let preamble = h3::encode_control_preamble(2);
    server.process_in_stream(h, ctrl, &preamble, false, Instant::now());
    let session = &server.sessions[&h];
    assert_eq!(session.peer_settings.as_ref().unwrap().max_sessions, 2);
    assert!(session.control_rx.is_empty());

    let mut qe = Vec::new();
    crate::varint::encode(h3::stream_type::QPACK_ENCODER, &mut qe);
    qe.push(0x3f); // incomplete Set Dynamic Table Capacity
    server.process_in_stream(h, qenc, &qe, false, Instant::now());
    assert_eq!(
        server
            .sessions
            .get(&h)
            .unwrap()
            .in_streams
            .get(&qenc)
            .unwrap()
            .buf
            .len(),
        0
    );

    assert_eq!(server.sessions[&h].qpack_encoder_rx, [0x3f]);
    let mut qd = Vec::new();
    crate::varint::encode(h3::stream_type::QPACK_DECODER, &mut qd);
    qd.push(0xff); // incomplete Section Acknowledgment
    server.process_in_stream(h, qdec, &qd, false, Instant::now());
    assert_eq!(
        server
            .sessions
            .get(&h)
            .unwrap()
            .in_streams
            .get(&qdec)
            .unwrap()
            .buf
            .len(),
        0
    );

    assert_eq!(server.sessions[&h].qpack_decoder_rx, [0xff]);
    let mut bad_wt = Vec::new();
    crate::varint::encode(h3::stream_type::WT_UNI, &mut bad_wt);
    crate::varint::encode(999_999, &mut bad_wt); // unknown session id
    bad_wt.extend_from_slice(b"x");
    server.process_in_stream(h, wt, &bad_wt, false, Instant::now());
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: unknown WebTransport session id")
    );
}

#[test]
fn parse_control_and_qpack_encoder_error_paths() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 1);
    server.id_to_handle.insert(1, h);

    // Valid SETTINGS control frame via preamble body (after stream type).
    let preamble = h3::encode_control_preamble(2);
    let mut sess = Session::default();
    // control_rx stores frames WITHOUT the uni stream-type prefix.
    let (_stype, n) = crate::varint::decode(&preamble).unwrap();
    sess.control_rx = preamble[n..].to_vec().into();
    server.sessions.insert(h, sess);
    server.parse_control(h);
    assert!(server.sessions.get(&h).unwrap().peer_settings.is_some());

    // Oversized control frame.
    let mut huge = Vec::new();
    crate::varint::encode(h3::frame::SETTINGS, &mut huge);
    crate::varint::encode(MAX_H3_FRAME_SIZE + 1, &mut huge);
    server.sessions.get_mut(&h).unwrap().control_rx = huge.into();
    server.parse_control(h);
    assert!(server.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: H3_EXCESSIVE_LOAD,
            ..
        }
    )));

    // RFC 9204 §4.3.1. Every 0x20 sets capacity to zero. A Duplicate on
    // an empty table would already fail, masking removal of the size guard.
    let mut server2 = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    server2.handle_to_id.insert(h, 2);
    server2.id_to_handle.insert(2, h);
    server2.sessions.insert(h, Session::default());
    server2.sessions.get_mut(&h).unwrap().qpack_encoder_rx = vec![0x20; 1 << 20];
    server2.parse_qpack_encoder(h);
    assert!(
        server2.events.is_empty(),
        "encoder must accept exactly 1 MiB"
    );
    assert!(server2.sessions[&h].qpack_encoder_rx.is_empty());
    server2.sessions.get_mut(&h).unwrap().qpack_encoder_rx = vec![0x20; (1 << 20) + 1];
    server2.parse_qpack_encoder(h);
    assert!(
        matches!(server2.events.pop_front(), Some(WtEvent::ConnectionClosed {
        conn: 2, code: 0x201, detail
    }) if detail == "E_PROTOCOL: QPACK encoder stream too large"),
        "encoder must reject 1 MiB plus one by size"
    );
    assert!(server2.events.is_empty());

    // Invalid QPACK encoder bytes (Duplicate on an empty dynamic table).
    let mut server3 = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    server3.handle_to_id.insert(h, 3);
    server3.id_to_handle.insert(3, h);
    server3.sessions.insert(
        h,
        Session {
            qpack_encoder_rx: vec![0x01],
            ..Session::default()
        },
    );
    server3.parse_qpack_encoder(h);
    assert!(server3.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: QPACK_ENCODER_STREAM_ERROR,
            ..
        }
    )));
}

#[test]
fn connect_status_and_wt_header_helpers_cover_edges() {
    assert_eq!(
        classify_connect_status(Some(100)),
        ConnectStatusKind::Interim
    );
    assert_eq!(
        classify_connect_status(Some(199)),
        ConnectStatusKind::Interim
    );
    assert_eq!(
        classify_connect_status(Some(200)),
        ConnectStatusKind::Success
    );
    assert_eq!(
        classify_connect_status(Some(299)),
        ConnectStatusKind::Success
    );
    assert_eq!(
        classify_connect_status(Some(300)),
        ConnectStatusKind::Failure
    );
    assert_eq!(classify_connect_status(None), ConnectStatusKind::Failure);
    assert_eq!(
        classify_connect_status(Some(404)),
        ConnectStatusKind::Failure
    );
    assert_eq!(
        classify_connect_status(Some(99)),
        ConnectStatusKind::Failure
    );

    assert!(headers_are_webtransport_connect(&[
        (":method".into(), "CONNECT".into()),
        (":protocol".into(), "webtransport".into()),
    ]));
    assert!(!headers_are_webtransport_connect(&[
        (":method".into(), "CONNECT".into()),
        (":protocol".into(), "http".into()),
    ]));
    assert!(!headers_are_webtransport_connect(&[
        (":method".into(), "GET".into()),
        (":protocol".into(), "webtransport".into()),
    ]));
    assert!(!headers_are_webtransport_connect(&[]));
}

#[test]
fn parse_connect_qpack_blocked_with_zero_max_closes() {
    use quinn_proto::{Dir, Side};
    let mut enc = h3::QpackEncoder::new(4096);
    enc.set_capacity_instruction(4096).unwrap();
    enc.insert_literal_instruction("x", "y").unwrap();
    let section = enc.encode_indexed_newest_section().unwrap();
    let mut frame = Vec::new();
    crate::varint::encode(h3::frame::HEADERS, &mut frame);
    crate::varint::encode(section.len() as u64, &mut frame);
    frame.extend_from_slice(&section);

    let (mut server, h, sid) = server_with_request(frame.clone());
    server.sessions.get_mut(&h).unwrap().qpack_decoder =
        h3::QpackDecoder::new(&h3::QpackLocalSettings::disabled());
    server.parse_server_connect(h, sid);
    assert!(server.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: QPACK_DECOMPRESSION_FAILED,
            ..
        }
    )));

    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let h2 = ConnectionHandle(0);
    client.handle_to_id.insert(h2, 2);
    client.id_to_handle.insert(2, h2);
    client.sessions.insert(
        h2,
        Session {
            primary: Primary::pending_opened(StreamId::new(Side::Client, Dir::Bi, 0)),
            connect_rx: frame.into(),
            qpack_decoder: h3::QpackDecoder::new(&h3::QpackLocalSettings::disabled()),
            ..Session::default()
        },
    );
    client.retry_blocked_connects(h2);
    assert!(client.events.iter().any(|e| matches!(
        e,
        WtEvent::ConnectionClosed {
            code: QPACK_DECOMPRESSION_FAILED,
            ..
        }
    )));
}

#[test]
fn qpack_blocked_with_room_to_wait_does_not_close() {
    let mut enc = h3::QpackEncoder::new(4096);
    enc.set_capacity_instruction(4096).unwrap();
    enc.insert_literal_instruction("x", "y").unwrap();
    let section = enc.encode_indexed_newest_section().unwrap();
    let mut frame = Vec::new();
    crate::varint::encode(h3::frame::HEADERS, &mut frame);
    crate::varint::encode(section.len() as u64, &mut frame);
    frame.extend_from_slice(&section);

    let (mut server, h, sid) = server_with_request(frame.clone());
    server.sessions.get_mut(&h).unwrap().qpack_decoder =
        h3::QpackDecoder::new(&h3::QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 16,
        });
    let before = server.events.len();
    server.parse_server_connect(h, sid);
    assert_eq!(server.events.len(), before, "blocked with budget must wait");
    assert_eq!(server.sessions[&h].in_streams[&sid].buf, frame);
}

#[test]
fn dynamic_qpack_wasm_to_wasm_session_and_peer_ici_krc() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let settings = h3::QpackLocalSettings::default();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    server.set_qpack_settings(settings);
    client.set_qpack_settings(settings);
    server.set_wt_max_sessions(2);
    client.set_wt_max_sessions(2);
    let cid = client.connect("localhost") as u32;

    let mut server_est = false;
    let mut client_est = false;
    for _ in 0..400 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                server_est = true;
            }
        }
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                client_est = true;
            }
        }
        if server_est && client_est {
            break;
        }
    }
    assert!(
        server_est && client_est,
        "dynamic QPACK session must establish"
    );

    // The first CONNECT goes out before the peer's SETTINGS, so it is literal;
    // a second session is the first request the client can index.
    assert!(client.open_wt_session(cid) >= 0);

    // Flush decoder-stream ICI / section-acks so KRC can advance.
    for _ in 0..64 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while client.poll_event().is_some() {}
    }

    let client_h = *client.id_to_handle.values().next().expect("client handle");
    let server_h = *server.id_to_handle.values().next().expect("server handle");
    let client_enc = &client.sessions[&client_h].qpack_encoder;
    let server_enc = &server.sessions[&server_h].qpack_encoder;
    assert!(
        client_enc.table().insert_count() > 0,
        "client must emit dynamic inserts for CONNECT"
    );
    assert!(
        server_enc.table().insert_count() > 0,
        "server must emit dynamic inserts for 200"
    );
    assert!(
        client_enc.known_received_count() > 0,
        "peer ICI must advance client encoder KRC"
    );
    assert!(
        server_enc.known_received_count() > 0,
        "section-ack / ICI must advance server encoder KRC"
    );
}

#[test]
fn encode_status_and_connect_ok_fall_back_when_dynamic_qpack_insert_fails() {
    for (request, status) in [
        (h3::encode_get_request("localhost", "/x"), b"404"),
        (h3::encode_connect_request("localhost", "/"), b"200"),
    ] {
        let (mut server, mut client, cid) = establish_pair(2);
        let sh = *server.sessions.keys().next().unwrap();
        let ch = client.id_to_handle[&cid];
        let session = server.sessions.get_mut(&sh).unwrap();
        session.qpack_encoder = h3::QpackEncoder::new(8);
        assert!(session.qpack_encoder_send.is_some());
        // Send a second request, then inspect the raw response before client H3 dispatch.
        let conn = client.conns.get_mut(&ch).unwrap();
        let sid = conn.streams().open(quinn_proto::Dir::Bi).unwrap();
        assert_eq!(
            conn.send_stream(sid).write(&request).unwrap(),
            request.len()
        );
        assert!(relay_client_to_server(&mut client, &mut server));
        let mut packets = Vec::new();
        server.poll_transmits(Instant::now(), &mut packets);
        for (packet, _) in packets {
            if let Some(quinn_proto::DatagramEvent::ConnectionEvent(handle, event)) =
                client.inner.handle(
                    Instant::now(),
                    SADDR.parse().unwrap(),
                    None,
                    None,
                    bytes::BytesMut::from(packet.as_slice()),
                    &mut Vec::new(),
                )
            {
                assert_eq!(handle, ch);
                client.conns.get_mut(&ch).unwrap().handle_event(event);
            }
        }
        let mut stream = client.conns.get_mut(&ch).unwrap().recv_stream(sid);
        let mut chunks = stream.read(true).unwrap();
        let mut response = Vec::new();
        while let Ok(Some(chunk)) = chunks.next(1024) {
            response.extend_from_slice(&chunk.bytes);
        }
        let _ = chunks.finalize();
        // HEADERS, length 15, RIC/base zero, literal :status and three value bytes.
        let mut expected = b"\x01\x0f\x00\x00\x27\x00:status\x03".to_vec();
        expected.extend_from_slice(status);
        if status == b"200" {
            // Session flow-control capsules can follow the successful HEADERS.
            assert!(response.starts_with(&expected), "{response:?}");
        } else {
            assert_eq!(response, expected);
        }
        assert!(server.sessions[&sh]
            .in_streams
            .get(&sid)
            .is_none_or(|s| s.buf.is_empty()));
        assert_eq!(
            server.sessions[&sh].extra_sessions.contains(&sid),
            status == b"200"
        );
        assert_eq!(server.sessions[&sh].qpack_encoder.table().insert_count(), 0);
    }
}

#[test]
fn parse_qpack_decoder_oversized_buffer_fails_closed() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 3);
    server.id_to_handle.insert(3, h);
    let qdec = StreamId::new(Side::Client, Dir::Uni, 2);
    let mut sess = Session::default();
    sess.in_streams.insert(
        qdec,
        InStream {
            kind: None,
            is_bidi: false,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: Vec::new().into(),
        },
    );
    server.sessions.insert(h, sess);
    // RFC 9204 §4.4.2. A cancellation for stream zero is harmless even
    // without outstanding references. An unmatched Section ACK is not.
    let mut bytes = vec![0x03]; // QPACK decoder stream type, outside the cap
    bytes.extend(std::iter::repeat_n(0x40, 1 << 20));
    server.process_in_stream(h, qdec, &bytes, false, Instant::now());
    assert!(
        server.events.is_empty(),
        "decoder must accept exactly 1 MiB"
    );
    assert!(server.sessions[&h].qpack_decoder_rx.is_empty());
    // The stream type was already consumed. Every byte now counts.
    bytes.fill(0x40);
    server.process_in_stream(h, qdec, &bytes, false, Instant::now());
    assert!(
        matches!(server.events.pop_front(), Some(WtEvent::ConnectionClosed {
        conn: 3, code: 0x202, detail
    }) if detail == "E_PROTOCOL: QPACK decoder stream too large"),
        "decoder must reject 1 MiB plus one by size"
    );
    assert!(server.events.is_empty());
}

#[test]
fn invalid_decoder_stream_instructions_close_with_decoder_stream_error() {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut overlong = vec![0x3f];
    overlong.extend(std::iter::repeat_n(0x80u8, 12));
    // Zero increment, increment past the (empty) table, overflowing integer.
    for instruction in [vec![0x00], vec![0x05], overlong] {
        let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
        let h = ConnectionHandle(0);
        server.handle_to_id.insert(h, 3);
        server.id_to_handle.insert(3, h);
        let qdec = StreamId::new(Side::Client, Dir::Uni, 2);
        let mut sess = Session::default();
        sess.in_streams.insert(
            qdec,
            InStream {
                kind: None,
                is_bidi: false,
                sid_read: false,
                wt_session_id: None,
                handle: None,
                connect_admitted: false,
                request_headers_seen: false,
                buf: Vec::new().into(),
            },
        );
        server.sessions.insert(h, sess);
        let mut bytes = Vec::new();
        crate::varint::encode(h3::stream_type::QPACK_DECODER, &mut bytes);
        bytes.extend(&instruction);
        server.process_in_stream(h, qdec, &bytes, false, Instant::now());
        assert!(
            server.events.iter().any(|e| matches!(
                e,
                WtEvent::ConnectionClosed {
                    code: QPACK_DECODER_STREAM_ERROR,
                    ..
                }
            )),
            "{instruction:02x?}"
        );
    }
}

#[test]
fn qpack_blocked_stream_cap_refuses_additional_streams() {
    let mut sessions = HashMap::new();
    let h = ConnectionHandle(0);
    let sess = Session {
        qpack_decoder: h3::QpackDecoder::new(&h3::QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 1,
        }),
        ..Default::default()
    };
    sessions.insert(h, sess);
    let s0 = StreamId::new(quinn_proto::Side::Client, Dir::Bi, 0);
    let s1 = StreamId::new(quinn_proto::Side::Client, Dir::Bi, 1);
    assert!(note_qpack_header_blocked(&mut sessions, h, Some(s0)).is_ok());
    // Same stream may wait again.
    assert!(note_qpack_header_blocked(&mut sessions, h, Some(s0)).is_ok());
    let err = note_qpack_header_blocked(&mut sessions, h, Some(s1)).unwrap_err();
    assert!(std::str::from_utf8(err).unwrap().contains("limit exceeded"));
    clear_qpack_header_blocked(&mut sessions, h, s0);
    assert!(note_qpack_header_blocked(&mut sessions, h, Some(s1)).is_ok());
}

/// QPACK blocked-stream accounting must tolerate the states the H3 parser can
/// legitimately reach: a connection whose session is already gone, and the
/// primary CONNECT before it has a stream id.
#[test]
fn qpack_blocked_accounting_tolerates_missing_session_and_unindexed_stream() {
    use quinn_proto::{Dir, Side};

    let h = ConnectionHandle(0);
    let stream_id = StreamId::new(Side::Client, Dir::Bi, 0);
    let mut sessions: HashMap<ConnectionHandle, Session> = HashMap::new();

    // Session already torn down: accounting is a no-op, never an error.
    assert!(note_qpack_header_blocked(&mut sessions, h, Some(stream_id)).is_ok());
    clear_qpack_header_blocked(&mut sessions, h, stream_id);

    sessions.insert(
        h,
        Session {
            qpack_decoder: h3::QpackDecoder::new(&h3::QpackLocalSettings {
                max_table_capacity: 4096,
                max_blocked_streams: 1,
            }),
            ..Session::default()
        },
    );

    // Primary CONNECT not yet indexed: only the max=0 check applies, so this
    // must not consume one of the blocked-stream slots.
    assert!(note_qpack_header_blocked(&mut sessions, h, None).is_ok());
    assert!(sessions[&h].qpack_blocked_streams.is_empty());

    assert!(note_qpack_header_blocked(&mut sessions, h, Some(stream_id)).is_ok());
    assert_eq!(sessions[&h].qpack_blocked_streams.len(), 1);
    // Re-blocking an already-blocked stream must not exceed the cap.
    assert!(note_qpack_header_blocked(&mut sessions, h, Some(stream_id)).is_ok());

    clear_qpack_header_blocked(&mut sessions, h, stream_id);
    assert!(sessions[&h].qpack_blocked_streams.is_empty());
}

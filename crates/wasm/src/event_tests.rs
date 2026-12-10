use super::*;

fn roundtrip(ev: WtEvent, host_token: Option<u32>) {
    let wire = ev.encode_with_host_token(host_token);
    assert!(!wire.is_empty());
    assert_eq!(
        wire[0],
        match &ev {
            WtEvent::Connected { .. } => tag::CONNECTED,
            WtEvent::SessionEstablished { .. } => tag::SESSION_ESTABLISHED,
            WtEvent::Datagram { .. } => tag::DATAGRAM,
            WtEvent::ConnectionClosed { .. } => tag::CLOSED,
            WtEvent::StreamOpened { .. } => tag::STREAM_OPENED,
            WtEvent::StreamData { .. } => tag::STREAM_DATA,
            WtEvent::StreamReset { .. } => tag::STREAM_RESET,
            WtEvent::StreamStopped { .. } => tag::STREAM_STOPPED,
            WtEvent::SessionClosed { .. } => tag::SESSION_CLOSED,
            WtEvent::SessionDraining { .. } => tag::SESSION_DRAINING,
            WtEvent::StreamFinished { .. } => tag::STREAM_FINISHED,
        }
    );
    // Decode enough fields to prove layout (manual spot-check via re-encode equality).
    let again = match &ev {
        WtEvent::Datagram { .. } | WtEvent::StreamData { .. } => {
            ev.encode_with_host_token(host_token)
        }
        _ => ev.encode(),
    };
    assert_eq!(wire, again);
}

#[test]
fn golden_wire_roundtrip_every_variant() {
    roundtrip(WtEvent::Connected { conn: 1 }, None);
    roundtrip(
        WtEvent::SessionEstablished {
            conn: 2,
            session_id: 4,
        },
        None,
    );
    roundtrip(
        WtEvent::Datagram {
            conn: 3,
            session_id: 8,
            data: b"hi".to_vec(),
        },
        Some(9),
    );
    roundtrip(
        WtEvent::ConnectionClosed {
            conn: 4,
            code: 42,
            detail: String::new(),
        },
        None,
    );
    roundtrip(
        WtEvent::StreamOpened {
            conn: 5,
            session_id: 12,
            stream: 7,
            bidi: true,
        },
        None,
    );
    roundtrip(
        WtEvent::StreamData {
            conn: 6,
            stream: 1,
            fin: true,
            data: b"x".to_vec(),
        },
        Some(3),
    );
    roundtrip(
        WtEvent::StreamReset {
            conn: 7,
            stream: 2,
            code: 1,
        },
        None,
    );
    roundtrip(
        WtEvent::StreamStopped {
            conn: 8,
            stream: 3,
            code: 2,
        },
        None,
    );
    roundtrip(WtEvent::StreamFinished { conn: 8, stream: 3 }, None);
    roundtrip(
        WtEvent::SessionClosed {
            conn: 9,
            session_id: 16,
            code: 0,
            reason: String::new(),
            detail: String::new(),
        },
        None,
    );
    roundtrip(
        WtEvent::SessionClosed {
            conn: 9,
            session_id: 16,
            code: 42,
            reason: "bye".to_string(),
            detail: String::new(),
        },
        None,
    );
    roundtrip(
        WtEvent::SessionDraining {
            conn: 10,
            session_id: 4,
        },
        None,
    );
}

#[test]
fn session_established_wire_includes_session_id() {
    let wire = WtEvent::SessionEstablished {
        conn: 1,
        session_id: 4,
    }
    .encode();
    assert_eq!(wire[0], tag::SESSION_ESTABLISHED);
    let (conn, n1) = varint::decode(&wire[1..]).unwrap();
    assert_eq!(conn, 1);
    let (sid, _) = varint::decode(&wire[1 + n1..]).unwrap();
    assert_eq!(sid, 4);
}

fn read_str(wire: &[u8], off: &mut usize) -> String {
    let (len, n) = varint::decode(&wire[*off..]).unwrap();
    *off += n;
    let len = len as usize;
    let text = std::str::from_utf8(&wire[*off..*off + len]).unwrap();
    *off += len;
    text.to_string()
}

#[test]
fn closed_wire_appends_detail_after_code() {
    for detail in [
        "",
        "E_LIMIT_EXCEEDED: protocol write backlog",
        "E_TLS: \u{e9}\u{4e2d}",
    ] {
        let wire = WtEvent::ConnectionClosed {
            conn: 4,
            code: 300,
            detail: detail.to_string(),
        }
        .encode();
        assert_eq!(wire[0], tag::CLOSED);
        let mut off = 1;
        let (conn, n) = varint::decode(&wire[off..]).unwrap();
        off += n;
        assert_eq!(conn, 4);
        let (code, n) = varint::decode(&wire[off..]).unwrap();
        off += n;
        assert_eq!(code, 300);
        assert_eq!(read_str(&wire, &mut off), detail);
        assert_eq!(off, wire.len());
    }
}

#[test]
fn session_closed_wire_appends_detail_after_reason() {
    for (reason, detail) in [
        ("", ""),
        ("go away", ""),
        ("", "E_PROTOCOL: \u{4e2d}\u{6587}"),
        ("bye", "E_X"),
    ] {
        let wire = WtEvent::SessionClosed {
            conn: 9,
            session_id: 16,
            code: 77,
            reason: reason.to_string(),
            detail: detail.to_string(),
        }
        .encode();
        assert_eq!(wire[0], tag::SESSION_CLOSED);
        let mut off = 1;
        for expected in [9, 16, 77] {
            let (value, n) = varint::decode(&wire[off..]).unwrap();
            off += n;
            assert_eq!(value, expected);
        }
        assert_eq!(read_str(&wire, &mut off), reason);
        assert_eq!(read_str(&wire, &mut off), detail);
        assert_eq!(off, wire.len());
    }
}

#[test]
fn datagram_wire_includes_session_id_before_payload() {
    let wire = WtEvent::Datagram {
        conn: 1,
        session_id: 4,
        data: b"ab".to_vec(),
    }
    .encode_with_host_token(Some(5));
    assert_eq!(wire[0], tag::DATAGRAM);
    let mut off = 1;
    let (conn, n) = varint::decode(&wire[off..]).unwrap();
    off += n;
    assert_eq!(conn, 1);
    let (sid, n) = varint::decode(&wire[off..]).unwrap();
    off += n;
    assert_eq!(sid, 4);
    let (len, n) = varint::decode(&wire[off..]).unwrap();
    off += n;
    assert_eq!(len, 2);
    assert_eq!(&wire[off..off + 2], b"ab");
    off += 2;
    let (tok, _) = varint::decode(&wire[off..]).unwrap();
    assert_eq!(tok, 5);
}

#[test]
fn payload_event_frames_are_pre_sized_without_reallocation() {
    let assert_frame = |event: WtEvent, host_token: Option<u32>| {
        let expected = encoded_capacity_hint(&event, host_token);
        let wire = event.encode_with_host_token(host_token);
        assert_eq!(wire.len(), expected);
        assert_eq!(wire.capacity(), expected);
    };

    for (event, host_token) in [
        (WtEvent::Connected { conn: 1 }, None),
        (
            WtEvent::SessionEstablished {
                conn: 0x4000,
                session_id: 0x4000_0000,
            },
            None,
        ),
        (
            WtEvent::Datagram {
                conn: 0x4000,
                session_id: 0x4000_0000,
                data: vec![0xA5; 1200],
            },
            Some(0x4000),
        ),
        (
            WtEvent::StreamData {
                conn: 0x3f,
                stream: 0x4000,
                fin: true,
                data: vec![0x5A; 2048],
            },
            None,
        ),
        (
            WtEvent::ConnectionClosed {
                conn: 4,
                code: 42,
                detail: "E_INTERNAL: detail".to_string(),
            },
            None,
        ),
        (
            WtEvent::StreamOpened {
                conn: 5,
                session_id: 12,
                stream: 0x4000,
                bidi: true,
            },
            None,
        ),
        (
            WtEvent::StreamReset {
                conn: 7,
                stream: 2,
                code: 1,
            },
            None,
        ),
        (
            WtEvent::StreamStopped {
                conn: 8,
                stream: 3,
                code: 2,
            },
            None,
        ),
        (
            WtEvent::StreamFinished {
                conn: 8,
                stream: 0x4000,
            },
            None,
        ),
        (
            WtEvent::SessionClosed {
                conn: 9,
                session_id: 16,
                code: 42,
                reason: "bye".to_string(),
                detail: "E_PROTOCOL: x".to_string(),
            },
            None,
        ),
        (
            WtEvent::SessionDraining {
                conn: 10,
                session_id: 4,
            },
            None,
        ),
    ] {
        assert_frame(event, host_token);
    }
}

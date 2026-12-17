use super::*;

pub(super) const CADDR: &str = "127.0.0.1:5544";

pub(super) const SADDR: &str = "127.0.0.1:4433";

/// Move all packets `from` (located at `from_addr`) emits into `to`, using
/// `from_addr` as the datagram source so the receiver routes by it. Both
/// endpoints are a fixed pair, so every emitted destination is `to`.
pub(super) fn relay_step_addr(
    from: &mut WtEndpoint,
    to: &mut WtEndpoint,
    from_addr: SocketAddr,
) -> bool {
    let now = Instant::now();
    let mut pkts = Vec::new();
    from.poll_transmits(now, &mut pkts);
    let moved = !pkts.is_empty();
    for (p, _dest) in pkts {
        to.recv(Instant::now(), from_addr, &p);
    }
    moved
}

pub(super) fn endpoints() -> (WtEndpoint, WtEndpoint, u32) {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let cid = client.connect("localhost") as u32;
    (server, client, cid)
}

pub(super) fn relay_client_to_server(client: &mut WtEndpoint, server: &mut WtEndpoint) -> bool {
    relay_step_addr(client, server, CADDR.parse().unwrap())
}

pub(super) fn relay_server_to_client(server: &mut WtEndpoint, client: &mut WtEndpoint) -> bool {
    relay_step_addr(server, client, SADDR.parse().unwrap())
}

pub(super) fn decode_stream_data_event(encoded: &[u8]) -> Option<(u32, u32, bool, Vec<u8>, u32)> {
    if encoded.first().copied() != Some(crate::event::tag::STREAM_DATA) {
        return None;
    }
    let (conn, mut offset) = crate::varint::decode(&encoded[1..])?;
    offset += 1;
    let (stream, next) = crate::varint::decode(&encoded[offset..])?;
    offset += next;
    let fin = *encoded.get(offset)? != 0;
    offset += 1;
    let (len, next) = crate::varint::decode(&encoded[offset..])?;
    offset += next;
    let len: usize = len.try_into().ok()?;
    let data = encoded.get(offset..offset + len)?.to_vec();
    offset += len;
    let (token, _next) = crate::varint::decode(&encoded[offset..])?;
    Some((conn as u32, stream as u32, fin, data, token as u32))
}

/// Fabricate a server session with one peer-accepted bidi request stream
/// carrying `frame` in its OWN buffer, ready for parse_server_connect.
pub(super) fn server_with_request(frame: Vec<u8>) -> (WtEndpoint, ConnectionHandle, StreamId) {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let h = ConnectionHandle(0);
    server.handle_to_id.insert(h, 1);
    server.id_to_handle.insert(1, h);
    server
        .rate_limiter
        .attach_connection(1, caddr, Instant::now())
        .unwrap();
    let stream_id = StreamId::new(Side::Client, Dir::Bi, 0);
    let mut sess = Session::default();
    sess.in_streams.insert(
        stream_id,
        InStream {
            kind: Some(h3::frame::HEADERS),
            is_bidi: true,
            sid_read: false,
            wt_session_id: None,
            handle: None,
            connect_admitted: false,
            request_headers_seen: false,
            buf: frame.into(),
        },
    );
    server.sessions.insert(h, sess);
    (server, h, stream_id)
}

pub(super) fn oversized_headers_frame() -> Vec<u8> {
    let mut buf = Vec::new();
    crate::varint::encode(h3::frame::HEADERS, &mut buf);
    crate::varint::encode(MAX_H3_FRAME_SIZE + 1, &mut buf);
    buf
}

pub(super) fn client_with_established_peer(
    max_sessions: u64,
) -> (WtEndpoint, ConnectionHandle, u32) {
    use quinn_proto::{Dir, Side};
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    let h = ConnectionHandle(0);
    let conn_id = 7u32;
    client.handle_to_id.insert(h, conn_id);
    client.id_to_handle.insert(conn_id, h);
    let primary = StreamId::new(Side::Client, Dir::Bi, 0);
    let sess = Session {
        primary: Primary::live_accepted(primary),
        authority: "localhost".into(),
        settings_received: true,
        peer_settings: Some(h3::PeerSettings {
            max_sessions,
            ..h3::PeerSettings::default()
        }),
        ..Session::default()
    };
    client.sessions.insert(h, sess);
    (client, h, conn_id)
}

pub(super) fn establish_pair(max_sessions: u64) -> (WtEndpoint, WtEndpoint, u32) {
    establish_pair_with(max_sessions, |_, _| {})
}

pub(super) fn establish_pair_with(
    max_sessions: u64,
    configure: impl FnOnce(&mut WtEndpoint, &mut WtEndpoint),
) -> (WtEndpoint, WtEndpoint, u32) {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server = WtEndpoint::new(Side::Server, saddr, caddr).unwrap();
    let mut client = WtEndpoint::new(Side::Client, caddr, saddr).unwrap();
    server.set_wt_max_sessions(max_sessions);
    client.set_wt_max_sessions(max_sessions);
    configure(&mut server, &mut client);
    let cid = client.connect("localhost") as u32;
    let mut ok = false;
    for _ in 0..600 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                ok = true;
            }
        }
        while server.poll_event().is_some() {}
        if ok {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(ok, "primary session must establish");
    (server, client, cid)
}

pub(super) fn peer_settings_of(ep: &WtEndpoint) -> &h3::PeerSettings {
    ep.sessions
        .values()
        .next()
        .unwrap()
        .peer_settings
        .as_ref()
        .expect("peer SETTINGS received")
}

pub(super) fn establish_client_at(
    server: &mut WtEndpoint,
    addr: SocketAddr,
    saddr: SocketAddr,
) -> (WtEndpoint, u32, u64) {
    let mut c = WtEndpoint::new(Side::Client, addr, saddr).unwrap();
    c.set_wt_max_sessions(2);
    let cid = c.connect("localhost") as u32;
    let mut ok = None;
    for _ in 0..600 {
        let a = relay_step_addr(&mut c, server, addr);
        let b = relay_step_addr(server, &mut c, saddr);
        while let Some(ev) = c.poll_event() {
            if let WtEvent::SessionEstablished { session_id, .. } = ev {
                ok = Some(session_id);
            }
        }
        while server.poll_event().is_some() {}
        if ok.is_some() {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            c.handle_timeout(now);
        }
    }
    (c, cid, ok.expect("client must establish"))
}

/// Fill the server's send window with bulk uni streams nobody relays yet.
/// Fill streams until the connection's send window is closed: the last
/// stream opened could write nothing.
pub(super) fn exhaust_send_window(server: &mut WtEndpoint, sconn: u32) -> Vec<u32> {
    let chunk = vec![0xabu8; 64 * 1024];
    let mut bulk = Vec::new();
    // Bound all attempts, including partial writes. A peer that receives
    // no packets cannot replenish the connection's send window.
    let mut attempts = 0;
    let mut total = 0u64;
    let window = server
        .transport_settings
        .session_window
        .saturating_mul(server.wt_max_sessions());
    for _ in 0..64 {
        let s = server.open_stream(sconn, server_primary_session(server), false);
        assert!(s > 0);
        let before = total;
        loop {
            attempts += 1;
            assert!(attempts <= 1024, "unrelayed writes never blocked");
            let n = server.stream_write(s as u32, &chunk);
            assert!((0..=chunk.len() as i64).contains(&n));
            if n == 0 {
                break;
            }
            total += n as u64;
            assert!(
                total <= window,
                "unacknowledged writes exceeded send window"
            );
        }
        bulk.push(s as u32);
        if total == before {
            assert!(
                total > 0,
                "send window blocked before any payload was queued"
            );
            return bulk;
        }
    }
    panic!("the send window never closed");
}

pub(super) fn server_primary_session(server: &WtEndpoint) -> u64 {
    let sess = server.sessions.values().next().unwrap();
    u64::from(sess.primary.stream().unwrap())
}

pub(super) fn has_pending_out(ep: &WtEndpoint) -> bool {
    ep.sessions.values().any(|s| !s.pending_out.is_empty())
}

impl WtEndpoint {
    #[cfg(test)]
    pub fn set_test_extra_settings(&mut self, pairs: Vec<(u64, u64)>) {
        self.test_extra_settings = pairs;
    }

    /// Test-only: write one varint-valued capsule on an established session's
    /// CONNECT stream. Returns false when the session does not resolve.
    #[cfg(test)]
    pub fn send_test_session_capsule(
        &mut self,
        conn_id: u32,
        session_id: u64,
        kind: u64,
        value: u64,
    ) -> bool {
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            return false;
        };
        let Some(sid) = self
            .sessions
            .get(&h)
            .and_then(|s| s.resolve_wt_session(session_id))
        else {
            return false;
        };
        let frame = crate::capsule::varint_capsule_data_frame(kind, value);
        self.write_protocol(h, sid, &frame, false);
        true
    }
}

/// A client/server pair built with these limits and `max_sessions` on both
/// ends, with the primary session established.
pub(super) fn establish_pair_with_limits(
    server_limits: WasmLimits,
    client_limits: WasmLimits,
    max_sessions: u64,
) -> (WtEndpoint, WtEndpoint, u32) {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let mut server =
        WtEndpoint::new_with_limits(Side::Server, saddr, caddr, server_limits).unwrap();
    let mut client =
        WtEndpoint::new_with_limits(Side::Client, caddr, saddr, client_limits).unwrap();
    server.set_wt_max_sessions(max_sessions);
    client.set_wt_max_sessions(max_sessions);
    let cid = client.connect("localhost") as u32;
    let mut established = false;
    for _ in 0..600 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = client.poll_event() {
            established |= matches!(ev, WtEvent::SessionEstablished { .. });
        }
        while server.poll_event().is_some() {}
        if established {
            break;
        }
        if !moved {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(established, "session must establish");
    (server, client, cid)
}

/// Do what the host does when the application takes its peer streams: resume
/// every stream the endpoint opened paused, so their bytes flow.
pub(super) fn accept_peer_streams(ep: &mut WtEndpoint) {
    let paused: Vec<u32> = ep.paused.iter().copied().collect();
    for handle in paused {
        ep.stream_resume(handle);
    }
}

/// The primary with its CONNECT stream, established fact and closed fact as
/// given; a test that walks those facts one at a time sets them through here.
pub(super) fn primary_state(
    connect: Option<PrimaryConnect>,
    established: bool,
    closed: bool,
) -> Primary {
    match (connect, established, closed) {
        (connect, established, true) => Primary::Closed {
            connect,
            established,
        },
        (Some(connect), true, false) => Primary::Live(connect),
        (Some(connect), false, false) => Primary::Pending(connect),
        (None, false, false) => Primary::Unopened,
        (None, true, false) => panic!("an established primary always has its CONNECT stream"),
    }
}

pub(super) fn set_established(primary: &mut Primary, established: bool) {
    *primary = primary_state(primary.connect(), established, primary.is_closed());
}

pub(super) fn set_closed(primary: &mut Primary, closed: bool) {
    *primary = primary_state(primary.connect(), primary.established(), closed);
}

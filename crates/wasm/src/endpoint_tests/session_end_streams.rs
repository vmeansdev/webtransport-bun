use super::*;

fn pump(client: &mut WtEndpoint, server: &mut WtEndpoint) {
    for _ in 0..6 {
        for _ in 0..40 {
            let x = relay_client_to_server(client, server);
            let y = relay_server_to_client(server, client);
            if !x && !y {
                break;
            }
        }
        let now = Instant::now();
        client.handle_timeout(now);
        server.handle_timeout(now);
    }
}

fn drain(ep: &mut WtEndpoint) -> Vec<WtEvent> {
    let mut out = Vec::new();
    while let Some(ev) = ep.poll_event() {
        out.push(ev);
    }
    out
}

fn stream_faults(events: &[WtEvent]) -> Vec<&WtEvent> {
    events
        .iter()
        .filter(|ev| {
            matches!(
                ev,
                WtEvent::StreamReset { .. } | WtEvent::StreamStopped { .. }
            )
        })
        .collect()
}

/// A bidi stream with a byte delivered each way, so both sides hold it.
fn pair_with_open_stream() -> (WtEndpoint, WtEndpoint, u32, u64) {
    let (mut server, mut client, cid) = establish_pair(2);
    let sid = u64::from(
        client
            .sessions
            .values()
            .next()
            .unwrap()
            .primary
            .stream()
            .unwrap(),
    );
    drain(&mut client);
    drain(&mut server);
    let s = client.open_stream(cid, sid, StreamKind::Bidi);
    assert!(s > 0);
    assert_eq!(client.stream_write(s as u32, b"ping"), 4);
    pump(&mut client, &mut server);
    let handle = drain(&mut server)
        .iter()
        .find_map(|ev| match ev {
            WtEvent::StreamOpened { stream, .. } => Some(*stream),
            _ => None,
        })
        .expect("the server accepted the stream");
    assert_eq!(server.stream_write(handle, b"pong"), 4);
    pump(&mut client, &mut server);
    drain(&mut client);
    (server, client, cid, sid)
}

fn assert_quiet_session_end(server: &mut WtEndpoint, client: &mut WtEndpoint) {
    pump(client, server);
    let sev = drain(server);
    let cev = drain(client);
    assert!(stream_faults(&sev).is_empty(), "server: {sev:?}");
    assert!(stream_faults(&cev).is_empty(), "client: {cev:?}");
    assert!(
        sev.iter()
            .any(|ev| matches!(ev, WtEvent::SessionClosed { .. }))
    );
    assert!(
        cev.iter()
            .any(|ev| matches!(ev, WtEvent::SessionClosed { .. }))
    );
    assert!(server.stream_index.is_empty(), "server kept the stream");
    assert!(client.stream_index.is_empty(), "client kept the stream");
}

#[test]
fn peer_stream_codes_are_classified() {
    use crate::wt_error::{WT_BUFFERED_STREAM_REJECTED, WT_SESSION_GONE, remap_application_error};
    assert_eq!(
        classify_peer_stream_code(remap_application_error(5)),
        Some(5)
    );
    assert_eq!(
        classify_peer_stream_code(remap_application_error(0)),
        Some(0)
    );
    assert_eq!(WT_SESSION_GONE, 0x170d_7b68);
    assert_eq!(WT_BUFFERED_STREAM_REJECTED, 0x3994_bd84);
    assert_eq!(classify_peer_stream_code(u64::from(WT_SESSION_GONE)), None);
    // Any other code passes through clamped, as native's peer_app_code does.
    assert_eq!(
        classify_peer_stream_code(u64::from(WT_BUFFERED_STREAM_REJECTED)),
        Some(WT_BUFFERED_STREAM_REJECTED)
    );
    assert_eq!(classify_peer_stream_code(0), Some(0));
    assert_eq!(classify_peer_stream_code(1 << 40), Some(u32::MAX));
}

#[test]
fn a_server_session_close_emits_no_stream_reset_or_stop_on_either_side() {
    let (mut server, mut client, _cid, sid) = pair_with_open_stream();
    let sconn = *server.id_to_handle.keys().next().unwrap();
    assert!(server.close_wt_session(sconn, sid, 7, b"bye"));
    assert_quiet_session_end(&mut server, &mut client);
}

#[test]
fn a_client_session_close_emits_no_stream_reset_or_stop_on_either_side() {
    let (mut server, mut client, cid, sid) = pair_with_open_stream();
    assert!(client.close_wt_session(cid, sid, 7, b"bye"));
    assert_quiet_session_end(&mut server, &mut client);
}

#[test]
fn an_over_cap_peer_stream_is_refused_with_application_code_0() {
    // One session per connection: no WT flow-control credit, so the
    // client may open the stream and the server's governor refuses it.
    let (mut server, mut client, cid) = establish_pair_with(1, |server, _| {
        server.governor = Governor::new(WasmLimits {
            max_streams_per_session_bidi: 0,
            ..WasmLimits::default()
        })
        .unwrap();
    });
    let sid = u64::from(
        client
            .sessions
            .values()
            .next()
            .unwrap()
            .primary
            .stream()
            .unwrap(),
    );
    drain(&mut client);
    drain(&mut server);
    let s = client.open_stream(cid, sid, StreamKind::Bidi);
    assert!(s > 0);
    assert_eq!(client.stream_write(s as u32, b"x"), 1);
    pump(&mut client, &mut server);
    let cev = drain(&mut client);
    assert!(
        cev.iter().any(|ev| matches!(
            ev,
            WtEvent::StreamStopped { stream, code: 0, .. } if *stream == s as u32
        )),
        "client: {cev:?}"
    );
    assert!(
        cev.iter().any(|ev| matches!(
            ev, WtEvent::StreamReset { stream, code: 0, .. } if *stream == s as u32
        )),
        "client: {cev:?}"
    );
    assert!(cev.iter().all(|ev| !matches!(
        ev,
        WtEvent::StreamReset { code, .. } | WtEvent::StreamStopped { code, .. } if *code != 0
    )));
}

/// A peer that stops our send half with WT_SESSION_GONE ended the stream's
/// session (§6), as a native peer does for a stream it never accepted: no
/// stop is surfaced, a write meanwhile fails with E_SESSION_CLOSED, and the
/// half is kept until our session ends with it. It used to be retired at
/// once, so the next write found an unknown stream (E_STREAM_RESET).
#[test]
fn a_session_gone_stop_fails_writes_with_session_closed_until_the_session_ends() {
    use super::stream_release::{conn, opened_handle, session};
    let (mut server, mut client, cid) = establish_pair(2);
    let (sconn, sid) = (conn(&server), session(&client));
    drain(&mut client);
    drain(&mut server);
    for bidi in [false, true] {
        let s = client.open_stream(cid, sid, StreamKind::from_bidi(bidi)) as u32;
        assert_eq!(client.stream_write(s, b"hi"), 2);
        pump(&mut client, &mut server);
        let h = opened_handle(&drain(&mut server));
        let (sh, quic_sid) = server.stream_index[&h];
        let gone = VarInt::from_u32(crate::wt_error::WT_SESSION_GONE);
        let conn = server.conns.get_mut(&sh).unwrap();
        conn.recv_stream(quic_sid).stop(gone).unwrap();
        pump(&mut client, &mut server);
        let cev = drain(&mut client);
        assert!(stream_faults(&cev).is_empty(), "bidi={bidi}: {cev:?}");
        assert_eq!(client.stream_write(s, b"more"), -1, "bidi={bidi}");
        let error = client.take_last_error().expect("orphaned stream error");
        assert_eq!(
            error.split(':').next(),
            Some("E_SESSION_CLOSED"),
            "bidi={bidi}"
        );
        assert!(client.stream_index.contains_key(&s), "bidi={bidi}");
        // The facade resets a half whose write failed; this one already is.
        let ch = *client.id_to_handle.get(&cid).unwrap();
        let resets = |ep: &WtEndpoint| ep.conns[&ch].stats().frame_tx.reset_stream;
        let before = resets(&client);
        client.stream_reset(s, 0);
        pump(&mut client, &mut server);
        assert_eq!(resets(&client), before, "bidi={bidi}");
    }
    assert!(server.close_wt_session(sconn, sid, 7, b"bye"));
    pump(&mut client, &mut server);
    assert!(
        drain(&mut client)
            .iter()
            .any(|ev| matches!(ev, WtEvent::SessionClosed { .. }))
    );
    assert!(client.stream_index.is_empty(), "{:?}", client.stream_index);
    assert!(client.half_done.is_empty(), "{:?}", client.half_done);
}

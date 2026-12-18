use super::stream_release::{assert_released, conn, drain, opened_handle, pump, session, settle};
use super::*;

/// Every application stream op on every half state, in an order that leaves
/// the send half last. quinn-proto asserts when asked for a half a uni stream
/// does not have; none of these may reach it.
fn poke(ep: &mut WtEndpoint, handle: u32) {
    let _ = ep.stream_write(handle, b"x");
    ep.stream_stop(handle, 5);
    ep.stream_reset(handle, 6);
    ep.stream_finish(handle);
    let _ = ep.stream_write(handle, b"y");
    ep.stream_pause(handle);
    ep.stream_resume(handle);
    ep.stream_stop(handle, 7);
}

/// The endpoint still opens, writes and delivers a fresh stream afterwards.
fn assert_usable(client: &mut WtEndpoint, server: &mut WtEndpoint, cid: u32) {
    let sid = session(client);
    drain(server);
    let s = client.open_stream(cid, sid, StreamKind::Bidi);
    assert!(s > 0, "{:?}", client.take_last_error());
    assert_eq!(client.stream_write(s as u32, b"alive"), 5);
    pump(client, server, 40);
    let events = drain(server);
    let handle = opened_handle(&events);
    server.stream_resume(handle);
    pump(client, server, 40);
    let payload: Vec<u8> = events
        .into_iter()
        .chain(drain(server))
        .filter_map(|ev| match ev {
            WtEvent::StreamData { stream, data, .. } if stream == handle => Some(data),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(payload, b"alive");
    server.stream_stop(handle, 0);
    server.stream_finish(handle);
    client.stream_finish(s as u32);
    settle(client, server);
    assert_released(server, handle);
}

fn assert_all_released(client: &mut WtEndpoint, server: &mut WtEndpoint, sconn: u32) {
    settle(client, server);
    assert!(server.stream_index.is_empty(), "{:?}", server.stream_index);
    assert!(server.half_done.is_empty(), "{:?}", server.half_done);
    assert!(server.stream_reservations.is_empty());
    assert_eq!(
        server.governor.snapshot(sconn, None).streams_active_global,
        0
    );
}

fn pair() -> (WtEndpoint, WtEndpoint, u32, u32, u64) {
    let (mut server, mut client, cid) = establish_pair(2);
    let (sconn, sid) = (conn(&server), session(&client));
    drain(&mut client);
    drain(&mut server);
    (server, client, cid, sconn, sid)
}

#[test]
fn a_self_opened_uni_stream_has_no_recv_half_to_stop() {
    let (mut server, mut client, cid, sconn, sid) = pair();
    let h = server.open_stream(sconn, sid, StreamKind::Uni) as u32;
    assert_eq!(server.stream_write(h, b"hi"), 2);
    server.stream_stop(h, 3);
    assert!(
        server.stream_index.contains_key(&h),
        "stopping the missing recv half must not release the live send half"
    );
    assert_eq!(server.stream_write(h, b"more"), 4);
    poke(&mut server, h);
    assert_all_released(&mut client, &mut server, sconn);
    assert_usable(&mut client, &mut server, cid);
}

#[test]
fn a_peer_opened_uni_stream_has_no_send_half_to_write_finish_or_reset() {
    let (mut server, mut client, cid, sconn, sid) = pair();
    let s = client.open_stream(cid, sid, StreamKind::Uni);
    assert_eq!(client.stream_write(s as u32, b"hi"), 2);
    pump(&mut client, &mut server, 40);
    let h = opened_handle(&drain(&mut server));
    assert_eq!(server.stream_write(h, b"x"), -1);
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_INVALID_ARGUMENT: stream has no send half")
    );
    server.stream_finish(h);
    server.stream_reset(h, 9);
    assert!(
        server.stream_index.contains_key(&h),
        "the live recv half keeps the stream"
    );
    poke(&mut server, h);
    assert_released(&server, h);
    client.stream_finish(s as u32);
    assert_all_released(&mut client, &mut server, sconn);
    assert_usable(&mut client, &mut server, cid);
}

#[test]
fn every_op_on_a_fresh_bidi_stream_in_both_directions_releases_it_once() {
    let (mut server, mut client, cid, sconn, sid) = pair();
    let local = server.open_stream(sconn, sid, StreamKind::Bidi) as u32;
    assert_eq!(server.stream_write(local, b"hi"), 2);
    let s = client.open_stream(cid, sid, StreamKind::Bidi);
    assert_eq!(client.stream_write(s as u32, b"hi"), 2);
    pump(&mut client, &mut server, 40);
    let peer = opened_handle(&drain(&mut server));
    poke(&mut server, local);
    poke(&mut server, peer);
    assert_released(&server, local);
    assert_released(&server, peer);
    client.stream_finish(s as u32);
    assert_all_released(&mut client, &mut server, sconn);
    assert_usable(&mut client, &mut server, cid);
}

#[test]
fn ops_after_the_recv_half_finished_or_the_send_half_ended_are_harmless() {
    let (mut server, mut client, cid, sconn, sid) = pair();
    let fin = client.open_stream(cid, sid, StreamKind::Bidi) as u32;
    let finished = client.open_stream(cid, sid, StreamKind::Bidi) as u32;
    let reset = client.open_stream(cid, sid, StreamKind::Bidi) as u32;
    for h in [fin, finished, reset] {
        assert_eq!(client.stream_write(h, b"x"), 1);
    }
    let fin_id = client.stream_index[&fin].1;
    client.stream_finish(fin);
    pump(&mut client, &mut server, 40);
    let opened: Vec<u32> = drain(&mut server)
        .iter()
        .filter_map(|ev| match ev {
            WtEvent::StreamOpened { stream, .. } => Some(*stream),
            _ => None,
        })
        .collect();
    assert_eq!(opened.len(), 3);
    // Delivery order does not identify which QUIC stream carried FIN.
    let ended = *opened
        .iter()
        .find(|h| server.stream_index[h].1 == fin_id)
        .unwrap();
    server.stream_resume(ended);
    pump(&mut client, &mut server, 40);
    assert_ne!(server.half_done[&ended] & HALF_RECV, 0);
    let others: Vec<_> = opened.iter().copied().filter(|h| *h != ended).collect();
    server.stream_finish(others[0]);
    server.stream_reset(others[1], 1);
    for h in &opened {
        poke(&mut server, *h);
        assert_released(&server, *h);
    }
    client.stream_finish(finished);
    client.stream_finish(reset);
    assert_all_released(&mut client, &mut server, sconn);
    assert_usable(&mut client, &mut server, cid);
}

#[test]
fn ops_after_the_peer_stopped_the_send_half_are_harmless() {
    let (mut server, mut client, cid, sconn, sid) = pair();
    let h = server.open_stream(sconn, sid, StreamKind::Bidi) as u32;
    assert_eq!(server.stream_write(h, b"hi"), 2);
    pump(&mut client, &mut server, 40);
    let peer = opened_handle(&drain(&mut client));
    client.stream_stop(peer, 4);
    settle(&mut client, &mut server);
    assert!(
        drain(&mut server)
            .iter()
            .any(|ev| matches!(ev, WtEvent::StreamStopped { stream, code: 4, .. } if *stream == h))
    );
    poke(&mut server, h);
    assert_released(&server, h);
    client.stream_finish(peer);
    assert_all_released(&mut client, &mut server, sconn);
    assert_usable(&mut client, &mut server, cid);
}

/// A peer's STOP_SENDING is answered with RESET_STREAM, uni and bidi alike:
/// quinn would otherwise keep the stopped send half, and the peer the stream
/// and its stream credit, until the connection closes.
#[test]
fn a_send_half_the_peer_stopped_is_reset() {
    let (mut server, mut client, cid, sconn, sid) = pair();
    for bidi in [false, true] {
        let h = server.open_stream(sconn, sid, StreamKind::from_bidi(bidi)) as u32;
        let (sh, qsid) = server.stream_index[&h];
        assert_eq!(server.stream_write(h, b"hi"), 2);
        pump(&mut client, &mut server, 40);
        let peer = opened_handle(&drain(&mut client));
        let ch = client.stream_index[&peer].0;
        client.stream_stop(peer, 4);
        settle(&mut client, &mut server);
        let sent = server
            .conns
            .get_mut(&sh)
            .unwrap()
            .send_stream(qsid)
            .write(b"x");
        assert_eq!(
            sent,
            Err(quinn_proto::WriteError::ClosedStream),
            "bidi {bidi}"
        );
        let peer_recv = client
            .conns
            .get_mut(&ch)
            .unwrap()
            .recv_stream(qsid)
            .received_reset();
        assert!(
            peer_recv.is_err(),
            "the peer still holds the stream (bidi {bidi})"
        );
        if bidi {
            client.stream_finish(peer);
        }
    }
    assert_all_released(&mut client, &mut server, sconn);
    assert_usable(&mut client, &mut server, cid);
}

#[test]
fn ops_on_streams_whose_header_is_still_queued_are_harmless() {
    let (mut server, mut client, cid, sconn, sid) = pair();
    let bulk = exhaust_send_window(&mut server, sconn);
    let uni = server.open_stream(sconn, sid, StreamKind::Uni) as u32;
    let bidi = server.open_stream(sconn, sid, StreamKind::Bidi) as u32;
    for handle in [uni, bidi] {
        let (conn, stream) = server.stream_index[&handle];
        assert!(!server.sessions[&conn].pending_out[&stream].buf.is_empty());
    }
    poke(&mut server, uni);
    poke(&mut server, bidi);
    assert_released(&server, uni);
    assert_released(&server, bidi);
    for h in bulk {
        server.stream_reset(h, 0);
    }
    assert_all_released(&mut client, &mut server, sconn);
    assert_usable(&mut client, &mut server, cid);
}

#[test]
fn ops_on_an_unknown_handle_change_nothing() {
    let (mut server, mut client, cid, sconn, _sid) = pair();
    poke(&mut server, 4242);
    assert_eq!(server.stream_write(4242, b"x"), -1);
    assert_eq!(
        server.take_last_error().as_deref(),
        Some("E_STREAM_RESET: unknown stream")
    );
    assert!(
        server.paused.is_empty(),
        "an unknown handle is never paused"
    );
    assert_all_released(&mut client, &mut server, sconn);
    assert_usable(&mut client, &mut server, cid);
}

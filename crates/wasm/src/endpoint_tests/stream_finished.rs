use super::stream_release::{assert_released, conn, drain, opened_handle, pump, session, settle};
use super::*;

fn finished(events: &[WtEvent], handle: u32) -> usize {
    events
        .iter()
        .filter(|ev| matches!(ev, WtEvent::StreamFinished { stream, .. } if *stream == handle))
        .count()
}

fn any_finished(events: &[WtEvent]) -> bool {
    events
        .iter()
        .any(|ev| matches!(ev, WtEvent::StreamFinished { .. }))
}

/// Throw away everything `ep` has to send: the peer never sees it.
fn lose_transmits(ep: &mut WtEndpoint) {
    let mut pkts = Vec::new();
    ep.poll_transmits(Instant::now(), &mut pkts);
}

/// Relay and run timers in real time (lost packets need a PTO to elapse)
/// until `done` holds for the events seen so far, for at most two seconds.
fn run_until(
    client: &mut WtEndpoint,
    server: &mut WtEndpoint,
    done: impl Fn(&[WtEvent], &[WtEvent]) -> bool,
) -> (Vec<WtEvent>, Vec<WtEvent>) {
    let (mut cev, mut sev) = (Vec::new(), Vec::new());
    for _ in 0..200 {
        pump(client, server, 20);
        cev.extend(drain(client));
        sev.extend(drain(server));
        if done(&cev, &sev) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        let now = Instant::now();
        client.handle_timeout(now);
        server.handle_timeout(now);
    }
    (cev, sev)
}

#[test]
fn a_finished_send_half_is_reported_once_after_the_peer_acks_it() {
    let (mut server, mut client, cid) = establish_pair(2);
    let (sconn, sid) = (conn(&server), session(&client));
    drain(&mut client);
    drain(&mut server);
    let uni = client.open_stream(cid, sid, StreamKind::Uni) as u32;
    let bidi = client.open_stream(cid, sid, StreamKind::Bidi) as u32;
    let server_uni = server.open_stream(sconn, sid, StreamKind::Uni) as u32;
    for h in [uni, bidi] {
        assert_eq!(client.stream_write(h, b"payload"), 7);
        client.stream_finish(h);
    }
    assert_eq!(server.stream_write(server_uni, b"payload"), 7);
    server.stream_finish(server_uni);

    // Nothing is acknowledged yet: the halves stay indexed and hold their slot.
    assert!(!any_finished(&drain(&mut client)));
    assert!(!any_finished(&drain(&mut server)));
    for h in [uni, bidi] {
        assert!(client.stream_index.contains_key(&h));
        assert!(client.stream_reservations.contains_key(&h));
    }
    assert!(server.stream_index.contains_key(&server_uni));
    assert!(server.stream_reservations.contains_key(&server_uni));

    // The peer received everything, but its ACK (and its own stream) is lost.
    relay_client_to_server(&mut client, &mut server);
    lose_transmits(&mut server);
    assert!(!any_finished(&drain(&mut client)));
    assert!(client.stream_index.contains_key(&uni));

    let (cev, sev) = run_until(&mut client, &mut server, |c, s| {
        finished(c, uni) > 0 && finished(c, bidi) > 0 && finished(s, server_uni) > 0
    });
    assert_eq!(finished(&cev, uni), 1, "{cev:?}");
    assert_eq!(finished(&cev, bidi), 1, "{cev:?}");
    assert_eq!(finished(&sev, server_uni), 1, "{sev:?}");
    assert_released(&client, uni);
    assert_released(&server, server_uni);
    // The bidi stream's receive half is still open.
    assert!(client.stream_index.contains_key(&bidi));

    settle(&mut client, &mut server);
    assert!(!any_finished(&drain(&mut client)), "reported once");
    assert!(!any_finished(&drain(&mut server)), "reported once");
}

#[test]
fn a_bidi_stream_is_released_when_its_finished_half_is_acked_last() {
    let (mut server, mut client, cid) = establish_pair(2);
    let sid = session(&client);
    drain(&mut client);
    drain(&mut server);
    let s = client.open_stream(cid, sid, StreamKind::Bidi) as u32;
    assert_eq!(client.stream_write(s, b"ping"), 4);
    pump(&mut client, &mut server, 40);
    let peer = opened_handle(&drain(&mut server));
    server.stream_finish(peer);
    settle(&mut client, &mut server);
    assert!(
        drain(&mut client)
            .iter()
            .any(|ev| matches!(ev, WtEvent::StreamData { fin: true, .. }))
    );
    assert!(client.stream_index.contains_key(&s), "send half still open");

    client.stream_finish(s);
    settle(&mut client, &mut server);
    assert_eq!(finished(&drain(&mut client), s), 1);
    assert_released(&client, s);
    assert!(client.stream_reservations.is_empty());
}

#[test]
fn a_send_half_reset_after_finish_is_never_reported_finished() {
    let (mut server, mut client, cid) = establish_pair(2);
    let sid = session(&client);
    drain(&mut client);
    drain(&mut server);
    let s = client.open_stream(cid, sid, StreamKind::Uni) as u32;
    assert_eq!(client.stream_write(s, b"doomed"), 6);
    client.stream_finish(s);
    client.stream_reset(s, 9);
    assert_released(&client, s);

    settle(&mut client, &mut server);
    assert!(!any_finished(&drain(&mut client)));
}

#[test]
fn a_send_half_stopped_before_its_fin_is_acked_is_never_reported_finished() {
    let (mut server, mut client, cid) = establish_pair(2);
    let sid = session(&client);
    drain(&mut client);
    drain(&mut server);
    let s = client.open_stream(cid, sid, StreamKind::Uni) as u32;
    assert_eq!(client.stream_write(s, b"head"), 4);
    pump(&mut client, &mut server, 40);
    let peer = opened_handle(&drain(&mut server));

    assert_eq!(client.stream_write(s, b"tail"), 4);
    client.stream_finish(s);
    lose_transmits(&mut client);
    server.stream_stop(peer, 5);
    relay_server_to_client(&mut server, &mut client);
    let cev = drain(&mut client);
    assert!(
        cev.iter().any(|ev| matches!(
            ev,
            WtEvent::StreamStopped { stream, code: 5, .. } if *stream == s
        )),
        "{cev:?}"
    );
    assert_released(&client, s);

    settle(&mut client, &mut server);
    assert!(!any_finished(&cev));
    assert!(!any_finished(&drain(&mut client)));
}

#[test]
fn a_send_half_whose_session_ends_first_is_never_reported_finished() {
    let (mut server, mut client, cid) = establish_pair(2);
    let sid = session(&client);
    drain(&mut client);
    drain(&mut server);
    let s = client.open_stream(cid, sid, StreamKind::Uni) as u32;
    assert_eq!(client.stream_write(s, b"late"), 4);
    client.stream_finish(s);
    assert!(client.close_wt_session(cid, sid, 0, b""));
    assert_released(&client, s);

    settle(&mut client, &mut server);
    assert!(!any_finished(&drain(&mut client)));
    assert!(!any_finished(&drain(&mut server)));
}

#[test]
fn connect_streams_raise_no_finished_event() {
    let (mut server, mut client, cid) = establish_pair(2);
    let sid = session(&client);
    let mut events = drain(&mut client);
    events.extend(drain(&mut server));
    assert!(client.close_wt_session(cid, sid, 0, b"bye"));
    settle(&mut client, &mut server);
    events.extend(drain(&mut client));
    events.extend(drain(&mut server));
    assert!(!any_finished(&events), "{events:?}");
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, WtEvent::SessionClosed { .. }))
    );
}

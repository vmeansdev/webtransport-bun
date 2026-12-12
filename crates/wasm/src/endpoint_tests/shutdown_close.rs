use super::stream_release::{conn, drain};
use super::*;

fn lose_transmits(ep: &mut WtEndpoint) {
    let mut pkts = Vec::new();
    ep.poll_transmits(Instant::now(), &mut pkts);
}

fn client_saw_close(events: &[WtEvent]) -> bool {
    events.iter().any(|ev| {
        matches!(
            ev,
            WtEvent::ConnectionClosed { .. } | WtEvent::SessionClosed { .. }
        )
    })
}

#[test]
fn close_all_sends_the_connection_close_while_stream_data_waits_on_congestion() {
    let (mut server, mut client, _cid) = establish_pair(2);
    drain(&mut client);
    drain(&mut server);
    let sconn = conn(&server);
    exhaust_send_window(&mut server, sconn);
    // What went out fills the congestion window and is never acknowledged;
    // the rest of the stream data stays queued.
    lose_transmits(&mut server);

    server.close_all(0, b"endpoint closed", Instant::now());
    relay_server_to_client(&mut server, &mut client);
    assert!(
        client_saw_close(&drain(&mut client)),
        "the client must receive the CONNECTION_CLOSE"
    );
}

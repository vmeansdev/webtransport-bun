use super::stream_release::{conn, drain};
use super::*;

fn lose_transmits(ep: &mut WtEndpoint) {
    let mut pkts = Vec::new();
    ep.poll_transmits(Instant::now(), &mut pkts);
}

#[test]
fn close_all_sends_the_connection_close_while_stream_data_waits_on_congestion() {
    let (mut server, mut client, cid) = establish_pair(2);
    drain(&mut client);
    drain(&mut server);
    let sconn = conn(&server);
    exhaust_send_window(&mut server, sconn);
    // What went out fills the congestion window and is never acknowledged;
    // the rest of the stream data stays queued.
    lose_transmits(&mut server);

    server.close_all(73, b"endpoint closed", Instant::now());
    relay_server_to_client(&mut server, &mut client);
    assert!(
        drain(&mut client).iter().any(|event| matches!(
            event,
            WtEvent::ConnectionClosed { conn, code: 73, .. } if *conn == cid
        )),
        "the client must receive the CONNECTION_CLOSE"
    );
}

use super::*;

use std::time::Duration;

/// Relay both ways, each side accepting the peer streams it was offered.
fn pump(a: &mut WtEndpoint, b: &mut WtEndpoint, rounds: usize) {
    for _ in 0..rounds {
        let x = relay_client_to_server(a, b);
        accept_peer_streams(b);
        let y = relay_server_to_client(b, a);
        accept_peer_streams(a);
        if !x && !y {
            break;
        }
    }
}

fn drain(ep: &mut WtEndpoint) -> Vec<WtEvent> {
    let mut out = Vec::new();
    while let Some(ev) = ep.poll_event() {
        out.push(ev);
    }
    out
}

fn primary_id(ep: &WtEndpoint) -> u64 {
    u64::from(
        ep.sessions
            .values()
            .next()
            .unwrap()
            .primary
            .stream()
            .unwrap(),
    )
}

fn only_conn(ep: &WtEndpoint) -> u32 {
    *ep.id_to_handle.keys().next().unwrap()
}

fn session_closed_count(events: &[WtEvent]) -> usize {
    events
        .iter()
        .filter(|ev| matches!(ev, WtEvent::SessionClosed { .. }))
        .count()
}

/// Open a secondary session from the client and settle the handshake.
/// Returns (session id, server-side connection id).
fn open_session(client: &mut WtEndpoint, server: &mut WtEndpoint, cid: u32) -> (u64, u32) {
    let sid = client.open_wt_session(cid);
    assert!(sid > 0, "open_wt_session: {:?}", client.take_last_error());
    pump(client, server, 40);
    let established = drain(client)
        .iter()
        .any(|ev| matches!(ev, WtEvent::SessionEstablished { session_id, .. } if *session_id == sid as u64));
    assert!(established, "client session {sid} established");
    let sconn = drain(server)
        .into_iter()
        .find_map(|ev| match ev {
            WtEvent::SessionEstablished { conn, session_id } if session_id == sid as u64 => {
                Some(conn)
            }
            _ => None,
        })
        .expect("server accepted the session");
    (sid as u64, sconn)
}

const CAP_MAX_DATA: u64 = 0x190B_4D3D;

const CAP_MAX_STREAMS_BIDI: u64 = 0x190B_4D3F;

const CAP_MAX_STREAMS_UNI: u64 = 0x190B_4D40;

/// What a peer with default limits leaves in a session's send flow: a window
/// of 200 streams per type and the maximum data limit.
const GRANTED: (Option<u64>, Option<u64>, Option<u64>) =
    (Some(200), Some(200), Some((1 << 62) - 1));

fn limits(flow: &crate::flow_control::SendFlow) -> (Option<u64>, Option<u64>, Option<u64>) {
    (
        flow.streams_bidi_limit(),
        flow.streams_uni_limit(),
        flow.data_limit(),
    )
}

fn flow_records(ep: &WtEndpoint) -> usize {
    ep.sessions.values().map(|s| s.flow.len()).sum()
}

const D13: u64 = 0x14e9_cd29;

fn multi_session_settings() -> Vec<(u64, u64)> {
    vec![
        (D13, 2),
        (h3::setting::WT_INITIAL_MAX_STREAMS_UNI, 3),
        (h3::setting::WT_INITIAL_MAX_STREAMS_BIDI, 2),
        (h3::setting::WT_INITIAL_MAX_DATA, 1000),
    ]
}

const LIMIT_ERROR: &str = "E_LIMIT_EXCEEDED: WebTransport stream limit reached";

fn flow_of(server: &WtEndpoint, session: u64) -> &crate::flow_control::SendFlow {
    let s = server.sessions.values().next().unwrap();
    &s.flow[&s.resolve_wt_session(session).unwrap()]
}

#[path = "session_lifecycle/closing.rs"]
mod closing;

#[path = "session_lifecycle/flow_limits.rs"]
mod flow_limits;

#[path = "session_lifecycle/flow_grants.rs"]
mod flow_grants;

use super::*;

fn without_quic_datagrams(ep: &mut WtEndpoint) {
    let mut transport = ep.transport_settings.build(ep.wt_max_sessions);
    Arc::get_mut(&mut transport)
        .expect("fresh transport config")
        .datagram_receive_buffer_size(None);
    match &mut ep.quic_config {
        QuicConfig::Server(server_config) => {
            server_config.transport = transport;
            ep.inner
                .set_server_config(Some(Arc::new(server_config.clone())));
        }
        QuicConfig::Client(client_config) => {
            client_config.transport_config(transport);
        }
    }
}

#[test]
fn a_send_to_a_peer_without_quic_datagrams_reports_a_closed_session() {
    let (_server, mut client, cid) =
        establish_pair_with(1, |server, _| without_quic_datagrams(server));
    assert!(!client.send_datagram(cid, 0, b"hi"));
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_SESSION_CLOSED: peer does not support datagrams"),
        "a connection without QUIC datagrams must not read as a full queue"
    );
}

#[test]
fn a_send_with_quic_datagrams_disabled_locally_reports_an_engine_fault() {
    let (_server, mut client, cid) =
        establish_pair_with(1, |_, client| without_quic_datagrams(client));
    assert!(!client.send_datagram(cid, 0, b"hi"));
    assert_eq!(
        client.take_last_error().as_deref(),
        Some("E_INTERNAL: datagrams are disabled locally"),
        "only an engine misconfiguration disables datagrams locally"
    );
}

/// Both ends use the engine's own transport here, so this is also what
/// keeps the `Disabled` arm unreachable outside a misconfiguration.
#[test]
fn a_send_with_quic_datagrams_on_both_sides_is_not_refused() {
    let (_server, mut client, cid) = establish_pair(1);
    assert!(client.send_datagram(cid, 0, b"hi"));
    assert_eq!(client.take_last_error(), None);
}

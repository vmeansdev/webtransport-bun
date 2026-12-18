use super::*;

#[test]
fn quic_stream_concurrency_is_natives_per_session_limit_for_each_session() {
    use super::quic_stream_concurrency;
    assert_eq!(quic_stream_concurrency(200, 1).into_inner(), 216);
    assert_eq!(quic_stream_concurrency(200, 2).into_inner(), 432);
    assert_eq!(quic_stream_concurrency(0, 1).into_inner(), 16);
    assert_eq!(quic_stream_concurrency(0, 3).into_inner(), 48);
    assert_eq!(quic_stream_concurrency(65_536, 1).into_inner(), 65_552);
    assert_eq!(quic_stream_concurrency(65_536, 256).into_inner(), 65_552);
    assert_eq!(quic_stream_concurrency(usize::MAX, 2).into_inner(), 65_552);
}

#[test]
fn quic_lets_each_peer_open_natives_stream_limit_per_session() {
    for (bidi, uni, sessions) in [(2, 5, 1), (2, 5, 2), (200, 200, 2)] {
        let limits = WasmLimits {
            max_streams_per_session_bidi: bidi,
            max_streams_per_session_uni: uni,
            ..WasmLimits::default()
        };
        let (server, client, _) = establish_pair_with_limits(limits.clone(), limits, sessions);
        for endpoint in [&server, &client] {
            let conn = endpoint.conns.values().next().unwrap();
            assert_eq!(
                conn.max_concurrent_streams(Dir::Bi),
                (bidi as u64 + 16) * sessions
            );
            assert_eq!(
                conn.max_concurrent_streams(Dir::Uni),
                (uni as u64 + 16) * sessions
            );
        }
    }
}

#[test]
fn a_session_opens_streams_up_to_its_cap_past_quinns_default_of_100() {
    let (mut server, mut client, cid) =
        establish_pair_with_limits(WasmLimits::default(), WasmLimits::default(), 1);
    let session = u64::from(
        client
            .sessions
            .values()
            .next()
            .unwrap()
            .primary
            .stream()
            .unwrap(),
    );
    for i in 0..150 {
        let s = client.open_stream(cid, session, StreamKind::Bidi);
        assert!(s > 0, "stream {i}: {:?}", client.take_last_error());
        assert_eq!(client.stream_write(s as u32, b"x"), 1);
    }
    let mut opened = 0;
    for _ in 0..200 {
        let moved = relay_client_to_server(&mut client, &mut server)
            | relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            opened += usize::from(matches!(ev, WtEvent::StreamOpened { .. }));
        }
        while client.poll_event().is_some() {}
        if !moved {
            break;
        }
    }
    assert_eq!(opened, 150);
}

#[test]
fn quic_windows_follow_the_byte_budgets_as_on_native() {
    let per_stream = 64 * 1024;
    let limits = WasmLimits {
        max_queued_bytes_per_stream: per_stream,
        ..WasmLimits::default()
    };
    for sessions in [1, 2] {
        let (mut server, mut client, cid) =
            establish_pair_with_limits(limits.clone(), WasmLimits::default(), sessions);
        let session = u64::from(
            client
                .sessions
                .values()
                .next()
                .unwrap()
                .primary
                .stream()
                .unwrap(),
        );
        let s = client.open_stream(cid, session, StreamKind::Uni) as u32;
        let mut written = 0;
        let mut drive = |server: &mut WtEndpoint, client: &mut WtEndpoint| {
            for _ in 0..400 {
                written += client.stream_write(s, &[7u8; 16 * 1024]).max(0) as usize;
                let moved =
                    relay_client_to_server(client, server) | relay_server_to_client(server, client);
                while client.poll_event().is_some() {}
                if !moved {
                    let now = Instant::now();
                    server.handle_timeout(now);
                    client.handle_timeout(now);
                }
            }
            written
        };
        // Not accepted yet: the bytes wait in the server's QUIC window, one
        // stream budget, and nothing is charged, as on native.
        let unaccepted = drive(&mut server, &mut client);
        assert!(
            unaccepted >= per_stream - 16 * 1024,
            "{sessions}: {unaccepted}"
        );
        assert!(
            unaccepted <= per_stream + 16 * 1024,
            "{sessions}: {unaccepted}"
        );
        assert_eq!(server.governor.snapshot(0, None).queued_bytes_global, 0);
        // Accepted but never read: the server takes one stream budget into
        // its event queue and its QUIC window holds one more.
        accept_peer_streams(&mut server);
        let accepted = drive(&mut server, &mut client);
        assert!(
            accepted > unaccepted,
            "{sessions}: no credit returned after acceptance"
        );
        assert!(accepted >= per_stream, "{sessions}: {accepted}");
        let charged = server.governor.snapshot(0, None).queued_bytes_global;
        assert!((1..=per_stream).contains(&charged), "{sessions}: {charged}");
        assert!(
            accepted <= 2 * per_stream + 16 * 1024,
            "{sessions}: {accepted}"
        );
    }
}

#[test]
fn every_client_config_applies_the_transport_derived_from_its_limits() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let limits = WasmLimits {
        max_streams_per_session_bidi: 3,
        max_streams_per_session_uni: 5,
        ..WasmLimits::default()
    };
    let rates = WasmRateLimits::default();
    let accept_any = |enable_0rtt, share| {
        WtEndpoint::with_options(
            Side::Client,
            caddr,
            saddr,
            EndpointOptions {
                limits: limits.clone(),
                rate_limits: rates.clone(),
                enable_0rtt,
                share_process_0rtt_ticket_store: share,
                ..EndpointOptions::default()
            },
        )
    };
    let pinned = |enable_0rtt, share| {
        WtEndpoint::new_client_pinned_with_options(
            saddr,
            vec![[7u8; 32]],
            EndpointOptions {
                limits: limits.clone(),
                rate_limits: rates.clone(),
                enable_0rtt,
                share_process_0rtt_ticket_store: share,
                ..EndpointOptions::default()
            },
        )
    };
    type Build<'a> = Box<dyn Fn() -> Result<WtEndpoint, String> + 'a>;
    let clients: [(&str, Build); 5] = [
        ("accept-any", Box::new(|| accept_any(false, false))),
        ("accept-any 0-RTT", Box::new(|| accept_any(true, false))),
        (
            "accept-any shared 0-RTT",
            Box::new(|| accept_any(true, true)),
        ),
        ("pinned", Box::new(|| pinned(false, false))),
        ("pinned shared 0-RTT", Box::new(|| pinned(true, true))),
    ];
    for (name, build) in &clients {
        for sessions in [1u64, 2] {
            let mut client = build().unwrap();
            client.set_wt_max_sessions(sessions);
            assert!(client.connect("localhost") > 0, "{name}: connect");
            let conn = client.conns.values().next().unwrap();
            assert_eq!(
                (
                    conn.max_concurrent_streams(Dir::Bi),
                    conn.max_concurrent_streams(Dir::Uni)
                ),
                ((3 + 16) * sessions, (5 + 16) * sessions),
                "{name}, {sessions} session(s)"
            );
        }
    }
}

/// A server's `idleTimeoutMs` ends a healthy session that has gone quiet, as on
/// native: the server sends no keep-alives of its own (SPEC: server keep-alive
/// is off unless set), so only the client's, paced by the client's own idle
/// timeout, can hold the connection open.
#[test]
fn a_server_idle_timeout_closes_a_quiet_session_whose_client_pings_slower() {
    use std::time::Duration;
    let server_limits = WasmLimits {
        idle_timeout_ms: 1_500,
        handshake_timeout_ms: 1_000,
        ..WasmLimits::default()
    };
    // Idle time can start during the handshake. Bracket setup so that
    // scheduler delays during it cannot make a correct timeout look early.
    let before_handshake = Instant::now();
    let (mut server, mut client, _cid) =
        establish_pair_with_limits(server_limits, WasmLimits::default(), 2);
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let t0 = Instant::now();
    let mut closed_at = None;
    for step in 1..=200u64 {
        let now = t0 + Duration::from_millis(step * 50);
        client.handle_timeout(now);
        server.handle_timeout(now);
        for _ in 0..8 {
            let mut out = Vec::new();
            client.poll_transmits(now, &mut out);
            let mut moved = !out.is_empty();
            for (p, _) in out {
                server.recv(now, caddr, &p);
            }
            let mut out = Vec::new();
            server.poll_transmits(now, &mut out);
            moved |= !out.is_empty();
            for (p, _) in out {
                client.recv(now, saddr, &p);
            }
            if !moved {
                break;
            }
        }
        while let Some(ev) = server.poll_event() {
            if let WtEvent::ConnectionClosed { code, detail, .. } = ev {
                assert_eq!(code, 3990);
                assert_eq!(detail, "E_SESSION_IDLE_TIMEOUT");
                assert!(now - before_handshake >= Duration::from_millis(1_500));
                assert!(closed_at.replace(now - t0).is_none(), "duplicate close");
            }
        }
        while client.poll_event().is_some() {}
        if closed_at.is_some() {
            break;
        }
    }
    let closed_at = closed_at.expect("the server kept a quiet session open past 10 s");
    assert!(
        closed_at <= Duration::from_millis(2_000),
        "closed after {closed_at:?}, not at the 1.5 s idle timeout"
    );
}

#[test]
fn every_packet_of_one_drain_leaves_as_its_own_datagram() {
    let (_server, mut client, cid) = establish_pair(1);
    let session = u64::from(
        client
            .sessions
            .values()
            .next()
            .unwrap()
            .primary
            .stream()
            .unwrap(),
    );
    let s = client.open_stream(cid, session, StreamKind::Uni);
    assert!(s > 0, "{:?}", client.take_last_error());
    assert_eq!(client.stream_write(s as u32, &[7; 6000]), 6000);
    let mut out = Vec::new();
    client.poll_transmits(Instant::now(), &mut out);
    assert!(out.len() >= 3, "6000 bytes left in {} datagrams", out.len());
    // A scratch left dirty between polls would carry each packet into the
    // next datagram as its prefix.
    for pair in out.windows(2) {
        assert!(
            !pair[1].0.starts_with(&pair[0].0),
            "a datagram carried the packet before it"
        );
    }
}

#[test]
fn polling_transmits_reuses_the_endpoint_scratch() {
    let (_server, mut client, _cid) = establish_pair(1);
    // Sized past any MTU, so a correct drain never needs to grow it.
    client.transmit_scratch.reserve(1 << 16);
    let before = client.transmit_scratch.as_ptr();
    let mut out = Vec::new();
    for _ in 0..3 {
        client.poll_transmits(Instant::now(), &mut out);
    }
    assert_eq!(
        client.transmit_scratch.as_ptr(),
        before,
        "a poll replaced the transmit scratch"
    );
}

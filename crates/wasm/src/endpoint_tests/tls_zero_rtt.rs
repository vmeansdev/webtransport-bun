use super::*;

fn sni_names(ep: &WtEndpoint) -> Vec<String> {
    let snap: serde_json::Value =
        serde_json::from_str(&ep.tls_snapshot_json()).expect("snapshot json");
    snap["sniServerNames"]
        .as_array()
        .expect("sniServerNames array")
        .iter()
        .map(|v| v.as_str().expect("name").to_string())
        .collect()
}

#[test]
fn tls_snapshot_and_update_tls_rotate_default_cert_and_sni_map() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, original_hash) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");

    // A generated-cert server always carries a live resolver; snapshot must
    // reflect the initial default cert with no SNI entries configured.
    let snapshot: serde_json::Value =
        serde_json::from_str(&server.tls_snapshot_json()).expect("initial snapshot json");
    assert_eq!(snapshot["defaultCertPresent"], true);
    assert_eq!(snapshot["unknownSniPolicy"], "reject");
    assert_eq!(snapshot["sniServerNames"], serde_json::json!([]));
    assert_eq!(
        snapshot["defaultCertHashBase64"].as_str(),
        Some(original_hash.as_str())
    );

    // A malformed rotation payload fails closed with a stable
    // E_INVALID_ARGUMENT error and leaves the previous resolver state untouched.
    let bad = server.update_tls_json("{not-json");
    let bad_result: serde_json::Value = serde_json::from_str(&bad).expect("bad result json");
    assert!(
        bad_result["error"]
            .as_str()
            .expect("error string")
            .starts_with("E_INVALID_ARGUMENT:")
    );

    let after_bad: serde_json::Value = serde_json::from_str(&server.tls_snapshot_json()).unwrap();
    assert_eq!(after_bad, snapshot);

    // Rotating the default cert returns the new pin hash, and it must differ
    // from the original so pin clients can detect the change.
    let rotated_common_name = "rotated.test";
    let rotated = crate::cert::generate(rotated_common_name, 14, now_unix).expect("rotated cert");
    let rotated_hash = crate::cert::sha256_base64(&rotated.cert_der);
    assert_ne!(rotated_hash, original_hash);
    let update_json = serde_json::json!({
        "certPem": rotated.cert_pem,
        "keyPem": rotated.key_pem,
        "sni": [
            {
                "serverName": "sni.example",
                "certPem": rotated.cert_pem,
                "keyPem": rotated.key_pem,
            }
        ],
        "unknownSniPolicy": "default",
    })
    .to_string();
    let result: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&update_json)).expect("update result json");
    assert_eq!(result["ok"], true);
    assert_eq!(
        result["defaultCertHashBase64"].as_str(),
        Some(rotated_hash.as_str())
    );

    let snapshot_after: serde_json::Value =
        serde_json::from_str(&server.tls_snapshot_json()).expect("post-rotate snapshot json");
    assert_eq!(snapshot_after["unknownSniPolicy"], "default");
    assert_eq!(
        snapshot_after["sniServerNames"],
        serde_json::json!(["sni.example"])
    );
    assert_eq!(
        snapshot_after["defaultCertHashBase64"].as_str(),
        Some(rotated_hash.as_str())
    );

    // A rotation payload with an invalid PEM fails closed instead of silently
    // leaving the resolver half-updated.
    let invalid = serde_json::json!({ "certPem": "not-a-cert", "keyPem": "not-a-key" }).to_string();
    let invalid_result: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&invalid)).expect("invalid result json");
    assert!(
        invalid_result["error"]
            .as_str()
            .expect("error string")
            .starts_with("E_TLS:")
    );
    // Resolver state from the successful rotation above must be unaffected.
    let snapshot_unchanged: serde_json::Value =
        serde_json::from_str(&server.tls_snapshot_json()).expect("unchanged snapshot json");
    assert_eq!(snapshot_unchanged, snapshot_after);
}

#[test]
fn update_tls_upserts_and_removes_sni_entries_without_replacing_the_map() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, original_hash) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");

    let a = crate::cert::generate("a.example", 14, now_unix).expect("a cert");
    let b = crate::cert::generate("b.example", 14, now_unix).expect("b cert");
    let a2 = crate::cert::generate("a.example", 14, now_unix - 1).expect("a2 cert");

    // Two independent upserts accumulate; neither wipes the other.
    for (name, generated) in [("a.example", &a), ("b.example", &b)] {
        let payload = serde_json::json!({
            "sniUpsert": [{
                "serverName": name,
                "certPem": generated.cert_pem,
                "keyPem": generated.key_pem,
            }]
        })
        .to_string();
        let res: serde_json::Value =
            serde_json::from_str(&server.update_tls_json(&payload)).expect("upsert result");
        assert_eq!(res["ok"], true);
        assert_eq!(res["sniUpserted"], 1);
    }
    assert_eq!(sni_names(&server), vec!["a.example", "b.example"]);
    // The default cert is untouched by SNI-only edits.
    let snap: serde_json::Value =
        serde_json::from_str(&server.tls_snapshot_json()).expect("snapshot json");
    assert_eq!(
        snap["defaultCertHashBase64"].as_str(),
        Some(original_hash.as_str())
    );

    // Re-upserting an existing name replaces in place: same order, no duplicate.
    let payload = serde_json::json!({
        "sniUpsert": [{
            "serverName": "A.Example",
            "certPem": a2.cert_pem,
            "keyPem": a2.key_pem,
        }]
    })
    .to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("replace result");
    assert_eq!(res["ok"], true);
    assert_eq!(sni_names(&server), vec!["a.example", "b.example"]);

    // Removal is case-insensitive and reports how many entries went. An
    // unknown name is refused instead (covered by its own test).
    let payload = serde_json::json!({ "sniRemove": ["A.EXAMPLE"] }).to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("remove result");
    assert_eq!(res["ok"], true);
    assert_eq!(res["sniRemoved"], 1);
    assert_eq!(sni_names(&server), vec!["b.example"]);

    // A bad PEM in the batch leaves the live map untouched (validate-then-apply).
    let payload = serde_json::json!({
        "sniRemove": ["b.example"],
        "sniUpsert": [{
            "serverName": "c.example",
            "certPem": "not-a-cert",
            "keyPem": "not-a-key",
        }]
    })
    .to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("invalid batch result");
    assert!(res["error"].as_str().expect("error").starts_with("E_TLS:"));
    assert_eq!(sni_names(&server), vec!["b.example"]);

    // Malformed removal payloads are rejected rather than silently ignored.
    for bad in [
        serde_json::json!({ "sniRemove": "b.example" }),
        serde_json::json!({ "sniRemove": [1] }),
        serde_json::json!({ "sniUpsert": [{ "serverName": "", "certPem": a.cert_pem, "keyPem": a.key_pem }] }),
        serde_json::json!({ "unknownSniPolicy": "bogus" }),
        serde_json::json!({ "certPem": a.cert_pem }),
        serde_json::json!({ "keyPem": a.key_pem }),
    ] {
        let res: serde_json::Value =
            serde_json::from_str(&server.update_tls_json(&bad.to_string())).expect("bad result");
        assert!(
            res["error"]
                .as_str()
                .expect("error")
                .starts_with("E_INVALID_ARGUMENT:"),
            "{res}"
        );
    }
    assert_eq!(sni_names(&server), vec!["b.example"]);
}

#[test]
fn update_tls_rejects_sni_batches_that_would_exceed_the_entry_cap() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, _) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");

    let generated = crate::cert::generate("cap.example", 14, now_unix).expect("cap cert");
    // Seed the map to exactly the cap via whole-map replacement.
    let full: Vec<serde_json::Value> = (0..1024)
        .map(|i| {
            serde_json::json!({
                "serverName": format!("host{i}.example"),
                "certPem": generated.cert_pem,
                "keyPem": generated.key_pem,
            })
        })
        .collect();
    let res: serde_json::Value = serde_json::from_str(
        &server.update_tls_json(&serde_json::json!({ "sni": full }).to_string()),
    )
    .expect("seed result");
    assert_eq!(res["ok"], true);

    let mut expected = (0..1024)
        .map(|i| format!("host{i}.example"))
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(sni_names(&server), expected);

    // One more distinct name would overflow the cap.
    let payload = serde_json::json!({
        "sniUpsert": [{
            "serverName": "overflow.example",
            "certPem": generated.cert_pem,
            "keyPem": generated.key_pem,
        }]
    })
    .to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("overflow result");
    assert!(
        res["error"]
            .as_str()
            .expect("error")
            .starts_with("E_LIMIT_EXCEEDED:")
    );

    assert_eq!(sni_names(&server), expected);

    // Replacing an existing name stays at the cap and is allowed.
    let payload = serde_json::json!({
        "sniUpsert": [{
            "serverName": "host0.example",
            "certPem": generated.cert_pem,
            "keyPem": generated.key_pem,
        }]
    })
    .to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("in-place result");
    assert_eq!(res["ok"], true);

    assert_eq!(sni_names(&server), expected);

    // Removing one first makes room for a new name in the same batch.
    let payload = serde_json::json!({
        "sniRemove": ["host1.example"],
        "sniUpsert": [{
            "serverName": "overflow.example",
            "certPem": generated.cert_pem,
            "keyPem": generated.key_pem,
        }]
    })
    .to_string();
    let res: serde_json::Value =
        serde_json::from_str(&server.update_tls_json(&payload)).expect("swap result");
    assert_eq!(res["ok"], true);

    expected.retain(|name| name != "host1.example");
    expected.push("overflow.example".to_string());
    assert_eq!(sni_names(&server), expected);

    // A whole-map replacement over the cap is rejected too.
    let over: Vec<serde_json::Value> = (0..1025)
        .map(|i| {
            serde_json::json!({
                "serverName": format!("big{i}.example"),
                "certPem": generated.cert_pem,
                "keyPem": generated.key_pem,
            })
        })
        .collect();
    let res: serde_json::Value = serde_json::from_str(
        &server.update_tls_json(&serde_json::json!({ "sni": over }).to_string()),
    )
    .expect("over result");
    assert!(
        res["error"]
            .as_str()
            .expect("error")
            .starts_with("E_LIMIT_EXCEEDED:")
    );
    assert_eq!(sni_names(&server), expected);
}

#[test]
fn update_tls_refuses_removing_an_unknown_sni_name_and_applies_nothing() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, _) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");
    let generated = crate::cert::generate("rm.example", 14, now_unix).expect("rm cert");
    let entry = |name: &str| serde_json::json!({ "serverName": name, "certPem": generated.cert_pem, "keyPem": generated.key_pem });
    let apply = |payload: serde_json::Value| -> serde_json::Value {
        serde_json::from_str(&server.update_tls_json(&payload.to_string())).expect("json")
    };
    let names = || -> Vec<String> {
        let snap: serde_json::Value =
            serde_json::from_str(&server.tls_snapshot_json()).expect("snapshot");
        snap["sniServerNames"]
            .as_array()
            .expect("names")
            .iter()
            .map(|n| n.as_str().expect("name").to_string())
            .collect()
    };
    assert_eq!(
        apply(serde_json::json!({ "sni": [entry("keep.example")] }))["ok"],
        true
    );

    let res = apply(serde_json::json!({ "sniRemove": ["nope.example"] }));
    assert!(
        res["error"]
            .as_str()
            .expect("error")
            .starts_with("E_INVALID_ARGUMENT: unknown serverName entry"),
        "{res}"
    );
    // A mixed batch is refused wholesale: neither the valid removal nor the
    // upsert lands.
    let res = apply(serde_json::json!({
        "sniRemove": ["KEEP.example", "nope.example"],
        "sniUpsert": [entry("added.example")],
    }));
    assert!(
        res["error"]
            .as_str()
            .expect("error")
            .starts_with("E_INVALID_ARGUMENT:")
    );
    assert_eq!(names(), vec!["keep.example".to_string()]);

    // A known name, in any case, still removes; a name carried by the same
    // call's whole-map replacement counts as known.
    let res = apply(serde_json::json!({ "sniRemove": ["KEEP.example"] }));
    assert_eq!(res["ok"], true);
    assert!(names().is_empty());
    let res = apply(serde_json::json!({
        "sni": [entry("fresh.example")],
        "sniRemove": ["fresh.example"],
    }));
    assert_eq!(res["ok"], true);
    assert!(names().is_empty());
}

#[test]
fn tls_snapshot_json_on_client_endpoint_has_no_live_resolver() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let hashes = vec![[0u8; 32]];
    let client = WtEndpoint::new_client_pinned_with_limits(saddr, hashes, WasmLimits::default())
        .expect("pinned client");
    let snapshot: serde_json::Value =
        serde_json::from_str(&client.tls_snapshot_json()).expect("client snapshot json");
    assert_eq!(snapshot["defaultCertPresent"], false);
    assert_eq!(snapshot["sniServerNames"], serde_json::json!([]));

    let update_result: serde_json::Value =
        serde_json::from_str(&client.update_tls_json("{}")).expect("client update result json");
    assert!(
        update_result["error"]
            .as_str()
            .expect("error string")
            .starts_with("E_UNSUPPORTED_ARGUMENT:")
    );
}

#[test]
fn shared_0rtt_ticket_store_second_connect_has_0rtt() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let limits = WasmLimits::default();
    let rates = WasmRateLimits::default();
    let mut server = WtEndpoint::with_options(
        Side::Server,
        saddr,
        caddr,
        EndpointOptions {
            limits: limits.clone(),
            rate_limits: rates.clone(),
            zero_rtt: ZeroRttMode::SharedProcess,
            ..EndpointOptions::default()
        },
    )
    .unwrap();
    let mut client = WtEndpoint::with_options(
        Side::Client,
        caddr,
        saddr,
        EndpointOptions {
            limits,
            rate_limits: rates,
            zero_rtt: ZeroRttMode::SharedProcess,
            ..EndpointOptions::default()
        },
    )
    .unwrap();
    let cid1 = client.connect("localhost") as u32;
    assert!(
        !client.conn_has_0rtt(cid1),
        "first connect has no ticket yet"
    );

    let mut server_est = false;
    let mut client_est = false;
    for _ in 0..400 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while let Some(ev) = server.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                server_est = true;
            }
        }
        while let Some(ev) = client.poll_event() {
            if matches!(ev, WtEvent::SessionEstablished { .. }) {
                client_est = true;
            }
        }
        if server_est && client_est {
            break;
        }
    }
    assert!(server_est && client_est);

    // Flush NewSessionTicket into the shared store via poll_transmits NST rounds.
    for _ in 0..80 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while client.poll_event().is_some() {}
    }

    assert!(
        crate::endpoint::shared_0rtt_client_ticket_count("localhost") > 0,
        "NST flush must mint a client ticket into the shared store (got {})",
        crate::endpoint::shared_0rtt_client_ticket_count("localhost")
    );

    client.close_conn(cid1, 0, b"", Instant::now());
    for _ in 0..32 {
        let _ = relay_client_to_server(&mut client, &mut server);
        let _ = relay_server_to_client(&mut server, &mut client);
        while server.poll_event().is_some() {}
        while client.poll_event().is_some() {}
    }
    drop(client);

    // A fresh endpoint sharing the client crypto must still offer 0-RTT, with
    // its own limits' transport.
    let mut client2 = WtEndpoint::with_options(
        Side::Client,
        caddr,
        saddr,
        EndpointOptions {
            limits: WasmLimits {
                max_streams_per_session_bidi: 3,
                ..WasmLimits::default()
            },
            zero_rtt: ZeroRttMode::SharedProcess,
            ..EndpointOptions::default()
        },
    )
    .unwrap();
    let cid2 = client2.connect("localhost");
    assert!(cid2 > 0, "second connect must succeed, got {cid2}");
    let cid2 = cid2 as u32;
    assert!(
        client2.conn_has_0rtt(cid2),
        "shared-store reconnect must offer 0-RTT (tickets={})",
        crate::endpoint::shared_0rtt_client_ticket_count("localhost")
    );
}

#[test]
fn tls_server_name_from_authority_strips_port_and_brackets() {
    assert_eq!(
        tls_server_name_from_authority("localhost:443").as_deref(),
        Some("localhost")
    );
    assert_eq!(
        tls_server_name_from_authority("example.com").as_deref(),
        Some("example.com")
    );
    assert_eq!(
        tls_server_name_from_authority("[::1]:4433").as_deref(),
        Some("::1")
    );
    assert_eq!(tls_server_name_from_authority("").as_deref(), None);
    assert_eq!(tls_server_name_from_authority("   ").as_deref(), None);
    assert_eq!(
        tls_server_name_from_authority("not-a-port:abc").as_deref(),
        Some("not-a-port:abc")
    );
}

/// Ticket keys come from the authority's *host*, so only an all-digit suffix
/// is stripped as a port, and an authority with no host has no key at all.
#[test]
fn tls_server_name_from_authority_only_strips_numeric_ports() {
    assert_eq!(
        tls_server_name_from_authority("example.com:4433").as_deref(),
        Some("example.com")
    );
    assert_eq!(
        tls_server_name_from_authority("example.com:https").as_deref(),
        Some("example.com:https"),
        "a non-numeric suffix is part of the name, not a port"
    );
    assert_eq!(
        tls_server_name_from_authority("example.com:").as_deref(),
        Some("example.com:"),
        "an empty port is not a port"
    );
    assert_eq!(
        tls_server_name_from_authority("[::1]:4433").as_deref(),
        Some("::1")
    );
    assert!(
        tls_server_name_from_authority(":4433").is_none(),
        "a host-less authority must not produce a ticket key"
    );
    assert!(tls_server_name_from_authority("   ").is_none());
}

/// The client ticket vault must fail closed: no 0-RTT store, an authority with
/// no host, or a forged blob all refuse rather than hydrate session state.
#[test]
fn client_ticket_vault_fails_closed_without_store_host_or_valid_blob() {
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let (mut server, hash) = WtEndpoint::new_with_generated_cert_with_options(
        caddr,
        "localhost",
        14,
        time::OffsetDateTime::now_utc().unix_timestamp() - 60,
        EndpointOptions {
            zero_rtt: ZeroRttMode::Private,
            ..EndpointOptions::default()
        },
    )
    .expect("0rtt server");
    let hashes = crate::verify::PinnedCertVerifier::parse_hashes(&hash).unwrap();
    let forged = [0u8; 64];

    let no_0rtt =
        WtEndpoint::new_client_pinned_with_limits(saddr, hashes.clone(), WasmLimits::default())
            .expect("pinned client");
    assert!(
        no_0rtt.dump_client_ticket("localhost:4433").is_none(),
        "an endpoint built without 0-RTT has no ticket store to export"
    );
    assert!(!no_0rtt.import_client_ticket("localhost:4433", &forged));

    let mut with_0rtt = WtEndpoint::new_client_pinned_with_options(
        saddr,
        hashes,
        EndpointOptions {
            zero_rtt: ZeroRttMode::Private,
            ..EndpointOptions::default()
        },
    )
    .expect("0rtt pinned client");
    assert!(
        with_0rtt.dump_client_ticket("localhost:4433").is_none(),
        "an empty store exports nothing rather than an empty blob"
    );
    assert!(
        !with_0rtt.import_client_ticket("localhost:4433", &forged),
        "an unauthenticated blob must be rejected"
    );

    // Mint a real TLS 1.3 ticket, not just a key-exchange hint.
    let cid = u32::try_from(with_0rtt.connect("localhost")).unwrap();
    let store = with_0rtt.ticket_store.clone().expect("private store");
    let mut established = false;
    for _ in 0..400 {
        relay_client_to_server(&mut with_0rtt, &mut server);
        relay_server_to_client(&mut server, &mut with_0rtt);
        while server.poll_event().is_some() {}
        while let Some(event) = with_0rtt.poll_event() {
            established |= matches!(event, WtEvent::SessionEstablished { conn, .. } if conn == cid);
        }
        if established && store.client_ticket_count("localhost") > 0 {
            break;
        }
    }
    assert!(established);
    let count = store.client_ticket_count("localhost");
    assert!(count > 0, "expected a real localhost ticket");
    #[cfg(not(target_arch = "wasm32"))]
    let _vault = crate::ticket_store::VAULT_TESTS
        .read()
        .unwrap_or_else(|e| e.into_inner());
    assert!(
        with_0rtt.dump_client_ticket(":4433").is_none(),
        "hostless export must not select localhost"
    );
    assert_eq!(store.client_ticket_count("localhost"), count);
    let blob = with_0rtt
        .dump_client_ticket("localhost:4433")
        .expect("valid host exports");
    assert_eq!(store.client_ticket_count("localhost"), 0);
    assert!(
        !no_0rtt.import_client_ticket("localhost:4433", &blob),
        "disabled storage cannot hydrate a real ticket"
    );
    assert!(
        !with_0rtt.import_client_ticket(":4433", &blob),
        "hostless import must not select localhost"
    );
    assert_eq!(store.client_ticket_count("localhost"), 0);
    assert!(
        with_0rtt.import_client_ticket("localhost:4433", &blob),
        "rejected imports must leave the token usable"
    );
    assert_eq!(store.client_ticket_count("localhost"), count);
    assert!(
        !with_0rtt.import_client_ticket("localhost:4433", &blob),
        "ticket token is single use"
    );
}

/// The PEM server constructor must pin the *supplied* leaf (not a freshly
/// generated one), reject malformed material, and carry QPACK settings.
#[test]
fn pem_cert_server_pins_supplied_leaf_and_round_trips_qpack_settings() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let generated = crate::cert::generate("pem.test", 14, now_unix).expect("generated cert");

    let (mut server, hash) = WtEndpoint::new_with_pem_cert_with_options(
        caddr,
        &generated.cert_pem,
        &generated.key_pem,
        EndpointOptions::default(),
    )
    .expect("pem server");
    assert_eq!(
        hash,
        {
            use base64::Engine as _;
            use sha2::Digest as _;
            base64::engine::general_purpose::STANDARD
                .encode(sha2::Sha256::digest(&generated.cert_der))
        },
        "the returned pin must hash the caller's leaf"
    );
    assert_eq!(server.peer_addr(), caddr);

    assert_eq!(
        server.qpack_settings(),
        h3::QpackLocalSettings {
            max_table_capacity: 0,
            max_blocked_streams: 0
        },
        "dynamic QPACK stays off until the caller opts in"
    );
    let tuned = h3::QpackLocalSettings {
        max_table_capacity: 4096,
        max_blocked_streams: 8,
    };
    server.set_qpack_settings(tuned);
    assert_eq!(server.qpack_settings(), tuned);

    let bad = WtEndpoint::new_with_pem_cert_with_options(
        caddr,
        "not-a-cert",
        "not-a-key",
        EndpointOptions::default(),
    );
    assert!(bad.is_err(), "malformed PEM must fail closed");
}

/// `shareProcess0RttTicketStore` selects the shared accept-any client config
/// only when the caller supplied no crypto — a pinned client keeps its own.
#[test]
fn shared_ticket_store_does_not_replace_pinned_client_crypto() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (mut server, hash) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");

    let wrong_pin = crate::verify::PinnedCertVerifier::parse_hashes(&hash)
        .expect("pin hashes")
        .into_iter()
        .map(|mut h| {
            h[0] ^= 0xff;
            h
        })
        .collect();
    let mut client = WtEndpoint::new_client_pinned_with_options(
        saddr,
        wrong_pin,
        EndpointOptions {
            zero_rtt: ZeroRttMode::SharedProcess,
            ..EndpointOptions::default()
        },
    )
    .expect("shared-store pinned client");
    assert!(client.enable_0rtt());

    let cid = client.connect("localhost") as u32;
    let mut connected = false;
    let mut closed = false;
    for _ in 0..2000 {
        let a = relay_step_addr(&mut client, &mut server, caddr);
        let b = relay_step_addr(&mut server, &mut client, saddr);
        while server.poll_event().is_some() {}
        while let Some(ev) = client.poll_event() {
            match ev {
                WtEvent::Connected { .. } | WtEvent::SessionEstablished { .. } => connected = true,
                WtEvent::ConnectionClosed { conn, detail, .. } => {
                    assert_eq!(conn, cid);
                    assert!(detail.starts_with("E_TLS"), "{detail}");
                    closed = true;
                }
                _ => {}
            }
        }
        if closed {
            break;
        }
        if !a && !b {
            let now = Instant::now();
            server.handle_timeout(now);
            client.handle_timeout(now);
        }
    }
    assert!(!connected, "a wrong pin must never complete the handshake");
    assert!(
        closed,
        "sharing the process ticket store must not downgrade pinning to accept-any"
    );
}

/// `sni` entries are validated before the live resolver is touched, so a batch
/// missing any required field must be rejected whole.
#[test]
fn parse_sni_entries_rejects_batches_missing_required_fields() {
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let generated = crate::cert::generate("sni.test", 14, now_unix).expect("generated cert");

    let missing_name =
        serde_json::json!([{ "certPem": generated.cert_pem, "keyPem": generated.key_pem }]);
    assert_eq!(
        parse_sni_entries(Some(&missing_name)).unwrap_err(),
        "E_INVALID_ARGUMENT: sni.serverName missing"
    );

    let missing_cert = serde_json::json!([{ "serverName": "a.test", "keyPem": generated.key_pem }]);
    assert_eq!(
        parse_sni_entries(Some(&missing_cert)).unwrap_err(),
        "E_INVALID_ARGUMENT: sni.certPem missing"
    );

    let missing_key =
        serde_json::json!([{ "serverName": "a.test", "certPem": generated.cert_pem }]);
    assert_eq!(
        parse_sni_entries(Some(&missing_key)).unwrap_err(),
        "E_INVALID_ARGUMENT: sni.keyPem missing"
    );

    let ok = serde_json::json!([{
        "serverName": "a.test",
        "certPem": generated.cert_pem,
        "keyPem": generated.key_pem,
    }]);
    let parsed = parse_sni_entries(Some(&ok)).expect("valid sni batch");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].0, "a.test");
}

#[test]
fn update_tls_unknown_removal_echoes_the_normalized_name_like_native() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp() - 60;
    let (server, _) = WtEndpoint::new_with_generated_cert_with_limits(
        caddr,
        "localhost",
        14,
        now_unix,
        WasmLimits::default(),
    )
    .expect("generated cert server");
    let rules: serde_json::Value =
        serde_json::from_str(include_str!("../../../conformance/sni-server-names.json"))
            .expect("sni rules fixture");
    for row in rules["unknownRemovals"].as_array().expect("rows") {
        let payload = serde_json::json!({ "sniRemove": [row["remove"]] }).to_string();
        let res: serde_json::Value =
            serde_json::from_str(&server.update_tls_json(&payload)).expect("result json");
        assert_eq!(
            res["error"].as_str(),
            Some(format!("E_INVALID_ARGUMENT: {}", row["detail"].as_str().unwrap()).as_str())
        );
    }
}

#[test]
fn ticket_storage_and_post_handshake_flush_require_opt_in() {
    let caddr: SocketAddr = CADDR.parse().unwrap();
    let saddr: SocketAddr = SADDR.parse().unwrap();
    let endpoint = |server, zero_rtt| {
        WtEndpoint::with_options(
            if server { Side::Server } else { Side::Client },
            if server { saddr } else { caddr },
            if server { caddr } else { saddr },
            EndpointOptions {
                zero_rtt,
                ..EndpointOptions::default()
            },
        )
        .unwrap()
    };
    let shared = endpoint(false, ZeroRttMode::SharedProcess)
        .ticket_store
        .unwrap();
    for server in [false, true] {
        assert!(endpoint(server, ZeroRttMode::Off).ticket_store.is_none());
        let private = endpoint(server, ZeroRttMode::Private)
            .ticket_store
            .expect("private 0-RTT must build its own ticket store");
        let other = endpoint(server, ZeroRttMode::Private).ticket_store.unwrap();
        assert!(!std::sync::Arc::ptr_eq(&private, &other));
        assert!(!std::sync::Arc::ptr_eq(&private, &shared));
        assert!(std::sync::Arc::ptr_eq(
            &endpoint(server, ZeroRttMode::SharedProcess)
                .ticket_store
                .unwrap(),
            &shared
        ));
    }
    for enabled in [false, true] {
        let mode = if enabled {
            ZeroRttMode::Private
        } else {
            ZeroRttMode::Off
        };
        let mut client = endpoint(false, mode);
        let mut server = endpoint(true, mode);
        let id = client.connect("localhost") as u32;
        let h = client.id_to_handle[&id];
        let mut connected = false;
        for _ in 0..64 {
            relay_client_to_server(&mut client, &mut server);
            relay_server_to_client(&mut server, &mut client);
            while let Some(event) = client.poll_event() {
                if matches!(event,WtEvent::Connected{conn} if conn==id) {
                    connected = true;
                }
            }
            if connected {
                break;
            }
        }
        assert!(connected);
        if !enabled {
            assert!(client.nst_flush_remaining.is_empty());
            continue;
        }
        assert_eq!(client.nst_flush_remaining.get(&h), Some(&64));
        for remaining in (0..64).rev() {
            client.poll_transmits(Instant::now(), &mut Vec::new());
            assert_eq!(
                client.nst_flush_remaining.get(&h).copied(),
                (remaining != 0).then_some(remaining)
            );
        }
    }
}

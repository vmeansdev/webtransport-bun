use super::vault::VAULTS;
use super::*;

fn name(host: &str) -> ServerName<'static> {
    ServerName::try_from(host.to_string()).expect("valid server name")
}

// Building a real Tls13ClientSessionValue requires private rustls
// constructors, so store-level unit tests exercise everything reachable
// without one (kx hints, drain/absorb of empty state, identity cache,
// vault token lifecycle). Ticket flow itself is covered by the loopback
// resumption tests below, where rustls mints real tickets.

#[test]
fn kx_hints_are_stored_and_bounded() {
    let store = ZeroRttTicketStore::default();
    store.set_kx_hint(name("a.example"), rustls::NamedGroup::X25519);
    assert_eq!(
        store.kx_hint(&name("a.example")),
        Some(rustls::NamedGroup::X25519)
    );
    for i in 1..256 {
        store.set_kx_hint(
            name(&format!("host{i}.example")),
            rustls::NamedGroup::X25519,
        );
    }
    assert_eq!(store.lock().kx_hints.len(), 256);
    store.set_kx_hint(name("b.example"), rustls::NamedGroup::X25519);
    assert_eq!(store.kx_hint(&name("b.example")), None);
    store.set_kx_hint(name("a.example"), rustls::NamedGroup::secp256r1);
    assert_eq!(
        store.kx_hint(&name("a.example")),
        Some(rustls::NamedGroup::secp256r1)
    );
    assert_eq!(store.lock().kx_hints.len(), 256);
}

#[test]
fn a_connect_that_finds_no_ticket_offers_no_early_data() {
    let tls = crate::client::build_client_tls_parts(true, None, &[]).expect("tls");
    let (_, tickets) = own_view(&tls, &Arc::default());
    assert!(!tickets.offered_early_data());
    assert!(tickets.take_tls13_ticket(&name("s.example")).is_none());
    assert!(!tickets.offered_early_data());
}

#[test]
fn identity_cache_returns_same_store_for_equal_keys() {
    let key = TlsIdentityKey::new(true, None, &[]);
    let (cfg1, store1) = shared_tls_for_identity(&key, None, &[]).expect("build shared tls");
    let (cfg2, store2) = shared_tls_for_identity(&key, None, &[]).expect("cached shared tls");
    assert!(Arc::ptr_eq(&store1, &store2));
    // rustls keeps verifier identity private. Resumption is exercised by native-0rtt.
    for cfg in [cfg1, cfg2] {
        assert_eq!(
            cfg.alpn_protocols,
            [wtransport::proto::WEBTRANSPORT_ALPN.to_vec()]
        );
    }
}

#[test]
fn identity_cache_distinguishes_different_keys() {
    let key_a = TlsIdentityKey::new(true, None, &[]);
    let key_b = TlsIdentityKey::new(true, None, &[[7u8; 32]]);
    let (_, store_a) = shared_tls_for_identity(&key_a, None, &[]).expect("identity a");
    let (_, store_b) = shared_tls_for_identity(&key_b, None, &[[7u8; 32]]).expect("identity b");
    assert!(!Arc::ptr_eq(&store_a, &store_b));
}

#[test]
fn identity_key_hashes_ca_pem() {
    let a = TlsIdentityKey::new(false, Some("PEM-A"), &[]);
    let b = TlsIdentityKey::new(false, Some("PEM-B"), &[]);
    let a2 = TlsIdentityKey::new(false, Some("PEM-A"), &[]);
    assert_ne!(a, b);
    assert_eq!(a, a2);
}

#[test]
fn export_returns_none_for_unknown_identity_or_empty_store() {
    // Unknown identity: never built.
    let opts = r#"{"tls":{"caPem":"unknown-identity-marker"}}"#;
    // caPem must parse as a cert to build a config, but export must not
    // build anything for a cache miss — it returns None first.
    assert_eq!(export_vault_inner(opts, None).expect("export"), None);

    // Do not drain a parallel test's shared insecure TLS identity.
    let opts = serde_json::json!({"serverCertificateHashes":[{"algorithm":"sha-256","value":vec![91u8;32]}]}).to_string();
    let (key, trust) = identity_from_opts_json(&opts).expect("unique pin");
    let _ = shared_tls_for_identity(&key, None, trust.pinned_hashes()).expect("build");
    assert_eq!(export_vault_inner(&opts, None).expect("export"), None);
}

#[test]
fn import_unknown_token_returns_false() {
    let opts = r#"{"tls":{"insecureSkipVerify":true}}"#;
    assert!(!import_vault_inner(opts, "wt0rtt-vault-doesnotexist").expect("import"));
}

#[test]
fn vault_server_name_validation() {
    assert_eq!(
        parse_vault_server_name(Some("not a hostname !!".to_string())),
        Err("E_INVALID_ARGUMENT: invalid vault serverName: not a hostname !!".to_string()),
        "a caller's invalid serverName is a malformed argument"
    );
    assert_eq!(
        parse_vault_server_name(Some("localhost".to_string())).expect("valid"),
        Some(name("localhost"))
    );
    assert!(parse_vault_server_name(None).expect("absent").is_none());
    assert!(
        parse_vault_server_name(Some(String::new()))
            .expect("empty treated as absent")
            .is_none()
    );
}

#[test]
fn identity_from_opts_json_rejects_bad_json_and_bad_pins() {
    assert!(identity_from_opts_json("{").is_err());
    let bad_pin = r#"{"serverCertificateHashes":[{"algorithm":"sha-1","value":[]}]}"#;
    assert!(identity_from_opts_json(bad_pin).is_err());
    let ok = r#"{"tls":{"insecureSkipVerify":true}}"#;
    let (key, trust) = identity_from_opts_json(ok).expect("parse");
    assert!(key.insecure_skip_verify);
    assert_eq!(trust, crate::client::ClientTrust::Insecure);
}

#[test]
fn absorb_respects_caps_with_empty_queues() {
    let store = ZeroRttTicketStore::default();
    store.absorb(
        (0..257)
            .map(|i| (name(&format!("host{i}.example")), TicketQueue::new()))
            .collect(),
    );
    let inner = store.lock();
    assert_eq!(inner.tickets.len(), 256);
    for i in 0..256 {
        assert!(inner.tickets[&name(&format!("host{i}.example"))].is_empty());
    }
    assert!(!inner.tickets.contains_key(&name("host256.example")));
}

// -----------------------------------------------------------------------
// Bounded caches and canonical identity keys.
// -----------------------------------------------------------------------

fn pin_key(pins: &[[u8; 32]]) -> TlsIdentityKey {
    TlsIdentityKey::new(true, None, pins)
}

fn small_cache(cap: usize) -> SharedTlsCache {
    Mutex::new(LruMap::new(cap))
}

fn cache_len(cache: &SharedTlsCache) -> usize {
    cache.lock().expect("cache lock").len()
}

#[test]
fn identity_key_canonicalises_pin_order_and_repeats() {
    let (a, b) = ([1u8; 32], [2u8; 32]);
    let ab = pin_key(&[a, b]);
    assert_eq!(ab, pin_key(&[b, a]));
    assert_eq!(ab, pin_key(&[a, b, a]));
    assert_ne!(ab, pin_key(&[a]));

    let cache = small_cache(8);
    let (_, s1) = shared_tls_in(&cache, &ab, None, &[a, b]).expect("ab");
    let (_, s2) = shared_tls_in(&cache, &pin_key(&[b, a]), None, &[b, a]).expect("ba");
    let (_, s3) = shared_tls_in(&cache, &pin_key(&[a, b, a]), None, &[a, b, a]).expect("aba");
    assert!(Arc::ptr_eq(&s1, &s2) && Arc::ptr_eq(&s1, &s3));
    assert_eq!(cache_len(&cache), 1);
}

/// Two misses for one identity build at the same time, outside the cache
/// lock, and both leave with the store the first one inserted.
#[test]
fn racing_misses_build_outside_the_lock_and_share_one_store() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let cache = small_cache(8);
    let key = pin_key(&[[7u8; 32]]);
    let building = AtomicUsize::new(0);
    let build = || {
        building.fetch_add(1, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while building.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let both = building.load(Ordering::SeqCst) == 2;
        crate::client::build_client_tls_parts(true, None, &[[7u8; 32]]).map(|tls| (tls, both))
    };
    let race = || {
        let mut both = false;
        let (_, store) = shared_tls_with(&cache, &key, || {
            build().map(|(tls, met)| {
                both = met;
                tls
            })
        })
        .expect("build");
        (store, both)
    };
    let ((a, a_met), (b, b_met)) = std::thread::scope(|scope| {
        let first = scope.spawn(race);
        let second = scope.spawn(race);
        (first.join().unwrap(), second.join().unwrap())
    });
    assert!(a_met && b_met, "one build waited on the cache lock");
    assert!(Arc::ptr_eq(&a, &b), "racing misses got different stores");
    assert_eq!(cache_len(&cache), 1);
    let (_, again) = shared_tls_in(&cache, &key, None, &[[7u8; 32]]).expect("hit");
    assert!(
        Arc::ptr_eq(&a, &again),
        "the kept entry is not the one returned"
    );
}

#[test]
fn shared_tls_cache_stays_at_cap_and_evicts_least_recently_used() {
    let cache = small_cache(3);
    let keys: Vec<_> = (0u8..5).map(|i| pin_key(&[[i; 32]])).collect();
    let build = |i: usize| {
        shared_tls_in(&cache, &keys[i], None, &[[i as u8; 32]])
            .expect("build")
            .1
    };

    let store0 = build(0);
    let _ = build(1);
    let _ = build(2);
    // Touch 0 so 1 becomes the least recently used.
    assert!(Arc::ptr_eq(&store0, &build(0)));
    let _ = build(3);
    assert_eq!(cache_len(&cache), 3);
    let _ = build(4);
    assert_eq!(cache_len(&cache), 3);

    // 0 was refreshed, so the victims were 1 (for 3) and 2 (for 4).
    let held = cache.lock().expect("lock");
    assert!(held.entries.contains_key(&keys[0]));
    assert!(!held.entries.contains_key(&keys[1]));
    assert!(!held.entries.contains_key(&keys[2]));
    assert!(held.entries.contains_key(&keys[3]));
    assert!(held.entries.contains_key(&keys[4]));
}

#[test]
fn evicted_identity_gets_a_fresh_empty_entry_and_old_arc_still_works() {
    let cache = small_cache(1);
    let key_a = pin_key(&[[10u8; 32]]);
    let key_b = pin_key(&[[11u8; 32]]);

    let (cfg_a, store_a) = shared_tls_in(&cache, &key_a, None, &[[10u8; 32]]).expect("a");
    store_a.set_kx_hint(name("a.example"), rustls::NamedGroup::X25519);
    let _ = shared_tls_in(&cache, &key_b, None, &[[11u8; 32]]).expect("b evicts a");
    assert_eq!(cache_len(&cache), 1);

    // The evicted entry's holders keep a working store and config.
    assert_eq!(
        store_a.kx_hint(&name("a.example")),
        Some(rustls::NamedGroup::X25519)
    );
    store_a.set_kx_hint(name("a2.example"), rustls::NamedGroup::X25519);
    assert_eq!(
        cfg_a.alpn_protocols,
        [wtransport::proto::WEBTRANSPORT_ALPN.to_vec()]
    );

    // Next use of the evicted identity builds a new, empty entry.
    let (_, store_a2) = shared_tls_in(&cache, &key_a, None, &[[10u8; 32]]).expect("a again");
    assert!(!Arc::ptr_eq(&store_a, &store_a2));
    assert_eq!(store_a2.kx_hint(&name("a.example")), None);
}

#[test]
fn vault_cache_stays_at_cap_and_evicts_oldest_token() {
    let cache: VaultCache = Mutex::new(LruMap::new(3));
    let contents = || vec![(name("v.example"), TicketQueue::new())];
    let tokens: Vec<String> = (0..5).map(|_| stash_vault(&cache, contents())).collect();
    assert_eq!(cache.lock().expect("lock").len(), 3);
    assert!(take_vault(&cache, &tokens[0]).is_none());
    assert!(take_vault(&cache, &tokens[1]).is_none());
    assert!(take_vault(&cache, &tokens[4]).is_some());
    // Tokens keep their sequential shape.
    assert!(tokens[0].starts_with("wt0rtt-vault-") && tokens[0].len() == 13 + 16);
}

/// An import that cannot build its TLS configuration leaves the vault for a
/// corrected call: the tickets in it exist nowhere else.
#[test]
fn a_failed_import_keeps_the_vault() {
    let token = stash_vault(&VAULTS, vec![(name("kept.example"), TicketQueue::new())]);
    let bad_ca = r#"{"tls":{"caPem":"not a certificate"}}"#;
    assert!(import_vault_inner(bad_ca, &token).is_err());
    let good = r#"{"tls":{"insecureSkipVerify":true}}"#;
    assert_eq!(import_vault_inner(good, &token), Ok(true));
    assert_eq!(import_vault_inner(good, &token), Ok(false));
    // An unknown token never gets as far as building anything.
    assert_eq!(import_vault_inner(bad_ca, &token), Ok(false));
}

#[test]
fn drain_takes_one_server_or_all() {
    let store = ZeroRttTicketStore::default();
    {
        let mut inner = store.lock();
        inner.tickets.insert(name("a.example"), TicketQueue::new());
        inner.tickets.insert(name("b.example"), TicketQueue::new());
    }
    let first = store.drain_tickets(Some(&name("a.example")));
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].0, name("a.example"));
    assert!(store.drain_tickets(Some(&name("a.example"))).is_empty());
    let rest = store.drain_tickets(None);
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].0, name("b.example"));
    assert!(store.drain_tickets(None).is_empty());
}

// -----------------------------------------------------------------------
// Loopback regression for the binding correction: rustls resumes ONLY
// under the same verifier Arc, so a shared cloned config must resume and
// per-connect fresh configs must silently fall back to full handshakes.
// -----------------------------------------------------------------------

fn start_0rtt_server() -> (crate::server_spawn::ShutdownOnDrop, u16) {
    // Concurrent loopback endpoints must own separate task and admission state.
    static NEXT_OWNER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 60);
    let metrics = Arc::new(crate::server_metrics::ServerMetrics::default());
    let (shutdown_tx, port) =
        crate::server_spawn::spawn_server_instance(crate::server_spawn::ServerSpawn {
            early_data: crate::server_spawn::EarlyData::ZeroRtt,
            ..crate::server_spawn::ServerSpawn::local(
                NEXT_OWNER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                metrics,
                crate::server_tls::build_default_dev_resolver().expect("dev resolver"),
            )
        })
        .expect("0-RTT server start");
    (crate::server_spawn::ShutdownOnDrop(Some(shutdown_tx)), port)
}

fn client_config_with_tls(tls: rustls::ClientConfig) -> wtransport::ClientConfig {
    // Every URL below is `https://127.0.0.1:<port>`; bind in that family for the
    // same reason `client_bind_config` does (see `client.rs`).
    wtransport::ClientConfig::builder()
        .with_bind_config(wtransport::config::IpBindConfig::InAddrAnyV4)
        .with_custom_tls_and_transport(tls, wtransport::config::QuicTransportConfig::default())
        .enable_0rtt(true)
        .build()
}

/// A connect's own clone of `tls`, as the driver makes it.
fn own_view(
    tls: &rustls::ClientConfig,
    store: &Arc<ZeroRttTicketStore>,
) -> (rustls::ClientConfig, Arc<ConnectTickets>) {
    let mut tls = tls.clone();
    let tickets = ConnectTickets::attach(&mut tls, Arc::clone(store));
    (tls, tickets)
}

async fn wait_for_ticket(store: &ZeroRttTicketStore, server: &ServerName<'static>) -> bool {
    for _ in 0..100 {
        if store.ticket_count(server) > 0 {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_config_resumes_with_early_data() {
    let (_shutdown, port) = start_0rtt_server();
    let url = format!("https://127.0.0.1:{}/", port);
    let server = name("127.0.0.1");

    let key = TlsIdentityKey::new(true, None, &[]);
    let (tls, store) = shared_tls_in(&small_cache(1), &key, None, &[]).expect("shared tls");

    // First connect: full handshake, mints resumption tickets.
    let endpoint1 = wtransport::Endpoint::client(client_config_with_tls(tls.clone())).expect("ep1");
    let conn1 = endpoint1.connect_0rtt(&url).await.expect("first connect");
    assert!(
        conn1.handshake_confirmed().await,
        "first connect never offered early data, so it must confirm true"
    );
    assert!(
        wait_for_ticket(&store, &server).await,
        "server must mint a resumption ticket after the first handshake"
    );
    conn1.close(wtransport::VarInt::from_u32(0), b"done");
    drop(endpoint1);

    // Second connect with a CLONE of the same config: must consume an
    // early-data ticket and have that early data accepted.
    let (tls, tickets) = own_view(&tls, &store);
    let endpoint2 = wtransport::Endpoint::client(client_config_with_tls(tls)).expect("ep2");
    let conn2 = endpoint2.connect_0rtt(&url).await.expect("second connect");
    assert!(
        tickets.offered_early_data(),
        "shared config must offer a 0-RTT ticket on the second connect"
    );
    assert!(
        conn2.handshake_confirmed().await,
        "same-process server must accept the resumed early data"
    );
    conn2.close(wtransport::VarInt::from_u32(0), b"done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fresh_config_per_connect_never_resumes() {
    let (_shutdown, port) = start_0rtt_server();
    let url = format!("https://127.0.0.1:{}/", port);
    let server = name("127.0.0.1");

    let fresh = |store: &Arc<ZeroRttTicketStore>| {
        let tls = crate::client::build_client_tls_parts(true, None, &[]).expect("fresh tls");
        let (tls, tickets) = own_view(&tls, store);
        (client_config_with_tls(tls), tickets)
    };

    let store1 = Arc::new(ZeroRttTicketStore::default());
    let endpoint1 = wtransport::Endpoint::client(fresh(&store1).0).expect("fresh ep1");
    let conn1 = endpoint1.connect_0rtt(&url).await.expect("first connect");
    assert!(conn1.handshake_confirmed().await);
    assert!(
        wait_for_ticket(&store1, &server).await,
        "first fresh config still receives tickets"
    );
    conn1.close(wtransport::VarInt::from_u32(0), b"done");
    drop(endpoint1);

    // Fresh config + fresh store: the earlier ticket belongs to a config
    // with a different verifier Arc, so nothing can be offered. This is
    // the silent-forever-full-handshake failure mode the shared cache
    // exists to prevent.
    let store2 = Arc::new(ZeroRttTicketStore::default());
    let (config, tickets) = fresh(&store2);
    let endpoint2 = wtransport::Endpoint::client(config).expect("fresh ep2");
    let conn2 = endpoint2.connect_0rtt(&url).await.expect("second connect");
    assert!(conn2.handshake_confirmed().await);
    assert!(
        !tickets.offered_early_data(),
        "a per-connect config must never offer early data"
    );
    conn2.close(wtransport::VarInt::from_u32(0), b"done");
}

async fn connect_and_hold(tls: &rustls::ClientConfig, url: &str) -> bool {
    let endpoint = wtransport::Endpoint::client(client_config_with_tls(tls.clone())).expect("ep");
    let conn = endpoint.connect_0rtt(url).await.expect("connect");
    let accepted = conn.handshake_confirmed().await;
    // The server's tickets follow the handshake; give them time to land.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    conn.close(wtransport::VarInt::from_u32(0), b"done");
    accepted
}

/// A replaced server cannot read the old server's tickets. The first connect
/// to it spends one stale ticket and gets fresh ones; the next connect must
/// offer a fresh one, not the next stale ticket in line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_server_resumes_on_the_second_connect() {
    let server = name("127.0.0.1");
    let key = TlsIdentityKey::new(true, None, &[]);
    let (tls, store) = shared_tls_in(&small_cache(1), &key, None, &[]).expect("shared tls");

    let (old_shutdown, old_port) = start_0rtt_server();
    let old_url = format!("https://127.0.0.1:{}/", old_port);
    for _ in 0..3 {
        connect_and_hold(&tls, &old_url).await;
    }
    assert!(store.ticket_count(&server) >= 2, "stale tickets to spend");
    drop(old_shutdown);

    let (_shutdown, port) = start_0rtt_server();
    let url = format!("https://127.0.0.1:{}/", port);
    let first = connect_and_hold(&tls, &url).await;
    assert!(
        !first,
        "the new server cannot accept an old server's ticket"
    );
    let (tls, tickets) = own_view(&tls, &store);
    let second = connect_and_hold(&tls, &url).await;
    assert!(tickets.offered_early_data(), "0-RTT offered");
    assert!(
        second,
        "the second connect must resume with the new server's ticket"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imported_tickets_stay_at_eight_and_drain_to_empty() {
    let (_shutdown, port) = start_0rtt_server();
    let url = format!("https://127.0.0.1:{port}/");
    let server = name("127.0.0.1");
    let key = TlsIdentityKey::new(true, None, &[]);
    let mut tickets = TicketQueue::new();
    // Use real rustls values from independent handshakes. A single
    // source store already enforces the cap before export.
    for _ in 0..9 {
        let (tls, source) = shared_tls_in(&small_cache(1), &key, None, &[]).unwrap();
        let ep = wtransport::Endpoint::client(client_config_with_tls(tls)).unwrap();
        let conn = ep.connect_0rtt(&url).await.unwrap();
        assert!(conn.handshake_confirmed().await);
        assert!(wait_for_ticket(&source, &server).await);
        tickets.extend(source.drain_tickets(Some(&server)).pop().unwrap().1);
        conn.close(wtransport::VarInt::from_u32(0), b"done");
        if tickets.len() >= 9 {
            break;
        }
    }
    assert!(tickets.len() >= 9);
    let target = ZeroRttTicketStore::default();
    let overflow = tickets.split_off(8);
    target.absorb(vec![(server.clone(), tickets)]);
    assert_eq!(target.ticket_count(&server), 8);
    target.absorb(vec![(server.clone(), overflow)]);
    assert_eq!(target.ticket_count(&server), 8);
    for remaining in (0..8).rev() {
        assert!(target.take_tls13_ticket(&server).is_some());
        assert_eq!(target.ticket_count(&server), remaining);
    }
    assert!(target.take_tls13_ticket(&server).is_none());
}
